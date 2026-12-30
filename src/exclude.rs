// SPDX-License-Identifier: MIT
// Exclude patterns, mostly a port of exclude.zig.

use rustc_hash::FxHasher;
use std::collections::HashMap;
use std::hash::Hasher;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = FxHasher::default();
    h.write(b);
    h.finish()
}

#[derive(Clone, Debug)]
struct Pattern {
    // NUL-terminated bytes for fnmatch.
    pat: Box<[u8]>,
    isdir: bool,
    isliteral: bool,
    sub: Option<usize>,
}

impl Pattern {
    fn bytes(&self) -> &[u8] {
        &self.pat[..self.pat.len() - 1]
    }
    fn is_literal(s: &[u8]) -> bool {
        !s.iter()
            .any(|&c| c == b'[' || c == b'*' || c == b'?' || c == b'\\')
    }
}

struct Arena {
    patterns: Vec<Pattern>,
    root: Patterns,
    root_unanchored: Patterns,
}

#[derive(Clone, Default, Debug)]
struct LevelNoSub {
    literals: HashMap<u64, Vec<(usize, bool)>>,
    wild: Vec<usize>,
}

#[derive(Clone, Default, Debug)]
struct LevelSub {
    literals: HashMap<u64, Vec<(usize, Vec<usize>)>>,
    wild: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct Patterns {
    nonsub: LevelNoSub,
    sub: LevelSub,
    isroot: bool,
}

static RAW: LazyLock<Mutex<Vec<Vec<u8>>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static ARENA: OnceLock<Arena> = OnceLock::new();
static HAS_PATTERNS: AtomicBool = AtomicBool::new(false);

pub fn add_pattern(pattern: &[u8]) {
    if pattern.is_empty() {
        return;
    }
    RAW.lock().unwrap().push(pattern.to_vec());
}

pub fn read_exclude_file(path: &[u8]) -> io::Result<()> {
    use std::io::BufRead;
    let p = {
        use std::os::unix::ffi::OsStringExt;
        std::path::PathBuf::from(std::ffi::OsString::from_vec(path.to_vec()))
    };
    let f = std::fs::File::open(p)?;
    let reader = std::io::BufReader::new(f);
    for line in reader.split(b'\n') {
        let line = line?;
        if !line.is_empty() {
            add_pattern(&line);
        }
    }
    Ok(())
}

fn parse_pattern(patterns: &mut Vec<Pattern>, pat_in: &[u8]) -> usize {
    let mut pat = pat_in;
    while pat.first() == Some(&b'/') {
        pat = &pat[1..];
    }
    let top = patterns.len();
    patterns.push(Pattern {
        pat: Box::from(&[][..]),
        isdir: false,
        isliteral: true,
        sub: None,
    });
    let mut tail = top;
    while let Some(idx) = pat.iter().position(|&c| c == b'/') {
        let seg = &pat[..idx];
        let mut cstr = Vec::with_capacity(seg.len() + 1);
        cstr.extend_from_slice(seg);
        cstr.push(0);
        let isdir = true;
        let isliteral = Pattern::is_literal(seg);
        patterns[tail].pat = cstr.into_boxed_slice();
        patterns[tail].isdir = isdir;
        patterns[tail].isliteral = isliteral;
        pat = &pat[idx + 1..];
        if pat.iter().all(|&c| c == b'/') {
            return top;
        }
        let next = patterns.len();
        patterns.push(Pattern {
            pat: Box::from(&[][..]),
            isdir: false,
            isliteral: true,
            sub: None,
        });
        patterns[tail].sub = Some(next);
        tail = next;
    }
    let mut cstr = Vec::with_capacity(pat.len() + 1);
    cstr.extend_from_slice(pat);
    cstr.push(0);
    patterns[tail].pat = cstr.into_boxed_slice();
    patterns[tail].isdir = false;
    patterns[tail].isliteral = Pattern::is_literal(pat);
    top
}

impl LevelNoSub {
    fn append(&mut self, patterns: &[Pattern], pid: usize) {
        let p = &patterns[pid];
        if p.isliteral {
            let h = hash_bytes(p.bytes());
            let entry = self.literals.entry(h).or_default();
            if let Some(e) = entry
                .iter_mut()
                .find(|(id, _)| patterns[*id].bytes() == p.bytes())
            {
                e.1 = e.1 && p.isdir;
            } else {
                entry.push((pid, p.isdir));
            }
        } else {
            self.wild.push(pid);
        }
    }

