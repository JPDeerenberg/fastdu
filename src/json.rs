// SPDX-License-Identifier: MIT
// JSON import/export (ncdu JSON v1 format).

use std::io::{self, Read, Write};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::PROGRAM_VERSION;
use crate::model::{DirSlot, EType, Entry, EntryData, Ext, Name};
use crate::util;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const MAX_NAME_LEN: usize = 32763;
const PARSE_BUF_SIZE: usize = 129 * 1024;
const WRITE_BUF_SIZE: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Byte-oriented JSON parser (does not validate UTF-8; ncdu dumps may contain
// raw non-UTF-8 filename bytes).
// ---------------------------------------------------------------------------

struct Parser {
    rd: Box<dyn Read>,
    buf: Box<[u8]>,
    rdoff: usize,
    rdsize: usize,
    byte: u64,
    line: u64,
    zstd: bool,
}

impl Parser {
    fn new(rd: Box<dyn Read>, zstd: bool) -> Parser {
        Parser {
            rd,
            buf: vec![0u8; PARSE_BUF_SIZE].into_boxed_slice(),
            rdoff: 0,
            rdsize: 0,
            byte: 1,
            line: 1,
            zstd,
        }
    }

    fn die(&self, msg: &str) -> String {
        format!(
            "Error importing file on line {}:{}: {}.",
            self.line, self.byte, msg
        )
    }

    fn fill(&mut self) -> Result<(), String> {
        self.rdoff = 0;
        loop {
            match self.rd.read(&mut self.buf[..]) {
                Ok(n) => {
                    self.rdsize = n;
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    let msg = if self.zstd {
                        "decompression error"
                    } else {
                        "I/O error"
                    };
                    return Err(self.die(msg));
                }
            }
        }
    }

    // Returns 0 on EOF (NUL is invalid JSON anyway).
    fn next_byte(&mut self) -> Result<u8, String> {
        if self.rdoff == self.rdsize {
            self.fill()?;
            if self.rdsize == 0 {
                return Ok(0);
            }
        }
        let b = self.buf[self.rdoff];
        self.rdoff += 1;
        self.byte += 1;
        Ok(b)
    }

    fn undo_next_byte(&mut self, b: u8) {
        self.byte = self.byte.saturating_sub(1);
        if self.rdoff > 0 && self.rdoff <= self.buf.len() {
            self.rdoff -= 1;
            self.buf[self.rdoff] = b;
        }
    }

    fn next_chr(&mut self) -> Result<u8, String> {
        loop {
            match self.next_byte()? {
                b'\n' => {
                    self.line += 1;
                    self.byte = 1;
                }
                b' ' | b'\t' | b'\r' => {}
                b => return Ok(b),
            }
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), String> {
        for &b in lit {
            if self.next_byte()? != b {
                return Err(self.die("invalid JSON"));
            }
        }
        Ok(())
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let b = self.next_byte()?;
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(self.die("invalid hex digit")),
            };
            v = (v << 4) | d as u16;
        }
        Ok(v)
    }

    // Reads string contents (after the opening quote). Stores at most max_store
    // bytes in out; returns true if the decoded value exceeded max_store.
    fn string_content(&mut self, out: &mut Vec<u8>, max_store: usize) -> Result<bool, String> {
        let mut truncated = false;
        loop {
            if self.rdoff >= self.rdsize {
                self.fill()?;
                if self.rdsize == 0 {
                    return Err(self.die("invalid character in string"));
                }
            }
            // Fast path: copy a run of raw printable bytes directly.
            let start = self.rdoff;
            let end = self.rdsize;
            let mut i = start;
            while i < end {
                let b = self.buf[i];
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                i += 1;
            }
            if i > start {
                let n = i - start;
                let room = max_store.saturating_sub(out.len());
                let take = n.min(room);
                if take > 0 {
                    out.extend_from_slice(&self.buf[start..start + take]);
                }
                if take < n {
                    truncated = true;
                }
                self.rdoff = i;
                self.byte += n as u64;
                continue;
            }
            let b = self.buf[start];
            self.byte += 1;
            self.rdoff += 1;
            match b {
                b'"' => return Ok(truncated),
                b'\\' => self.string_escape(out, max_store, &mut truncated)?,
                _ => return Err(self.die("invalid character in string")),
            }
        }
    }

    fn string_escape(
        &mut self,
        out: &mut Vec<u8>,
        max_store: usize,
        truncated: &mut bool,
    ) -> Result<(), String> {
        let esc = self.next_byte()?;
        let simple: u8 = match esc {
            b'"' => b'"',
            b'\\' => b'\\',
            b'/' => b'/',
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => 0x0a,
            b'r' => 0x0d,
            b't' => 0x09,
            b'u' => {
                let first = self.hex4()?;
                let unit: u32;
                if (0xdc00..=0xdfff).contains(&first) {
                    return Err(self.die("Unexpected low surrogate"));
                }
                if (0xd800..=0xdbff).contains(&first) {
                    self.expect_lit(b"\\u")?;
                    let second = self.hex4()?;
                    if !(0xdc00..=0xdfff).contains(&second) {
                        return Err(self.die("Invalid low surrogate"));
                    }
                    unit = 0x10000 + (((first as u32 - 0xd800) << 10) | (second as u32 - 0xdc00));
                } else {
                    unit = first as u32;
                }
                let mut utf8 = [0u8; 4];
                let len = encode_utf8(unit, &mut utf8);
                for &b in &utf8[..len] {
                    if out.len() < max_store {
                        out.push(b);
                    } else {
                        *truncated = true;
                    }
                }
                return Ok(());
            }
            _ => return Err(self.die("invalid escape sequence")),
        };
        if out.len() < max_store {
            out.push(simple);
        } else {
            *truncated = true;
        }
        Ok(())
    }

    fn string(&mut self, out: &mut Vec<u8>, max_store: usize) -> Result<bool, String> {
        if self.next_chr()? != b'"' {
            return Err(self.die("expected string"));
        }
        self.string_content(out, max_store)
    }

    fn uint_u64(&mut self) -> Result<u64, String> {
        let head = self.next_chr()?;
        if !head.is_ascii_digit() {
            return Err(self.die("expected number"));
        }
        if head == b'0' {
            return Ok(0);
        }
        let mut v: u64 = (head - b'0') as u64;
        loop {
            let b = self.next_byte()?;
            if b.is_ascii_digit() {
                let digit = (b - b'0') as u64;
                v = match v.checked_mul(10).and_then(|x| x.checked_add(digit)) {
                    Some(x) => x,
                    None => return Err(self.die("integer out of range")),
                };
            } else {
                self.undo_next_byte(b);
                break;
            }
        }
        if v == 0 {
            return Err(self.die("expected number"));
        }
        Ok(v)
    }

    fn uint_u16(&mut self) -> Result<u16, String> {
        let v = self.uint_u64()?;
        u16::try_from(v).map_err(|_| self.die("integer out of range"))
    }

    fn uint_u32(&mut self) -> Result<u32, String> {
        let v = self.uint_u64()?;
        u32::try_from(v).map_err(|_| self.die("integer out of range"))
    }

    fn uint_u31(&mut self) -> Result<u32, String> {
        let v = self.uint_u64()?;
        if v > 0x7fff_ffff {
            return Err(self.die("integer out of range"));
        }
        Ok(v as u32)
    }

    fn boolean(&mut self) -> Result<bool, String> {
        match self.next_chr()? {
            b't' => {
                self.expect_lit(b"rue")?;
                Ok(true)
            }
            b'f' => {
                self.expect_lit(b"alse")?;
                Ok(false)
            }
            _ => Err(self.die("expected boolean")),
        }
    }

    fn obj(&mut self) -> Result<(), String> {
        if self.next_chr()? != b'{' {
            return Err(self.die("expected object"));
        }
        Ok(())
    }

    fn array(&mut self) -> Result<(), String> {
        if self.next_chr()? != b'[' {
            return Err(self.die("expected array"));
        }
        Ok(())
    }

    // Reads the next key of an object. Returns false when the closing '}' is reached.
    fn key(&mut self, first: bool, buf: &mut Vec<u8>) -> Result<bool, String> {
        buf.clear();
        match self.next_chr()? {
            b',' => {
                if first {
                    return Err(self.die("invalid JSON"));
                }
                self.string(buf, 32)?;
            }
            b'"' => {
                if !first {
                    return Err(self.die("invalid JSON"));
                }
                self.string_content(buf, 32)?;
            }
            b'}' => return Ok(false),
            _ => return Err(self.die("invalid JSON")),
        }
        if self.next_chr()? != b':' {
            return Err(self.die("invalid JSON"));
        }
        Ok(true)
    }

    // Returns false when the closing ']' is reached.
    fn elem(&mut self, first: bool) -> Result<bool, String> {
        match self.next_chr()? {
            b',' => {
                if first {
                    return Err(self.die("invalid JSON"));
                }
                Ok(true)
            }
            b']' => Ok(false),
            b => {
                if !first {
                    return Err(self.die("invalid JSON"));
                }
                self.undo_next_byte(b);
                Ok(true)
            }
        }
    }

    fn skip_content(&mut self, head: u8) -> Result<(), String> {
        match head {
            b't' => self.expect_lit(b"rue"),
            b'f' => self.expect_lit(b"alse"),
            b'n' => self.expect_lit(b"ull"),
            b'-' | b'0'..=b'9' => loop {
                let b = self.next_byte()?;
                if !matches!(b, b'-' | b'+' | b'e' | b'E' | b'.' | b'0'..=b'9') {
                    self.undo_next_byte(b);
                    return Ok(());
                }
            },
            b'"' => {
                let mut dummy = Vec::new();
                self.string_content(&mut dummy, 0)?;
                Ok(())
            }
            b'[' => {
                let mut first = true;
                while self.elem(first)? {
                    first = false;
                    self.skip()?;
                }
                Ok(())
            }
            b'{' => {
                let mut first = true;
                let mut dummy = Vec::new();
                while self.key(first, &mut dummy)? {
                    first = false;
                    self.skip()?;
                }
                Ok(())
            }
            _ => Err(self.die("invalid JSON")),
        }
    }

    fn skip(&mut self) -> Result<(), String> {
        let b = self.next_chr()?;
        self.skip_content(b)
    }

    fn eof(&mut self) -> Result<(), String> {
        if self.next_chr()? != 0 {
            return Err(self.die("trailing garbage"));
        }
        Ok(())
    }
}

