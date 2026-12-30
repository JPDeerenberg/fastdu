// SPDX-License-Identifier: MIT
// File/directory deletion UI and filesystem operations.

use std::io;
use std::os::unix::ffi::OsStringExt;
use std::sync::{Arc, LazyLock, Mutex};

use crate::browser;
use crate::config;
use crate::model::{self, DirSlot, EType, Entry, EntryData, Name};
use crate::scan;
use crate::ui::{self, Boxed, Style};
use crate::util;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DelState {
    Confirm,
    Busy,
    Err,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmOpt {
    Yes,
    No,
    Ignore,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrOpt {
    Abort,
    Ignore,
    All,
}

struct DelCtx {
    parent: Option<Arc<DirSlot>>,
    name: Name,
    is_dir: bool,
    next_hash: Option<u64>,
    path: Vec<u8>,
    state: DelState,
    confirm: ConfirmOpt,
    err_opt: ErrOpt,
    error_msg: String,
}

impl DelCtx {
    fn new() -> Self {
        DelCtx {
            parent: None,
            name: Arc::from(&b""[..]),
            is_dir: false,
            next_hash: None,
            path: Vec::new(),
            state: DelState::Confirm,
            confirm: ConfirmOpt::No,
            err_opt: ErrOpt::Abort,
            error_msg: String::new(),
        }
    }
}

static CTX: LazyLock<Mutex<DelCtx>> = LazyLock::new(|| Mutex::new(DelCtx::new()));

pub fn setup(parent: Arc<DirSlot>, name: Name, is_dir: bool, next_hash: Option<u64>) {
    let mut c = CTX.lock().unwrap();
    c.parent = Some(parent.clone());
    let mut p = parent.path_relative();
    if !p.ends_with(b"/") {
        p.push(b'/');
    }
    p.extend_from_slice(&name);
    c.path = p;
    c.name = name;
    c.is_dir = is_dir;
    c.next_hash = next_hash;
    let confirm_delete = config::with_cfg(|cfg| cfg.confirm_delete);
    c.state = if confirm_delete {
        DelState::Confirm
    } else {
        DelState::Busy
    };
    c.confirm = ConfirmOpt::No;
}

enum Outcome {
    Deleted,
    NotDeleted,
    Aborted,
}

fn handle_err(e: io::Error) -> bool {
    if config::with_cfg(|c| c.ignore_delete_errors) {
        return false;
    }
    {
        let mut c = CTX.lock().unwrap();
        c.error_msg = util::error_string(&e);
        c.state = DelState::Err;
    }
    while crate::state() == crate::State::Delete && CTX.lock().unwrap().state == DelState::Err {
        crate::handle_event(true, false);
    }
    crate::state() != crate::State::Delete
}

fn delete_fs(path: &[u8], data: &EntryData) -> Outcome {
    if crate::state() != crate::State::Delete {
        return Outcome::Aborted;
    }
    crate::handle_event(false, false);
    if crate::state() != crate::State::Delete {
        return Outcome::Aborted;
    }
    let cp = match util::cstring(path) {
        Ok(c) => c,
        Err(_) => return Outcome::NotDeleted,
    };
    match data {
        EntryData::Dir(d) => {
            let fd = unsafe {
                libc::open(
                    cp.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if fd < 0 {
                let e = io::Error::last_os_error();
                return if handle_err(e) {
                    Outcome::Aborted
                } else {
                    Outcome::NotDeleted
                };
            }
            unsafe { libc::close(fd) };
            let children: Vec<(Name, EntryData)> = {
                let inner = d.inner.lock().unwrap();
                inner
                    .entries
                    .iter()
                    .map(|e| (e.name.clone(), e.data.clone()))
                    .collect()
            };
            for (cname, cdata) in children {
                let mut cpath = path.to_vec();
                if !cpath.ends_with(b"/") {
                    cpath.push(b'/');
                }
                cpath.extend_from_slice(&cname);
                match delete_fs(&cpath, &cdata) {
                    Outcome::Aborted => return Outcome::Aborted,
                    Outcome::Deleted => {
                        let mut inner = d.inner.lock().unwrap();
                        if let Some(pos) = inner.entries.iter().position(|e| e.name == cname) {
                            inner.entries.remove(pos);
                        }
                    }
                    Outcome::NotDeleted => {}
                }
            }
            let r = unsafe { libc::rmdir(cp.as_ptr()) };
            if r != 0 {
                let e = io::Error::last_os_error();
                let remaining = d.inner.lock().unwrap().entries.len();
                let enotempty =
                    matches!(e.raw_os_error(), Some(libc::ENOTEMPTY) | Some(libc::EEXIST));
                if enotempty && remaining > 0 {
                    return Outcome::NotDeleted;
                }
                return if handle_err(e) {
                    Outcome::Aborted
                } else {
                    Outcome::NotDeleted
                };
            }
            Outcome::Deleted
        }
        _ => {
            let r = unsafe { libc::unlink(cp.as_ptr()) };
            if r != 0 {
                let e = io::Error::last_os_error();
                return if handle_err(e) {
                    Outcome::Aborted
                } else {
                    Outcome::NotDeleted
                };
            }
            Outcome::Deleted
        }
    }
}

fn remove_entry(parent: &Arc<DirSlot>, name: &[u8]) -> bool {
    let mut inner = parent.inner.lock().unwrap();
    if let Some(pos) = inner.entries.iter().position(|e| e.name.as_ref() == name) {
        inner.entries.remove(pos);
        true
    } else {
        false
    }
}

fn run_delete_command(path: &[u8]) {
    let delete_command = config::with_cfg(|c| c.delete_command.clone());
    let mut cmd_bytes = delete_command.clone();
    cmd_bytes.extend_from_slice(b" \"$NCDU_DELETE_PATH\"");
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(std::ffi::OsString::from_vec(cmd_bytes));
    cmd.env(
        "NCDU_DELETE_PATH",
        std::ffi::OsString::from_vec(path.to_vec()),
    );
    ui::run_command(&mut cmd, true);
}

fn hash_current() -> u64 {
    let c = CTX.lock().unwrap();
    util::name_hash(&c.name)
}

pub fn run() -> Option<u64> {
    // Wait for confirmation.
    loop {
        let st = CTX.lock().unwrap().state;
        if crate::state() != crate::State::Delete || st != DelState::Confirm {
            break;
        }
        crate::handle_event(true, false);
    }
    if crate::state() != crate::State::Delete {
        return Some(hash_current());
    }

    let (parent, name, display_path, next_hash) = {
        let c = CTX.lock().unwrap();
        (
            c.parent.clone().unwrap(),
            c.name.clone(),
            c.path.clone(),
            c.next_hash,
        )
    };
    let _ = display_path;
    let mut path = parent.path();
    if !path.ends_with(b"/") {
        path.push(b'/');
    }
    path.extend_from_slice(&name);
    let delete_command_empty = config::with_cfg(|c| c.delete_command.is_empty());
    let selected_data = {
        let inner = parent.inner.lock().unwrap();
        inner
            .entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.data.clone())
    };
    let Some(data) = selected_data else {
        return Some(util::name_hash(&name));
    };

    if delete_command_empty {
        let outcome = delete_fs(&path, &data);
        if let Outcome::Deleted = outcome {
            remove_entry(&parent, &name);
        }
        let root = browser::root_slot();
        model::recalculate_stats(&root);
        match outcome {
            Outcome::Deleted => next_hash.or_else(|| Some(util::name_hash(&name))),
            _ => Some(util::name_hash(&name)),
        }
    } else {
        // Run custom command, then re-stat and update the tree.
        {
            let mut c = CTX.lock().unwrap();
            c.state = DelState::Busy;
        }
        run_delete_command(&path);
        let cp = match util::cstring(&path) {
            Ok(c) => c,
            Err(_) => return Some(util::name_hash(&name)),
        };
        let mut symlink = false;
        let st = scan::stat_at(libc::AT_FDCWD, &cp, false, &mut symlink);
        let root = browser::root_slot();
        match st {
            Err(_) => {
                // Assume deletion succeeded.
                remove_entry(&parent, &name);
                model::recalculate_stats(&root);
                next_hash.or_else(|| Some(util::name_hash(&name)))
            }
            Ok(st) => {
                let old_is_dir = matches!(data, EntryData::Dir(_));
                if old_is_dir && st.etype == EType::Dir {
                    if let Ok(new_root) = scan::scan(&path) {
                        if let EntryData::Dir(d) = &data {
                            model::replace_dir_contents(d, new_root);
                        }
                    }
                    model::recalculate_stats(&root);
                    Some(util::name_hash(&name))
                } else {
                    let ext = if config::with_cfg(|c| c.extended) && !st.ext.is_empty() {
                        Some(Box::new(st.ext.clone()))
                    } else {
                        None
                    };
                    let newdata = match st.etype {
                        EType::Dir => {
                            // Old was not a dir, new is a dir: make an empty dir placeholder.
                            let d = DirSlot::new(
                                name.clone(),
                                Some(Arc::downgrade(&parent)),
                                st.dev,
                                st.blocks,
                                st.size,
                                if config::with_cfg(|c| c.extended) {
                                    Some(st.ext.clone())
                                } else {
                                    None
                                },
                            );
                            EntryData::Dir(d)
                        }
                        EType::Reg => EntryData::Reg {
                            blocks: st.blocks,
                            size: st.size,
                        },
                        EType::NonReg => EntryData::NonReg {
                            blocks: st.blocks,
                            size: st.size,
                        },
                        EType::Link => EntryData::Link {
                            blocks: st.blocks,
                            size: st.size,
                            ino: st.ino,
                            nlink: st.nlink,
                        },
                        t => EntryData::Special(t),
                    };
                    {
                        let mut inner = parent.inner.lock().unwrap();
                        if let Some(pos) = inner.entries.iter().position(|e| e.name == name) {
                            inner.entries[pos] = Entry {
                                name: name.clone(),
                                data: newdata,
                                ext,
                            };
                        }
                    }
                    model::recalculate_stats(&root);
                    Some(util::name_hash(&name))
                }
            }
        }
    }
}

fn draw_confirm(c: &DelCtx) {
    browser::draw();
    let bxi = Boxed::create(6, 60, b"Confirm delete");
    bxi.mv(1, 2);
    let delete_command = config::with_cfg(|cfg| cfg.delete_command.clone());
    if delete_command.is_empty() {
        ui::addstr(b"Are you sure you want to delete \"");
        let s = ui::shorten_ui(&c.name, 21);
        ui::addstr(&s);
        ui::addch(b'"' as u32);
        if !c.is_dir {
            ui::addch(b'?' as u32);
        } else {
            bxi.mv(2, 18);
            ui::addstr(b"and all of its contents?");
        }
    } else {
        ui::addstr(b"Are you sure you want to run \"");
        let s = ui::shorten_ui(&delete_command, 25);
        ui::addstr(&s);
        ui::addch(b'"' as u32);
        bxi.mv(2, 4);
        ui::addstr(b"on \"");
        let s = ui::shorten_ui(&c.name, 50);
        ui::addstr(&s);
        ui::addch(b'"' as u32);
    }
    bxi.mv(4, 15);
    ui::style(if c.confirm == ConfirmOpt::Yes {
        Style::Sel
    } else {
        Style::Default
    });
    ui::addstr(b"yes");
    bxi.mv(4, 25);
    ui::style(if c.confirm == ConfirmOpt::No {
        Style::Sel
    } else {
        Style::Default
    });
    ui::addstr(b"no");
    bxi.mv(4, 31);
    ui::style(if c.confirm == ConfirmOpt::Ignore {
        Style::Sel
    } else {
        Style::Default
    });
    ui::addstr(b"don't ask me again");
    let col = match c.confirm {
        ConfirmOpt::Yes => 15,
        ConfirmOpt::No => 25,
        ConfirmOpt::Ignore => 31,
    };
    bxi.mv(4, col);
}

fn draw_busy(c: &DelCtx) {
    let bxi = Boxed::create(6, 60, b"Deleting...");
    bxi.mv(2, 2);
    let s = ui::shorten_ui(&c.path, 56);
    ui::addstr(&s);
    bxi.mv(4, 41);
    ui::addstr(b"Press ");
    ui::style(Style::Key);
    ui::addch(b'q' as u32);
    ui::style(Style::Default);
    ui::addstr(b" to abort");
}

fn draw_err(c: &DelCtx) {
    let bxi = Boxed::create(6, 60, b"Error");
    bxi.mv(1, 2);
    ui::addstr(b"Error deleting ");
    let s = ui::shorten_ui(&c.path, 41);
    ui::addstr(&s);
    bxi.mv(2, 4);
    ui::addstr(c.error_msg.as_bytes());
    bxi.mv(4, 14);
    ui::style(if c.err_opt == ErrOpt::Abort {
        Style::Sel
    } else {
        Style::Default
    });
    ui::addstr(b"abort");
    bxi.mv(4, 23);
    ui::style(if c.err_opt == ErrOpt::Ignore {
        Style::Sel
    } else {
        Style::Default
    });
    ui::addstr(b"ignore");
    bxi.mv(4, 33);
    ui::style(if c.err_opt == ErrOpt::All {
        Style::Sel
    } else {
        Style::Default
    });
    ui::addstr(b"ignore all");
    let col = match c.err_opt {
        ErrOpt::Abort => 14,
        ErrOpt::Ignore => 23,
        ErrOpt::All => 33,
    };
    bxi.mv(4, col);
}

pub fn draw() {
    let c = CTX.lock().unwrap();
    match c.state {
        DelState::Confirm => draw_confirm(&c),
        DelState::Busy => draw_busy(&c),
        DelState::Err => draw_err(&c),
    }
}

pub fn key_input(ch: i32) {
    let mut c = CTX.lock().unwrap();
    match c.state {
        DelState::Confirm => match ch {
            x if x == b'h' as i32 || x == ui::KEY_LEFT => {
                c.confirm = if c.confirm == ConfirmOpt::Ignore {
                    ConfirmOpt::No
                } else {
                    ConfirmOpt::Yes
                };
            }
            x if x == b'l' as i32 || x == ui::KEY_RIGHT => {
                c.confirm = if c.confirm == ConfirmOpt::Yes {
                    ConfirmOpt::No
                } else {
                    ConfirmOpt::Ignore
                };
            }
            x if x == b'q' as i32 => crate::set_state(crate::State::Browse),
            x if x == 10 || x == 13 => match c.confirm {
                ConfirmOpt::Yes => c.state = DelState::Busy,
                ConfirmOpt::No => crate::set_state(crate::State::Browse),
                ConfirmOpt::Ignore => {
                    config::with_cfg_mut(|cfg| cfg.confirm_delete = false);
                    c.state = DelState::Busy;
                }
            },
            _ => {}
        },
        DelState::Busy => {
            if ch == b'q' as i32 {
                crate::set_state(crate::State::Browse);
            }
        }
        DelState::Err => match ch {
            x if x == b'h' as i32 || x == ui::KEY_LEFT => {
                c.err_opt = if c.err_opt == ErrOpt::All {
                    ErrOpt::Ignore
                } else {
                    ErrOpt::Abort
                };
            }
            x if x == b'l' as i32 || x == ui::KEY_RIGHT => {
                c.err_opt = if c.err_opt == ErrOpt::Abort {
                    ErrOpt::Ignore
                } else {
                    ErrOpt::All
                };
            }
            x if x == b'q' as i32 => crate::set_state(crate::State::Browse),
            x if x == 10 || x == 13 => match c.err_opt {
                ErrOpt::Abort => crate::set_state(crate::State::Browse),
                ErrOpt::Ignore => c.state = DelState::Busy,
                ErrOpt::All => {
                    config::with_cfg_mut(|cfg| cfg.ignore_delete_errors = true);
                    c.state = DelState::Busy;
                }
            },
            _ => {}
        },
    }
}