    fn match_name(
        &self,
        patterns: &[Pattern],
        name: &[u8],
        _name_c: Option<*const libc::c_char>,
    ) -> Option<bool> {
        let mut ret: Option<bool> = None;
        let h = hash_bytes(name);
        if let Some(list) = self.literals.get(&h) {
            for (pid, isdir) in list {
                if patterns[*pid].bytes() == name {
                    ret = Some(*isdir);
                    break;
                }
            }
        }
        if self.wild.is_empty() {
            return ret;
        }
        let mut nc = Vec::with_capacity(name.len() + 1);
        nc.extend_from_slice(name);
        nc.push(0);
        let name_c = nc.as_ptr() as *const libc::c_char;
        for &pid in &self.wild {
            if ret == Some(false) {
                return ret;
            }
            let p = &patterns[pid];
            let r = unsafe { libc::fnmatch(p.pat.as_ptr() as *const libc::c_char, name_c, 0) };
            if r == 0 {
                ret = Some(p.isdir);
            }
        }
        ret
    }
}

impl LevelSub {
    fn append(&mut self, patterns: &[Pattern], pid: usize) {
        let p = &patterns[pid];
        if p.isliteral {
            let h = hash_bytes(p.bytes());
            let entry = self.literals.entry(h).or_default();
            if let Some(e) = entry
                .iter_mut()
                .find(|(id, _)| patterns[*id].bytes() == p.bytes())
            {
                if let Some(sub) = p.sub {
                    e.1.push(sub);
                }
            } else {
                let mut subs = Vec::new();
                if let Some(sub) = p.sub {
                    subs.push(sub);
                }
                entry.push((pid, subs));
            }
        } else {
            self.wild.push(pid);
        }
    }

    fn is_empty(&self) -> bool {
        self.literals.is_empty() && self.wild.is_empty()
    }

    fn enter(&self, patterns: &[Pattern], out: &mut Patterns, name: &[u8]) {
        let h = hash_bytes(name);
        if let Some(list) = self.literals.get(&h) {
            for (pid, subs) in list {
                if patterns[*pid].bytes() == name {
                    for &sid in subs {
                        out.append(patterns, sid);
                    }
                }
            }
        }
        if self.wild.is_empty() {
            return;
        }
        let mut nc = Vec::with_capacity(name.len() + 1);
        nc.extend_from_slice(name);
        nc.push(0);
        let name_c = nc.as_ptr() as *const libc::c_char;
        for &pid in &self.wild {
            let p = &patterns[pid];
            let r = unsafe { libc::fnmatch(p.pat.as_ptr() as *const libc::c_char, name_c, 0) };
            if r == 0 {
                if let Some(sub) = p.sub {
                    out.append(patterns, sub);
                }
            }
        }
    }
}

impl Patterns {
    fn empty() -> Self {
        Patterns {
            nonsub: LevelNoSub::default(),
            sub: LevelSub::default(),
            isroot: false,
        }
    }

    fn append(&mut self, patterns: &[Pattern], pid: usize) {
        if patterns[pid].sub.is_some() {
            self.sub.append(patterns, pid);
        } else {
            self.nonsub.append(patterns, pid);
        }
    }

    /// Returns None if nothing matched, otherwise Some(true) if only directories
    /// should be excluded, Some(false) if anything matching should be excluded.
    pub fn match_name(&self, name: &[u8]) -> Option<bool> {
        if !HAS_PATTERNS.load(Ordering::Relaxed) {
            return None;
        }
        let arena = ARENA.get()?;
        let a = self.nonsub.match_name(&arena.patterns, name, None);
        if a == Some(false) {
            return Some(false);
        }
        let b = arena
            .root_unanchored
            .nonsub
            .match_name(&arena.patterns, name, None);
        if b == Some(false) {
            return Some(false);
        }
        a.or(b)
    }

