// SPDX-License-Identifier: MIT
// Core in-memory tree model and statistics.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

pub type Name = Arc<[u8]>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EType {
    Dir = 0,
    Reg = 1,
    NonReg = 2,
    Link = 3,
    Err = -1,
    Pattern = -2,
    OtherFs = -3,
    Kernfs = -4,
}

impl EType {
    pub fn from_i32(n: i32) -> Option<EType> {
        Some(match n {
            0 => EType::Dir,
            1 => EType::Reg,
            2 => EType::NonReg,
            3 => EType::Link,
            -1 => EType::Err,
            -2 => EType::Pattern,
            -3 => EType::OtherFs,
            -4 => EType::Kernfs,
            _ => return None,
        })
    }
    pub fn to_i32(self) -> i32 {
        self as i32
    }
    pub fn is_directory(self) -> bool {
        matches!(self, EType::Dir | EType::OtherFs | EType::Kernfs)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Ext {
    pub hasmtime: bool,
    pub hasuid: bool,
    pub hasgid: bool,
    pub hasmode: bool,
    pub mtime: u64,
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
}

impl Ext {
    pub fn is_empty(&self) -> bool {
        !self.hasmtime && !self.hasuid && !self.hasgid && !self.hasmode
    }
}

#[derive(Clone)]
pub enum EntryData {
    Dir(Arc<DirSlot>),
    Reg {
        blocks: u64,
        size: u64,
    },
    NonReg {
        blocks: u64,
        size: u64,
    },
    Link {
        blocks: u64,
        size: u64,
        ino: u64,
        nlink: u32,
    },
    Special(EType),
}

pub struct Entry {
    pub name: Name,
    pub data: EntryData,
    pub ext: Option<Box<Ext>>,
}

#[derive(Clone)]
pub struct DirSnapshot {
    pub name: Name,
    pub dev: u64,
    pub blocks: u64,
    pub size: u64,
    pub items: u32,
    pub shared_blocks: u64,
    pub shared_size: u64,
    pub read_error: bool,
    pub suberr: bool,
    pub own_blocks: u64,
    pub own_size: u64,
    pub own_ext: Option<Ext>,
    pub display_ext: Option<Ext>,
    pub entry_count: usize,
}

pub struct DirInner {
    pub name: Name,
    pub parent: Option<Weak<DirSlot>>,
    pub dev: u64,
    pub entries: Vec<Entry>,
    pub read_error: bool,
    pub suberr: bool,
    pub own_blocks: u64,
    pub own_size: u64,
    pub own_ext: Option<Box<Ext>>,
    pub blocks: u64,
    pub size: u64,
    pub shared_blocks: u64,
    pub shared_size: u64,
    pub items: u32,
    pub display_ext: Option<Box<Ext>>,
}

pub struct DirSlot {
    pub inner: Mutex<DirInner>,
}

impl DirSlot {
    pub fn new(
        name: Name,
        parent: Option<Weak<DirSlot>>,
        dev: u64,
        own_blocks: u64,
        own_size: u64,
        own_ext: Option<Ext>,
    ) -> Arc<DirSlot> {
        let ext_box = own_ext.clone().map(Box::new);
        let disp = own_ext.clone().map(Box::new);
        Arc::new(DirSlot {
            inner: Mutex::new(DirInner {
                name,
                parent,
                dev,
                entries: Vec::new(),
                read_error: false,
                suberr: false,
                own_blocks,
                own_size,
                own_ext: ext_box,
                blocks: own_blocks,
                size: own_size,
                shared_blocks: 0,
                shared_size: 0,
                items: 0,
                display_ext: disp,
            }),
        })
    }

    pub fn parent(&self) -> Option<Arc<DirSlot>> {
        self.inner
            .lock()
            .unwrap()
            .parent
            .as_ref()
            .and_then(|w| w.upgrade())
    }

    pub fn name(&self) -> Name {
        self.inner.lock().unwrap().name.clone()
    }

    pub fn dev(&self) -> u64 {
        self.inner.lock().unwrap().dev
    }

    pub fn snapshot(&self) -> DirSnapshot {
        let i = self.inner.lock().unwrap();
        DirSnapshot {
            name: i.name.clone(),
            dev: i.dev,
            blocks: i.blocks,
            size: i.size,
            items: i.items,
            shared_blocks: i.shared_blocks,
            shared_size: i.shared_size,
            read_error: i.read_error,
            suberr: i.suberr,
            own_blocks: i.own_blocks,
            own_size: i.own_size,
            own_ext: i.own_ext.as_ref().map(|e| (**e).clone()),
            display_ext: i.display_ext.as_ref().map(|e| (**e).clone()),
            entry_count: i.entries.len(),
        }
    }

    pub fn set_read_error(&self) {
        self.inner.lock().unwrap().read_error = true;
    }

    pub fn set_entries(&self, entries: Vec<Entry>) {
        self.inner.lock().unwrap().entries = entries;
    }

    pub fn path(&self) -> Vec<u8> {
        let mut components: Vec<Name> = Vec::new();
        let mut cur = Some(self.inner.lock().unwrap().name.clone());
        let mut parent = self.parent();
        // Include this directory's own name first.
        if let Some(n) = cur.take() {
            components.push(n);
        }
        while let Some(p) = parent {
            let pn = p.inner.lock().unwrap().name.clone();
            let pp = p
                .inner
                .lock()
                .unwrap()
                .parent
                .as_ref()
                .and_then(|w| w.upgrade());
            components.push(pn);
            parent = pp;
        }
        let mut out: Vec<u8> = Vec::new();
        for (idx, n) in components.iter().rev().enumerate() {
            if idx != 0 && !out.ends_with(b"/") {
                out.push(b'/');
            }
            out.extend_from_slice(n);
        }
        out
    }

    pub fn path_relative(&self) -> Vec<u8> {
        let mut components: Vec<Name> = Vec::new();
        let mut parent = self.parent();
        while let Some(p) = parent {
            let pn = p.inner.lock().unwrap().name.clone();
            let pp = p
                .inner
                .lock()
                .unwrap()
                .parent
                .as_ref()
                .and_then(|w| w.upgrade());
            // Skip the scanned root (its name is a full path), matching
            // Zig's fmtPath(withRoot=false) used for hardlink listings.
            if pp.is_some() {
                components.push(pn);
            }
            parent = pp;
        }
        let mut out: Vec<u8> = Vec::new();
        for (idx, n) in components.iter().rev().enumerate() {
            if idx != 0 {
                out.push(b'/');
            }
            out.extend_from_slice(n);
        }
        out
    }

    pub fn child_path(&self, name: &[u8]) -> Vec<u8> {
        let mut p = self.path();
        if !p.ends_with(b"/") {
            p.push(b'/');
        }
        p.extend_from_slice(name);
        p
    }
}

/// Replace the contents/stats of `target` with those of `new_root`,
/// preserving target's identity (Arc pointer), name and parent link.
pub fn replace_dir_contents(target: &Arc<DirSlot>, new_root: Arc<DirSlot>) {
    let (new_entries, own_blocks, own_size, own_ext, dev, read_error, suberr) = {
        let mut ni = new_root.inner.lock().unwrap();
        let entries = std::mem::take(&mut ni.entries);
        (
            entries,
            ni.own_blocks,
            ni.own_size,
            ni.own_ext.clone(),
            ni.dev,
            ni.read_error,
            ni.suberr,
        )
    };
    let mut ti = target.inner.lock().unwrap();
    ti.entries = new_entries;
    ti.own_blocks = own_blocks;
    ti.own_size = own_size;
    ti.own_ext = own_ext;
    ti.dev = dev;
    ti.read_error = read_error;
    ti.suberr = suberr;
    let weak = Arc::downgrade(target);
    for e in ti.entries.iter_mut() {
        if let EntryData::Dir(child) = &e.data {
            child.inner.lock().unwrap().parent = Some(weak.clone());
        }
    }
}

#[derive(Clone)]
pub struct LinkInfo {
    pub parent: Arc<DirSlot>,
    pub name: Name,
    pub blocks: u64,
    pub size: u64,
    pub nlink: u32,
}

pub static LINKS: LazyLock<RwLock<HashMap<(u64, u64), Vec<LinkInfo>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn aggregate_dir(dir: &Arc<DirSlot>, occurrences: &mut HashMap<(u64, u64), Vec<LinkInfo>>) {
    let mut inner = dir.inner.lock().unwrap();
    let mut blocks = inner.own_blocks;
    let mut size = inner.own_size;
    let mut items: u32 = 0;
    let mut suberr = false;
    let mut mtime_max: u64 = inner.own_ext.as_ref().map(|e| e.mtime).unwrap_or(0);
    let n = inner.entries.len();
    for idx in 0..n {
        // Extract the information we need without holding a borrow across recursion.
        let name: Name;
        let kind;
        {
            let e = &inner.entries[idx];
            name = e.name.clone();
            kind = match &e.data {
                EntryData::Dir(d) => Some((*d).clone()),
                _ => None,
            };
            if let Some(ext) = &e.ext {
                if ext.mtime > mtime_max {
                    mtime_max = ext.mtime;
                }
            }
        }
        if let Some(child) = kind {
            aggregate_dir(&child, occurrences);
            let cs = child.snapshot();
            blocks = blocks.saturating_add(cs.blocks);
            size = size.saturating_add(cs.size);
            items = items.saturating_add(1).saturating_add(cs.items);
            if cs.read_error || cs.suberr {
                suberr = true;
            }
            if let Some(ce) = cs.display_ext {
                if ce.mtime > mtime_max {
                    mtime_max = ce.mtime;
                }
            }
            continue;
        }
        let e = &inner.entries[idx];
        match &e.data {
            EntryData::Dir(_) => unreachable!(),
            EntryData::Reg { blocks: b, size: s } | EntryData::NonReg { blocks: b, size: s } => {
                blocks = blocks.saturating_add(*b);
                size = size.saturating_add(*s);
                items = items.saturating_add(1);
            }
            EntryData::Link {
                blocks: b,
                size: s,
                ino,
                nlink,
            } => {
                items = items.saturating_add(1);
                let key = (inner.dev, *ino);
                occurrences.entry(key).or_default().push(LinkInfo {
                    parent: (*dir).clone(),
                    name,
                    blocks: *b,
                    size: *s,
                    nlink: *nlink,
                });
            }
            EntryData::Special(t) => {
                items = items.saturating_add(1);
                if *t == EType::Err {
                    suberr = true;
                }
            }
        }
    }
    inner.blocks = blocks;
    inner.size = size;
    inner.items = items;
    inner.shared_blocks = 0;
    inner.shared_size = 0;
    inner.suberr = suberr;
    if let Some(ext) = inner.own_ext.as_mut() {
        let mut d = (**ext).clone();
        d.mtime = mtime_max;
        inner.display_ext = Some(Box::new(d));
    } else {
        inner.display_ext = None;
    }
}

/// Recalculate all cumulative statistics and hardlink shared sizes for a tree.
pub fn recalculate_stats(root: &Arc<DirSlot>) {
    let mut occurrences: HashMap<(u64, u64), Vec<LinkInfo>> = HashMap::new();
    aggregate_dir(root, &mut occurrences);

    let mut out_links: HashMap<(u64, u64), Vec<LinkInfo>> = HashMap::new();
    for (key, occs) in occurrences {
        if occs.is_empty() {
            continue;
        }
        let first_nlink = occs[0].nlink;
        let inconsistent = occs.iter().any(|o| o.nlink != first_nlink);
        let observed = occs.len() as u64;
        let total_nlink: u64 = if !inconsistent && (first_nlink as u64) >= observed {
            first_nlink as u64
        } else {
            observed
        };
        let mut dirs: HashMap<usize, (Arc<DirSlot>, u64)> = HashMap::new();
        for o in &occs {
            let mut cur = Some(o.parent.clone());
            while let Some(d) = cur {
                let id = Arc::as_ptr(&d) as usize;
                let entry = dirs.entry(id).or_insert((d.clone(), 0));
                entry.1 += 1;
                cur = d.parent();
            }
        }
        let b = occs[0].blocks;
        let s = occs[0].size;
        for (_, (dir, count)) in &dirs {
            let mut inner = dir.inner.lock().unwrap();
            inner.blocks = inner.blocks.saturating_add(b);
            inner.size = inner.size.saturating_add(s);
            if *count < total_nlink {
                inner.shared_blocks = inner.shared_blocks.saturating_add(b);
                inner.shared_size = inner.shared_size.saturating_add(s);
            }
        }
        out_links.insert(key, occs);
    }
    *LINKS.write().unwrap() = out_links;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_accounting() {
        // root/ a/ f (link) ; root/ b/ g (same inode) nlink=2
        let root = DirSlot::new(b"root".to_vec().into(), None, 1, 0, 0, None);
        let a = DirSlot::new(
            b"a".to_vec().into(),
            Some(Arc::downgrade(&root)),
            1,
            0,
            0,
            None,
        );
        let b = DirSlot::new(
            b"b".to_vec().into(),
            Some(Arc::downgrade(&root)),
            1,
            0,
            0,
            None,
        );
        a.inner.lock().unwrap().entries.push(Entry {
            name: b"f".to_vec().into(),
            data: EntryData::Link {
                blocks: 8,
                size: 100,
                ino: 77,
                nlink: 2,
            },
            ext: None,
        });
        b.inner.lock().unwrap().entries.push(Entry {
            name: b"g".to_vec().into(),
            data: EntryData::Link {
                blocks: 8,
                size: 100,
                ino: 77,
                nlink: 2,
            },
            ext: None,
        });
        {
            let mut r = root.inner.lock().unwrap();
            r.entries.push(Entry {
                name: b"a".to_vec().into(),
                data: EntryData::Dir(a.clone()),
                ext: None,
            });
            r.entries.push(Entry {
                name: b"b".to_vec().into(),
                data: EntryData::Dir(b.clone()),
                ext: None,
            });
        }
        recalculate_stats(&root);
        let rs = root.snapshot();
        let as_ = a.snapshot();
        let bs = b.snapshot();
        assert_eq!(rs.blocks, 8);
        assert_eq!(as_.blocks, 8);
        assert_eq!(bs.blocks, 8);
        assert_eq!(rs.shared_blocks, 0);
        assert_eq!(as_.shared_blocks, 8);
        assert_eq!(bs.shared_blocks, 8);
        assert_eq!(rs.items, 4); // a, b, f, g
        assert_eq!(as_.items, 1);
    }
}
