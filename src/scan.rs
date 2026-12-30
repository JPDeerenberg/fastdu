// SPDX-License-Identifier: MIT
// Parallel directory scanner.

use std::collections::VecDeque;
use std::ffi::CStr;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, RwLock};

use crate::config;
use crate::exclude::{self, Patterns};
use crate::model::{DirSlot, EType, Entry, EntryData, Ext, Name};
use crate::util;

pub const CACHE_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

pub struct ThreadProgress {
    pub bytes_seen: AtomicU64,
    pub files_seen: AtomicU64,
    pub current: Mutex<Option<Arc<DirSlot>>>,
}

impl ThreadProgress {
    fn new() -> Arc<Self> {
        Arc::new(ThreadProgress {
            bytes_seen: AtomicU64::new(0),
            files_seen: AtomicU64::new(0),
            current: Mutex::new(None),
        })
    }
    pub fn add_bytes(&self, b: u64) {
        self.bytes_seen.fetch_add(b, Ordering::Relaxed);
    }
    pub fn add_files(&self, n: u64) {
        self.files_seen.fetch_add(n, Ordering::Relaxed);
    }
}

pub struct Progress {
    pub threads: RwLock<Vec<Arc<ThreadProgress>>>,
    pub last_error: Mutex<Option<Vec<u8>>>,
    pub state: Mutex<ScanState>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanState {
    Running,
    Done,
    Err,
}

pub static PROGRESS: LazyLock<Progress> = LazyLock::new(|| Progress {
    threads: RwLock::new(Vec::new()),
    last_error: Mutex::new(None),
    state: Mutex::new(ScanState::Done),
});

pub fn set_state(st: ScanState) {
    *PROGRESS.state.lock().unwrap() = st;
}

pub fn state() -> ScanState {
    *PROGRESS.state.lock().unwrap()
}

pub fn set_last_error(path: Vec<u8>) {
    *PROGRESS.last_error.lock().unwrap() = Some(path);
}

pub fn clear_progress() {
    *PROGRESS.last_error.lock().unwrap() = None;
    PROGRESS.threads.write().unwrap().clear();
}

pub fn progress_snapshot() -> (u64, u64, Vec<Option<Vec<u8>>>, Option<Vec<u8>>) {
    let threads = PROGRESS.threads.read().unwrap().clone();
    let mut bytes: u64 = 0;
    let mut files: u64 = 0;
    let mut cur = Vec::with_capacity(threads.len());
    for t in &threads {
        bytes = bytes.saturating_add(t.bytes_seen.load(Ordering::Relaxed));
        files = files.saturating_add(t.files_seen.load(Ordering::Relaxed));
        let slot = t.current.lock().unwrap().clone();
        cur.push(slot.map(|d| d.path()));
    }
    let err = PROGRESS.last_error.lock().unwrap().clone();
    (bytes, files, cur, err)
}

#[derive(Clone)]
pub struct ScanOpts {
    pub same_fs: bool,
    pub extended: bool,
    pub follow_symlinks: bool,
    pub exclude_caches: bool,
    pub exclude_kernfs: bool,
    pub threads: usize,
}

impl ScanOpts {
    pub fn from_config() -> Self {
        config::with_cfg(|c| ScanOpts {
            same_fs: c.same_fs,
            extended: c.extended,
            follow_symlinks: c.follow_symlinks,
            exclude_caches: c.exclude_caches,
            exclude_kernfs: c.exclude_kernfs,
            threads: c.threads.max(1),
        })
    }
}

#[derive(Clone, Copy)]
pub struct Stat {
    pub etype: EType,
    pub blocks: u64,
    pub size: u64,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u32,
    pub ext: Ext,
}

fn clamp_blocks(v: i64) -> u64 {
    if v < 0 {
        0
    } else {
        (v as u64).min((1u64 << 60) - 1)
    }
}

fn stat_to_ext(st: &libc::stat) -> Ext {
    Ext {
        hasmtime: true,
        hasuid: true,
        hasgid: true,
        hasmode: true,
        mtime: if st.st_mtime < 0 {
            0
        } else {
            st.st_mtime as u64
        },
        uid: st.st_uid as u32,
        gid: st.st_gid as u32,
        mode: st.st_mode as u16,
    }
}

pub fn stat_at(parent: RawFd, name: &CStr, follow: bool, symlink: &mut bool) -> io::Result<Stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    let r = unsafe { libc::fstatat(parent, name.as_ptr(), &mut st, flags) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    *symlink = (st.st_mode & libc::S_IFMT) == libc::S_IFLNK;
    let etype = if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
        EType::Dir
    } else if st.st_nlink > 1 {
        EType::Link
    } else if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        EType::NonReg
    } else {
        EType::Reg
    };
    Ok(Stat {
        etype,
        blocks: clamp_blocks(st.st_blocks),
        size: if st.st_size < 0 { 0 } else { st.st_size as u64 },
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
        nlink: (st.st_nlink as u64).min(((1u32 << 31) - 1) as u64) as u32,
        ext: stat_to_ext(&st),
    })
}