fn encode_utf8(unit: u32, out: &mut [u8; 4]) -> usize {
    if unit < 0x80 {
        out[0] = unit as u8;
        1
    } else if unit < 0x800 {
        out[0] = 0xc0 | (unit >> 6) as u8;
        out[1] = 0x80 | (unit & 0x3f) as u8;
        2
    } else if unit < 0x10000 {
        out[0] = 0xe0 | (unit >> 12) as u8;
        out[1] = 0x80 | ((unit >> 6) & 0x3f) as u8;
        out[2] = 0x80 | (unit & 0x3f) as u8;
        3
    } else {
        out[0] = 0xf0 | (unit >> 18) as u8;
        out[1] = 0x80 | ((unit >> 12) & 0x3f) as u8;
        out[2] = 0x80 | ((unit >> 6) & 0x3f) as u8;
        out[3] = 0x80 | (unit & 0x3f) as u8;
        4
    }
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

struct StatCtx {
    etype: EType,
    rderr: bool,
    blocks: u64,
    size: u64,
    dev: u64,
    ino: u64,
    nlink: u32,
    ext: Ext,
}

struct Built {
    name: Name,
    data: EntryData,
    ext: Option<Box<Ext>>,
}

impl Built {
    fn into_entry(self) -> Entry {
        Entry {
            name: self.name,
            data: self.data,
            ext: self.ext,
        }
    }
}

fn parse_mtime(p: &mut Parser) -> Result<u64, String> {
    let v = p.uint_u64()?;
    let b = p.next_byte()?;
    if b == b'.' {
        loop {
            let c = p.next_byte()?;
            if c.is_ascii_digit() {
                continue;
            }
            p.undo_next_byte(c);
            break;
        }
    } else {
        p.undo_next_byte(b);
    }
    Ok(v)
}

fn parse_item(
    p: &mut Parser,
    parent: Option<&Arc<DirSlot>>,
    inherited_dev: u64,
    extended: bool,
) -> Result<Built, String> {
    let mut st = StatCtx {
        etype: EType::Reg,
        rderr: false,
        blocks: 0,
        size: 0,
        dev: inherited_dev,
        ino: 0,
        nlink: 0,
        ext: Ext::default(),
    };
    let isdir = match p.next_chr()? {
        b'[' => {
            p.obj()?;
            st.etype = EType::Dir;
            true
        }
        b'{' => false,
        _ => return Err(p.die("expected object or array")),
    };
    if parent.is_none() && !isdir {
        return Err(p.die("parent item must be a directory"));
    }

    let mut keybuf: Vec<u8> = Vec::new();
    let mut valbuf: Vec<u8> = Vec::new();
    let mut name_vec: Option<Vec<u8>> = None;
    let mut first = true;
    while p.key(first, &mut keybuf)? {
        first = false;
        match keybuf.as_slice() {
            b"asize" => st.size = p.uint_u64()?,
            b"dsize" => st.blocks = p.uint_u64()? >> 9,
            b"dev" => st.dev = p.uint_u64()?,
            b"excluded" => {
                valbuf.clear();
                p.string(&mut valbuf, 32)?;
                st.etype = if valbuf == b"otherfs" || valbuf == b"othfs" {
                    EType::OtherFs
                } else if valbuf == b"kernfs" {
                    EType::Kernfs
                } else {
                    EType::Pattern
                };
            }
            b"gid" => {
                st.ext.gid = p.uint_u32()?;
                st.ext.hasgid = true;
            }
            b"hlnkc" => {
                if p.boolean()? {
                    st.etype = EType::Link;
                }
            }
            b"ino" => st.ino = p.uint_u64()?,
            b"mode" => {
                st.ext.mode = p.uint_u16()?;
                st.ext.hasmode = true;
            }
            b"mtime" => {
                st.ext.mtime = parse_mtime(p)?;
                st.ext.hasmtime = true;
            }
            b"name" => {
                if name_vec.is_some() {
                    return Err(p.die("duplicate key"));
                }
                let mut v = Vec::new();
                let trunc = p.string(&mut v, MAX_NAME_LEN + 1)?;
                if trunc || v.len() > MAX_NAME_LEN {
                    return Err(p.die("too long file name"));
                }
                name_vec = Some(v);
            }
            b"nlink" => {
                st.nlink = p.uint_u31()?;
                if st.etype != EType::Dir && st.nlink > 1 {
                    st.etype = EType::Link;
                }
            }
            b"notreg" => {
                if p.boolean()? {
                    st.etype = EType::NonReg;
                }
            }
            b"read_error" => {
                if p.boolean()? {
                    if st.etype == EType::Dir {
                        st.rderr = true;
                    } else {
                        st.etype = EType::Err;
                    }
                }
            }
            b"uid" => {
                st.ext.uid = p.uint_u32()?;
                st.ext.hasuid = true;
            }
            _ => p.skip()?,
        }
    }

    let name_vec = match name_vec {
        Some(n) => n,
        None => return Err(p.die("missing \"name\" field")),
    };
    let name: Name = Arc::from(name_vec.into_boxed_slice());

    if st.etype == EType::Dir {
        let st_dev = st.dev;
        let st_blocks = st.blocks;
        let st_size = st.size;
        let st_rderr = st.rderr;
        let own_ext = if extended && !st.ext.is_empty() {
            Some(st.ext)
        } else {
            None
        };
        let parent_weak: Option<Weak<DirSlot>> = parent.map(|p| Arc::downgrade(p));
        let dir = DirSlot::new(
            name.clone(),
            parent_weak,
            st_dev,
            st_blocks,
            st_size,
            own_ext,
        );
        if st_rderr {
            dir.set_read_error();
        }
        let mut children: Vec<Entry> = Vec::new();
        while p.elem(false)? {
            let child = parse_item(p, Some(&dir), st_dev, extended)?;
            children.push(child.into_entry());
        }
        dir.set_entries(children);
        return Ok(Built {
            name,
            data: EntryData::Dir(dir),
            ext: None,
        });
    }

    if parent.is_none() {
        return Err(p.die("parent item must be a directory"));
    }
    if isdir && p.elem(false)? {
        return Err(p.die("unexpected contents in an excluded directory"));
    }

    let is_special = st.etype.to_i32() < 0;
    let ext = if !is_special && extended && !st.ext.is_empty() {
        Some(Box::new(st.ext.clone()))
    } else {
        None
    };
    let data = match st.etype {
        EType::Link => EntryData::Link {
            blocks: st.blocks,
            size: st.size,
            ino: st.ino,
            nlink: st.nlink,
        },
        EType::NonReg => EntryData::NonReg {
            blocks: st.blocks,
            size: st.size,
        },
        EType::Reg => EntryData::Reg {
            blocks: st.blocks,
            size: st.size,
        },
        t if is_special => EntryData::Special(t),
        _ => return Err(p.die("invalid entry type")),
    };
    Ok(Built { name, data, ext })
}

pub fn import(head: &[u8], rest: Box<dyn Read>, extended: bool) -> Result<Arc<DirSlot>, String> {
    let is_zstd = head.len() >= 4 && head[..4] == ZSTD_MAGIC;
    let chain = io::Cursor::new(head.to_vec()).chain(rest);
    let rd: Box<dyn Read> = if is_zstd {
        let dec = zstd::stream::read::Decoder::new(chain)
            .map_err(|_| "Error importing file on line 1:1: decompression error.".to_string())?;
        Box::new(dec)
    } else {
        Box::new(chain)
    };
    let mut p = Parser::new(rd, is_zstd);

    p.array()?;
    if p.uint_u16()? != 1 {
        return Err(p.die("incompatible major format version"));
    }
    if !p.elem(false)? {
        return Err(p.die("expected array element"));
    }
    let _minor = p.uint_u16()?;
    if !p.elem(false)? {
        return Err(p.die("expected array element"));
    }
    p.obj()?;
    p.skip_content(b'{')?;

    if !p.elem(false)? {
        return Err(p.die("expected array element"));
    }
    let root = parse_item(&mut p, None, 0, extended)?;
    let root_dir = match root.data {
        EntryData::Dir(d) => d,
        _ => return Err(p.die("parent item must be a directory")),
    };

    while p.elem(false)? {
        p.skip()?;
    }
    p.eof()?;
    Ok(root_dir)
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

struct Jw<W: Write> {
    w: W,
    buf: Vec<u8>,
}

impl<W: Write> Jw<W> {
    fn new(w: W) -> Jw<W> {
        Jw {
            w,
            buf: Vec::with_capacity(WRITE_BUF_SIZE),
        }
    }

    fn flush_buf(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            self.w.write_all(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }

    fn put(&mut self, s: &[u8]) -> io::Result<()> {
        if s.len() >= WRITE_BUF_SIZE {
            self.flush_buf()?;
            return self.w.write_all(s);
        }
        if self.buf.len() + s.len() > WRITE_BUF_SIZE {
            self.flush_buf()?;
        }
        self.buf.extend_from_slice(s);
        Ok(())
    }

    fn put_byte(&mut self, b: u8) -> io::Result<()> {
        if self.buf.len() == WRITE_BUF_SIZE {
            self.flush_buf()?;
        }
        self.buf.push(b);
        Ok(())
    }

    fn write_str(&mut self, s: &[u8]) -> io::Result<()> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut start = 0;
        for (i, &b) in s.iter().enumerate() {
            if b >= 0x20 && b != b'"' && b != b'\\' && b != 0x7f {
                continue;
            }
            if i > start {
                self.put(&s[start..i])?;
            }
            match b {
                b'\n' => self.put(b"\\n")?,
                b'\r' => self.put(b"\\r")?,
                0x08 => self.put(b"\\b")?,
                b'\t' => self.put(b"\\t")?,
                0x0c => self.put(b"\\f")?,
                b'\\' => self.put(b"\\\\")?,
                b'"' => self.put(b"\\\"")?,
                _ => {
                    let esc = [
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        HEX[(b >> 4) as usize],
                        HEX[(b & 0x0f) as usize],
                    ];
                    self.put(&esc)?;
                }
            }
            start = i + 1;
        }
        if start < s.len() {
            self.put(&s[start..])?;
        }
        Ok(())
    }

    fn write_uint(&mut self, mut n: u64) -> io::Result<()> {
        let mut buf = [0u8; 20];
        let mut i = buf.len();
        loop {
            i -= 1;
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.put(&buf[i..])
    }

    fn finish(mut self) -> io::Result<W> {
        self.flush_buf()?;
        Ok(self.w)
    }
}

fn write_ext<W: Write>(jw: &mut Jw<W>, ext: &Ext) -> io::Result<()> {
    if ext.hasuid {
        jw.put(b",\"uid\":")?;
        jw.write_uint(ext.uid as u64)?;
    }
    if ext.hasgid {
        jw.put(b",\"gid\":")?;
        jw.write_uint(ext.gid as u64)?;
    }
    if ext.hasmode {
        jw.put(b",\"mode\":")?;
        jw.write_uint(ext.mode as u64)?;
    }
    if ext.hasmtime {
        jw.put(b",\"mtime\":")?;
        jw.write_uint(ext.mtime)?;
    }
    Ok(())
}

fn write_size_blocks<W: Write>(jw: &mut Jw<W>, blocks: u64, size: u64) -> io::Result<()> {
    if size > 0 {
        jw.put(b",\"asize\":")?;
        jw.write_uint(size)?;
    }
    if blocks > 0 {
        jw.put(b",\"dsize\":")?;
        jw.write_uint(util::blocks_to_size(blocks))?;
    }
    Ok(())
}

fn write_special<W: Write>(jw: &mut Jw<W>, name: &[u8], t: EType) -> io::Result<()> {
    let (open, close): (&[u8], &[u8]) = match t {
        EType::Err => (b"{\"name\":\"", b"\",\"read_error\":true}"),
        EType::Pattern => (b"{\"name\":\"", b"\",\"excluded\":\"pattern\"}"),
        EType::OtherFs => (b"[{\"name\":\"", b"\",\"excluded\":\"otherfs\"}]"),
        EType::Kernfs => (b"[{\"name\":\"", b"\",\"excluded\":\"kernfs\"}]"),
        _ => (b"{\"name\":\"", b"\"}"),
    };
    jw.put(open)?;
    jw.write_str(name)?;
    jw.put(close)
}

fn write_entry_body<W: Write>(jw: &mut Jw<W>, e: &Entry, extended: bool) -> io::Result<()> {
    jw.put(b"{\"name\":\"")?;
    jw.write_str(&e.name)?;
    jw.put_byte(b'"')?;

    let write_ext_part = |jw: &mut Jw<W>| -> io::Result<()> {
        if extended {
            if let Some(ext) = e.ext.as_deref() {
                write_ext(jw, ext)?;
            }
        }
        jw.put_byte(b'}')
    };

    match &e.data {
        EntryData::Reg { blocks, size } => {
            write_size_blocks(jw, *blocks, *size)?;
            write_ext_part(jw)
        }
        EntryData::NonReg { blocks, size } => {
            write_size_blocks(jw, *blocks, *size)?;
            jw.put(b",\"notreg\":true")?;
            write_ext_part(jw)
        }
        EntryData::Link {
            blocks,
            size,
            ino,
            nlink,
        } => {
            write_size_blocks(jw, *blocks, *size)?;
            jw.put(b",\"ino\":")?;
            jw.write_uint(*ino)?;
            jw.put(b",\"hlnkc\":true,\"nlink\":")?;
            jw.write_uint(*nlink as u64)?;
            write_ext_part(jw)
        }
        EntryData::Dir(_) | EntryData::Special(_) => write_ext_part(jw),
    }
}

fn write_dir_body<W: Write>(
    jw: &mut Jw<W>,
    dir: &Arc<DirSlot>,
    parent_dev: u64,
    extended: bool,
) -> io::Result<()> {
    let inner = dir.inner.lock().unwrap();
    jw.put(b"[{\"name\":\"")?;
    jw.write_str(&inner.name)?;
    jw.put_byte(b'"')?;
    if inner.own_size > 0 {
        jw.put(b",\"asize\":")?;
        jw.write_uint(inner.own_size)?;
    }
    if inner.own_blocks > 0 {
        jw.put(b",\"dsize\":")?;
        jw.write_uint(util::blocks_to_size(inner.own_blocks))?;
    }
    if inner.dev != parent_dev {
        jw.put(b",\"dev\":")?;
        jw.write_uint(inner.dev)?;
    }
    if inner.read_error {
        jw.put(b",\"read_error\":true")?;
    }
    if extended {
        if let Some(ext) = inner.own_ext.as_deref() {
            write_ext(jw, ext)?;
        }
    }
    jw.put_byte(b'}')?;

    let child_parent_dev = inner.dev;
    for e in &inner.entries {
        jw.put(b",\n")?;
        match &e.data {
            EntryData::Dir(d) => write_dir_body(jw, d, child_parent_dev, extended)?,
            EntryData::Special(t) => write_special(jw, &e.name, *t)?,
            _ => write_entry_body(jw, e, extended)?,
        }
    }
    jw.put_byte(b']')
}

fn write_document<W: Write>(jw: &mut Jw<W>, root: &Arc<DirSlot>, extended: bool) -> io::Result<()> {
    jw.put(b"[1,2,{\"progname\":\"ncdu\",\"progver\":\"")?;
    jw.put(PROGRAM_VERSION.as_bytes())?;
    jw.put(b"\",\"timestamp\":")?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    jw.write_uint(ts)?;
    jw.put(b"}")?;
    jw.put(b",\n")?;
    write_dir_body(jw, root, 0, extended)?;
    jw.put(b"]\n")?;
    Ok(())
}

pub fn export(
    root: &Arc<DirSlot>,
    out: &mut dyn Write,
    compress: bool,
    level: i32,
    extended: bool,
) -> io::Result<()> {
    if compress {
        let enc = zstd::stream::write::Encoder::new(&mut *out, level)?;
        let mut jw = Jw::new(enc);
        write_document(&mut jw, root, extended)?;
        let enc = jw.finish()?;
        let w = enc.finish()?;
        w.flush()
    } else {
        let mut jw = Jw::new(&mut *out);
        write_document(&mut jw, root, extended)?;
        let w = jw.finish()?;
        w.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn import_bytes(data: &[u8], extended: bool) -> Result<Arc<DirSlot>, String> {
        let n = data.len().min(8);
        let rest = Cursor::new(data[n..].to_vec());
        import(&data[..n], Box::new(rest), extended)
    }

    fn export_bytes(root: &Arc<DirSlot>, compress: bool, extended: bool) -> Vec<u8> {
        let mut out = Vec::new();
        export(root, &mut out, compress, 3, extended).unwrap();
        out
    }

    #[test]
    fn import_escapes_and_raw_bytes() {
        let json = b"[1,2,{},\n[{\"name\":\"/root\"},\
            {\"name\":\"a\\u00e9\\ud83d\\ude00b\\n\\\"\\\\\",\"asize\":5},\
            {\"name\":\"bad-\xff\xfe\",\"dsize\":1024}]]\n";
        let root = import_bytes(json, false).unwrap();
        let snap = root.snapshot();
        assert_eq!(snap.name.as_ref(), b"/root");
        assert_eq!(snap.entry_count, 2);
        let inner = root.inner.lock().unwrap();
        assert_eq!(inner.entries[0].name.as_ref(), "aé😀b\n\"\\".as_bytes());
        assert_eq!(inner.entries[1].name.as_ref(), b"bad-\xff\xfe");
        match &inner.entries[1].data {
            EntryData::Reg { blocks, size } => {
                assert_eq!(*blocks, 2);
                assert_eq!(*size, 0);
            }
            _ => panic!("wrong entry type"),
        }
    }

    #[test]
    fn import_errors() {
        assert!(import_bytes(b"[1,2,{},\n[{\"name\":\"x\",\"name\":\"y\"}]]", false).is_err());
        let mut long = b"[1,2,{},\n[{\"name\":\"".to_vec();
        long.extend(std::iter::repeat(b'a').take(MAX_NAME_LEN + 1));
        long.extend_from_slice(b"\"}]]");
        assert!(import_bytes(&long, false).is_err());
        assert!(import_bytes(b"[1,2,{},\n{\"name\":\"x\"}]", false).is_err());
    }

    #[test]
    fn roundtrip_plain_and_zstd() {
        let json = b"[1,2,{\"progname\":\"ncdu\",\"progver\":\"2.9.2\",\"timestamp\":1},\n\
            [{\"name\":\"root\",\"asize\":40,\"dev\":7,\"uid\":1000,\"gid\":100,\"mode\":16877,\"mtime\":123.45},\
            {\"name\":\"f\\n\",\"asize\":10,\"dsize\":4096,\"ino\":9,\"hlnkc\":true,\"nlink\":2,\"uid\":1},\
            {\"name\":\"fifo\",\"notreg\":true},\
            {\"name\":\"err\",\"read_error\":true},\
            [{\"name\":\"x\",\"excluded\":\"otherfs\"}],\
            [{\"name\":\"k\",\"excluded\":\"kernfs\"}],\
            [{\"name\":\"p\",\"excluded\":\"pattern\"}],\
            [{\"name\":\"d\",\"asize\":1,\"mtime\":5}]]]";
        let root = import_bytes(json, true).unwrap();
        let out = export_bytes(&root, false, true);
        let s = String::from_utf8_lossy(&out);
        assert!(s.starts_with("[1,2,{\"progname\":\"ncdu\",\"progver\":\"2.9.2\",\"timestamp\":"));
        assert!(s.contains("[{\"name\":\"root\",\"asize\":40,\"dev\":7,\"uid\":1000,\"gid\":100,\"mode\":16877,\"mtime\":123}"));
        assert!(s.contains("{\"name\":\"f\\n\",\"asize\":10,\"dsize\":4096,\"ino\":9,\"hlnkc\":true,\"nlink\":2,\"uid\":1}"));
        assert!(s.contains("{\"name\":\"err\",\"read_error\":true}"));
        assert!(s.contains("[{\"name\":\"x\",\"excluded\":\"otherfs\"}]"));
        assert!(s.contains("[{\"name\":\"k\",\"excluded\":\"kernfs\"}]"));
        assert!(s.contains("{\"name\":\"p\",\"excluded\":\"pattern\"}"));
        assert!(s.ends_with("]]\n"));

        // Zstd export/import roundtrip.
        let z = export_bytes(&root, true, true);
        let n = z.len().min(8);
        let round = import(&z[..n], Box::new(Cursor::new(z[n..].to_vec())), true).unwrap();
        let out2 = export_bytes(&round, false, true);
        let s2 = String::from_utf8_lossy(&out2);
        assert!(s2.contains("{\"name\":\"f\\n\""));
        assert!(s2.contains("\"name\":\"root\",\"asize\":40,\"dev\":7"));
    }

    #[test]
    fn export_escaping() {
        let root = DirSlot::new(b"r\"\\\x7f".to_vec().into(), None, 0, 0, 0, None);
        root.inner.lock().unwrap().entries.push(Entry {
            name: b"a\n\t\x01\xff".to_vec().into(),
            data: EntryData::Reg { blocks: 1, size: 2 },
            ext: None,
        });
        let out = export_bytes(&root, false, false);
        let needle = b"{\"name\":\"a\\n\\t\\u0001\xff\",\"asize\":2,\"dsize\":512}";
        assert!(out.windows(needle.len()).any(|w| w == needle));
        let root_needle = b"[{\"name\":\"r\\\"\\\\\\u007f\"}";
        assert!(out.windows(root_needle.len()).any(|w| w == root_needle));
    }
}