    pub fn enter(&self, name: &[u8]) -> Patterns {
        if !HAS_PATTERNS.load(Ordering::Relaxed) {
            return Patterns::empty();
        }
        let Some(arena) = ARENA.get() else {
            return Patterns::empty();
        };
        if self.sub.is_empty() && arena.root_unanchored.sub.is_empty() {
            return Patterns::empty();
        }
        let mut ret = Patterns::empty();
        self.sub.enter(&arena.patterns, &mut ret, name);
        arena
            .root_unanchored
            .sub
            .enter(&arena.patterns, &mut ret, name);
        ret
    }
}

/// Build the global pattern arena from all patterns added so far.
pub fn finish_init() {
    let raw = RAW.lock().unwrap().clone();
    let mut patterns: Vec<Pattern> = Vec::new();
    let mut root = Patterns {
        nonsub: LevelNoSub::default(),
        sub: LevelSub::default(),
        isroot: true,
    };
    let mut root_unanchored = Patterns::empty();
    for pat in raw {
        let anchored = pat.first() == Some(&b'/');
        let pid = parse_pattern(&mut patterns, &pat);
        if anchored {
            root.append(&patterns, pid);
        } else {
            root_unanchored.append(&patterns, pid);
        }
    }
    let has = !patterns.is_empty();
    let _ = ARENA.set(Arena {
        patterns,
        root,
        root_unanchored,
    });
    HAS_PATTERNS.store(has, Ordering::Relaxed);
}

pub fn get_patterns(path: &[u8]) -> Patterns {
    let Some(arena) = ARENA.get() else {
        return Patterns::empty();
    };
    let mut path = path;
    while path.first() == Some(&b'/') {
        path = &path[1..];
    }
    while path.last() == Some(&b'/') {
        path = &path[..path.len() - 1];
    }
    if path.is_empty() {
        return arena.root.clone();
    }
    let mut pat = arena.root.clone();
    for comp in path.split(|&c| c == b'/') {
        if pat.isroot {
            pat.isroot = false;
        }
        let nxt = pat.enter(comp);
        pat.deinit_noop();
        pat = nxt;
    }
    pat
}

impl Patterns {
    fn deinit_noop(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addp(p: &[u8]) {
        add_pattern(p);
    }

    #[test]
    fn matching_test() {
        // Use a fresh copy of the Zig test patterns; because the arena is global
        // in production, this test only runs once in its own process section.
        addp(b"/foo/bar");
        addp(b"/foo/qoo/");
        addp(b"/foo/qoo");
        addp(b"/foo/qoo/");
        addp(b"/f??/xyz");
        addp(b"/f??/xyz/");
        addp(b"/*o/somefile");
        addp(b"/a??/okay");
        addp(b"/roo?");
        addp(b"/root/");
        addp(b"excluded");
        addp(b"somefile/");
        addp(b"o*y/not[o]kay");
        finish_init();
        let a0 = get_patterns(b"/");
        assert_eq!(a0.match_name(b"a"), None);
        assert_eq!(a0.match_name(b"excluded"), Some(false));
        assert_eq!(a0.match_name(b"somefile"), Some(true));
        assert_eq!(a0.match_name(b"root"), Some(false));
        let a1 = a0.enter(b"foo");
        assert_eq!(a1.match_name(b"root"), None);
        assert_eq!(a1.match_name(b"bar"), Some(false));
        assert_eq!(a1.match_name(b"qoo"), Some(false));
        assert_eq!(a1.match_name(b"xyz"), Some(false));
        assert_eq!(a1.match_name(b"okay"), None);
        assert_eq!(a1.match_name(b"somefile"), Some(false));
        let a2 = a1.enter(b"okay");
        assert_eq!(a2.match_name(b"bar"), None);
        assert_eq!(a2.match_name(b"xyz"), None);
        assert_eq!(a2.match_name(b"notokay"), Some(false));
        let b0 = get_patterns(b"/somedir/somewhere");
        assert_eq!(b0.match_name(b"a"), None);
        assert_eq!(b0.match_name(b"excluded"), Some(false));
        assert_eq!(b0.match_name(b"root"), None);
        assert_eq!(b0.match_name(b"okay"), None);
        let b1 = b0.enter(b"okay");
        assert_eq!(b1.match_name(b"excluded"), Some(false));
        assert_eq!(b1.match_name(b"okay"), None);
        assert_eq!(b1.match_name(b"notokay"), Some(false));
    }
}