fn is_cache_dir(dirfd: RawFd) -> bool {
    let fd = unsafe {
        libc::openat(
            dirfd,
            b"CACHEDIR.TAG\0".as_ptr() as *const libc::c_char,
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return false;
    }
    let mut buf = [0u8; 43];
    let mut len = 0usize;
    while len < buf.len() {
        let r = unsafe { libc::read(fd, buf[len..].as_mut_ptr() as *mut _, buf.len() - len) };
        if r < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if r == 0 {
            break;
        }
        len += r as usize;
    }
    unsafe { libc::close(fd) };
    len == CACHE_TAG.len() && &buf[..len] == CACHE_TAG
}

#[cfg(target_os = "linux")]
fn is_kernfs(dirfd: RawFd) -> bool {
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(dirfd, &mut st) } != 0 {
        return false;
    }
    let t = (st.f_type as u64) as u32;
    matches!(
        t,
        0x42494e4d // BINFMTFS_MAGIC
            | 0xcafe4a11 // BPF_FS_MAGIC
            | 0x27e0eb // CGROUP_SUPER_MAGIC
            | 0x63677270 // CGROUP2_SUPER_MAGIC
            | 0x64626720 // DEBUGFS_MAGIC
            | 0x1cd1 // DEVPTS_SUPER_MAGIC
            | 0x9fa0 // PROC_SUPER_MAGIC
            | 0x6165676c // PSTOREFS_MAGIC
            | 0x73636673 // SECURITYFS_MAGIC
            | 0xf97cff8c // SELINUX_MAGIC
            | 0x62656572 // SYSFS_MAGIC
            | 0x74726163 // TRACEFS_MAGIC
    )
}

#[cfg(not(target_os = "linux"))]
fn is_kernfs(_dirfd: RawFd) -> bool {
    false
}

struct ScanTask {
    fd: Option<OwnedFd>,
    dir: Arc<DirSlot>,
    dev: u64,
    patterns: Patterns,
}

struct QueueState {
    queue: VecDeque<ScanTask>,
    waiting: usize,
    total: usize,
}

struct WorkQueue {
    inner: Mutex<QueueState>,
    cv: Condvar,
}

impl WorkQueue {
    fn new(total: usize) -> Arc<Self> {
        Arc::new(WorkQueue {
            inner: Mutex::new(QueueState {
                queue: VecDeque::new(),
                waiting: 0,
                total,
            }),
            cv: Condvar::new(),
        })
    }

    fn try_push(&self, task: ScanTask) -> Result<(), ScanTask> {
        let mut st = self.inner.lock().unwrap();
        if st.queue.len() >= 1_000_000 {
            return Err(task);
        }
        st.queue.push_back(task);
        drop(st);
        self.cv.notify_one();
        Ok(())
    }

    fn wait_pop(&self) -> Option<ScanTask> {
        let mut st = self.inner.lock().unwrap();
        st.waiting += 1;
        while st.queue.is_empty() {
            if st.waiting >= st.total {
                self.cv.notify_all();
                return None;
            }
            st = self.cv.wait(st).unwrap();
        }
        st.waiting -= 1;
        st.queue.pop_back()
    }

    // Main thread variant: polls the UI/input while waiting for work so the
    // scan never appears frozen when all workers are busy in their own stacks.
    fn wait_pop_main(&self) -> Option<ScanTask> {
        let mut st = self.inner.lock().unwrap();
        st.waiting += 1;
        loop {
            if let Some(t) = st.queue.pop_back() {
                st.waiting -= 1;
                return Some(t);
            }
            if st.waiting >= st.total {
                self.cv.notify_all();
                return None;
            }
            let (g, res) = self
                .cv
                .wait_timeout(st, std::time::Duration::from_millis(30))
                .unwrap();
            st = g;
            if res.timed_out() {
                drop(st);
                crate::handle_event(false, false);
                st = self.inner.lock().unwrap();
            }
        }
    }
}

fn entry_ext(st: &Stat, extended: bool) -> Option<Box<Ext>> {
    if extended {
        Some(Box::new(st.ext.clone()))
    } else {
        None
    }
}

fn append_special(
    entries: &mut Vec<Entry>,
    name: &[u8],
    t: EType,
    dir: &Arc<DirSlot>,
    progress: &ThreadProgress,
) {
    entries.push(Entry {
        name: Arc::from(name),
        data: EntryData::Special(t),
        ext: None,
    });
    progress.add_files(1);
    if t == EType::Err {
        set_last_error(dir.child_path(name));
    }
}

fn scan_worker(
    thread_num: usize,
    queue: Arc<WorkQueue>,
    opts: Arc<ScanOpts>,
    progress: Arc<ThreadProgress>,
    initial: Option<ScanTask>,
) {
    let mut local: Vec<ScanTask> = Vec::new();
    if let Some(t) = initial {
        local.push(t);
    }
    let mut buf = vec![0u8; 64 * 1024];
    let mut namebuf = Vec::with_capacity(4096);
    loop {
        let task = if let Some(t) = local.pop() {
            t
        } else {
            let popped = if thread_num == 0 {
                queue.wait_pop_main()
            } else {
                queue.wait_pop()
            };
            match popped {
                Some(t) => t,
                None => break,
            }
        };
        {
            let mut cur = progress.current.lock().unwrap();
            *cur = Some(task.dir.clone());
        }
        scan_task(
            &task,
            &opts,
            &queue,
            &mut local,
            &progress,
            thread_num,
            &mut buf,
            &mut namebuf,
        );
        if thread_num == 0 {
            crate::handle_event(false, false);
        }
    }
    *progress.current.lock().unwrap() = None;
}

fn scan_task(
    task: &ScanTask,
    opts: &ScanOpts,
    queue: &Arc<WorkQueue>,
    local: &mut Vec<ScanTask>,
    progress: &Arc<ThreadProgress>,
    thread_num: usize,
    buf: &mut Vec<u8>,
    namebuf: &mut Vec<u8>,
) {
    let dir = &task.dir;
    // If the parent did not pass an already-open fd, open the directory here
    // in the worker. This keeps directory opening parallel and avoids holding
    // one fd per queued subdirectory.
    let lazy_fd: Option<OwnedFd> = if task.fd.is_some() {
        None
    } else {
        let path = dir.path();
        let cp = match util::cstring(&path) {
            Ok(c) => c,
            Err(_) => {
                dir.set_read_error();
                set_last_error(path);
                dir.set_entries(Vec::new());
                return;
            }
        };
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        let fd = unsafe { libc::open(cp.as_ptr(), flags) };
        if fd < 0 {
            dir.set_read_error();
            set_last_error(path);
            dir.set_entries(Vec::new());
            return;
        }
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let dirfd = task
        .fd
        .as_ref()
        .map(|f| f.as_raw_fd())
        .or_else(|| lazy_fd.as_ref().map(|f| f.as_raw_fd()))
        .unwrap();
    let mut entries: Vec<Entry> = Vec::new();
    let mut processed: usize = 0;

    loop {
        let n = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                dirfd as libc::c_long,
                buf.as_mut_ptr() as *mut _,
                buf.len() as libc::c_long,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            dir.set_read_error();
            set_last_error(dir.path());
            break;
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        let mut off = 0usize;
        while off + 19 <= n {
            let reclen =
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off + 16) as *const u16) }
                    as usize;
            if reclen == 0 || off + reclen > n {
                break;
            }
            let name_area = &buf[off + 19..off + reclen];
            let name_len = name_area
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_area.len());
            let name = &name_area[..name_len];
            off += reclen;
            if name.is_empty() || name == b"." || name == b".." {
                continue;
            }
            processed += 1;

            namebuf.clear();
            namebuf.extend_from_slice(name);
            namebuf.push(0);
            let cname = unsafe { CStr::from_bytes_with_nul_unchecked(namebuf) };

            let excluded = task.patterns.match_name(name);
            if excluded == Some(false) {
                append_special(&mut entries, name, EType::Pattern, dir, progress);
                continue;
            }

            let mut symlink = false;
            let mut st = match stat_at(dirfd, cname, false, &mut symlink) {
                Ok(s) => s,
                Err(_) => {
                    append_special(&mut entries, name, EType::Err, dir, progress);
                    continue;
                }
            };

            if opts.follow_symlinks && symlink {
                let mut link2 = false;
                if let Ok(nst) = stat_at(dirfd, cname, true, &mut link2) {
                    if nst.etype != EType::Dir {
                        st = nst;
                        if st.etype == EType::Link && st.dev != task.dev {
                            st.etype = EType::Reg;
                            st.nlink = 1;
                        }
                    }
                }
            }

            if opts.same_fs && st.dev != task.dev {
                append_special(&mut entries, name, EType::OtherFs, dir, progress);
                continue;
            }

            if st.etype != EType::Dir {
                progress.add_files(1);
                let blocks = st.blocks;
                let divisor = st.nlink.max(1) as u64;
                progress.add_bytes(blocks.saturating_mul(512) / divisor);
                let nm: Name = Arc::from(name);
                let data = match st.etype {
                    EType::Reg => EntryData::Reg {
                        blocks,
                        size: st.size,
                    },
                    EType::NonReg => EntryData::NonReg {
                        blocks,
                        size: st.size,
                    },
                    EType::Link => EntryData::Link {
                        blocks,
                        size: st.size,
                        ino: st.ino,
                        nlink: st.nlink,
                    },
                    _ => EntryData::Reg {
                        blocks,
                        size: st.size,
                    },
                };
                entries.push(Entry {
                    name: nm,
                    data,
                    ext: entry_ext(&st, opts.extended),
                });
                continue;
            }

            if excluded == Some(true) {
                append_special(&mut entries, name, EType::Pattern, dir, progress);
                continue;
            }

            let mut child_fd: Option<OwnedFd> = None;
            if opts.exclude_caches || opts.exclude_kernfs {
                let oflags =
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
                let fd = unsafe { libc::openat(dirfd, cname.as_ptr(), oflags) };
                if fd < 0 {
                    progress.add_files(1);
                    progress.add_bytes(st.blocks.saturating_mul(512));
                    let child = DirSlot::new(
                        Arc::from(name),
                        Some(Arc::downgrade(dir)),
                        st.dev,
                        st.blocks,
                        st.size,
                        if opts.extended {
                            Some(st.ext.clone())
                        } else {
                            None
                        },
                    );
                    child.set_read_error();
                    set_last_error(dir.child_path(name));
                    entries.push(Entry {
                        name: Arc::from(name),
                        data: EntryData::Dir(child),
                        ext: None,
                    });
                    continue;
                }
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                if cfg!(target_os = "linux")
                    && opts.exclude_kernfs
                    && st.dev != task.dev
                    && is_kernfs(fd.as_raw_fd())
                {
                    append_special(&mut entries, name, EType::Kernfs, dir, progress);
                    continue;
                }
                if opts.exclude_caches && is_cache_dir(fd.as_raw_fd()) {
                    append_special(&mut entries, name, EType::Pattern, dir, progress);
                    continue;
                }
                child_fd = Some(fd);
            }

            progress.add_files(1);
            progress.add_bytes(st.blocks.saturating_mul(512));
            let child = DirSlot::new(
                Arc::from(name),
                Some(Arc::downgrade(dir)),
                st.dev,
                st.blocks,
                st.size,
                if opts.extended {
                    Some(st.ext.clone())
                } else {
                    None
                },
            );
            entries.push(Entry {
                name: Arc::from(name),
                data: EntryData::Dir(child.clone()),
                ext: None,
            });
            let nt = ScanTask {
                fd: child_fd,
                dir: child,
                dev: st.dev,
                patterns: task.patterns.enter(name),
            };
            if opts.threads == 1 {
                local.push(nt);
            } else if let Err(t) = queue.try_push(nt) {
                local.push(t);
            }

            if thread_num == 0 && (processed & 31) == 0 {
                crate::handle_event(false, false);
            }
        }
        if thread_num == 0 && (processed & 31) == 0 {
            crate::handle_event(false, false);
            processed += 1;
        }
    }
    dir.set_entries(entries);
}

pub fn realpath_bytes(path: &[u8]) -> Vec<u8> {
    let c = match util::cstring(path) {
        Ok(c) => c,
        Err(_) => return path.to_vec(),
    };
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    let r = unsafe { libc::realpath(c.as_ptr(), buf.as_mut_ptr() as *mut libc::c_char) };
    if r.is_null() {
        return path.to_vec();
    }
    let bytes = unsafe { CStr::from_ptr(r) }.to_bytes();
    bytes.to_vec()
}

pub fn scan(path: &[u8]) -> io::Result<Arc<DirSlot>> {
    let opts = Arc::new(ScanOpts::from_config());
    exclude::finish_init();
    clear_progress();
    set_state(ScanState::Running);

    let cpath = util::cstring(path)?;
    let mut symlink = false;
    let root_stat = stat_at(libc::AT_FDCWD, &cpath, true, &mut symlink)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };

    let root = DirSlot::new(
        Arc::from(path),
        None,
        root_stat.dev,
        root_stat.blocks,
        root_stat.size,
        if opts.extended {
            Some(root_stat.ext.clone())
        } else {
            None
        },
    );
    let root_patterns = exclude::get_patterns(path);
    let root_task = ScanTask {
        fd: Some(fd),
        dir: root.clone(),
        dev: root_stat.dev,
        patterns: root_patterns,
    };

    let nthreads = opts.threads.max(1);
    let progress_threads: Vec<Arc<ThreadProgress>> =
        (0..nthreads).map(|_| ThreadProgress::new()).collect();
    *PROGRESS.threads.write().unwrap() = progress_threads.clone();

    let queue = WorkQueue::new(nthreads);

    let mut handles = Vec::new();
    for t in 1..nthreads {
        let q = queue.clone();
        let o = opts.clone();
        let p = progress_threads[t].clone();
        let h = std::thread::Builder::new()
            .name(format!("ncdu-scan-{}", t))
            .spawn(move || scan_worker(t, q, o, p, None))
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
        handles.push(h);
    }
    scan_worker(
        0,
        queue.clone(),
        opts.clone(),
        progress_threads[0].clone(),
        Some(root_task),
    );
    for h in handles {
        let _ = h.join();
    }

    crate::model::recalculate_stats(&root);
    set_state(ScanState::Done);
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_cache_tag_len() {
        assert_eq!(CACHE_TAG.len(), 43);
    }
}
