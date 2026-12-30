// SPDX-License-Identifier: MIT
// Binary export/import format compatible with ncdu's `-O` / `-f` format.

use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::sync::{Arc, Weak};

use crate::model::{DirSlot, EType, Entry, EntryData, Ext, Name};
use crate::util;

pub const SIGNATURE: &[u8; 8] = b"\xbfncduEX1";

const ITEM_KEY_COUNT: usize = 19;
// Matches bin_export.zig: indefinite map start/end + max-size key/value per field.
const MAX_ITEM_LEN: usize = 2 + 11 * ITEM_KEY_COUNT;
const MAX_BLOCK_OFFSET: usize = 1 << 24;

// CBOR major types.
const MAJOR_POS: u8 = 0;
const MAJOR_NEG: u8 = 1;
const MAJOR_BYTES: u8 = 2;
const MAJOR_SIMPLE: u8 = 7;

// ItemKey values.
const K_TYPE: u64 = 0;
const K_NAME: u64 = 1;
const K_PREV: u64 = 2;
const K_ASIZE: u64 = 3;
const K_DSIZE: u64 = 4;
const K_DEV: u64 = 5;
const K_RDERR: u64 = 6;
const K_CUMASIZE: u64 = 7;
const K_CUMDSIZE: u64 = 8;
const K_SHRASIZE: u64 = 9;
const K_SHRDSIZE: u64 = 10;
const K_ITEMS: u64 = 11;
const K_SUB: u64 = 12;
const K_INO: u64 = 13;
const K_NLINK: u64 = 14;
const K_UID: u64 = 15;
const K_GID: u64 = 16;
const K_MODE: u64 = 17;
const K_MTIME: u64 = 18;

fn schedule_block_size(num: u32) -> usize {
    if num < (1 << 20) {
        64 << 10
    } else if num < (2 << 20) {
        128 << 10
    } else if num < (4 << 20) {
        256 << 10
    } else if num < (8 << 20) {
        512 << 10
    } else if num < (16 << 20) {
        1024 << 10
    } else {
        2048 << 10
    }
}

struct Exporter<'a> {
    out: &'a mut dyn Write,
    level: i32,
    block_override: Option<usize>,
    buf: Vec<u8>,
    off: usize,
    block_num: u32,
    itemref: u64,
    entries: Vec<u64>,
    file_off: u64,
}

impl<'a> Exporter<'a> {
    fn new(out: &'a mut dyn Write, level: i32, block_override: Option<usize>) -> io::Result<Self> {
        if let Some(s) = block_override {
            if s == 0 || s > MAX_BLOCK_OFFSET {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid export block size",
                ));
            }
        }
        let initial = block_override.unwrap_or_else(|| schedule_block_size(0));
        Ok(Exporter {
            out,
            level,
            block_override,
            buf: vec![0u8; initial],
            off: usize::MAX / 2,
            block_num: u32::MAX,
            itemref: 0,
            entries: Vec::new(),
            file_off: 8,
        })
    }

    fn block_size(&self, num: u32) -> usize {
        self.block_override
            .unwrap_or_else(|| schedule_block_size(num))
    }

    fn create_block(&self) -> io::Result<Option<Vec<u8>>> {
        if self.block_num == u32::MAX || self.off == 0 {
            return Ok(None);
        }
        let compressed = zstd::bulk::compress(&self.buf[..self.off], self.level)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
        let total = 12usize
            .checked_add(compressed.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "block too large"))?;
        if total >= (1 << 28) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "export block too large",
            ));
        }
        let hdr = total as u32; // id 0 in top nibble
        let mut block = Vec::with_capacity(total);
        block.extend_from_slice(&hdr.to_be_bytes());
        block.extend_from_slice(&self.block_num.to_be_bytes());
        block.extend_from_slice(&compressed);
        block.extend_from_slice(&hdr.to_be_bytes());
        Ok(Some(block))
    }

    fn flush(&mut self, expected_len: usize) -> io::Result<()> {
        let block = self.create_block()?;
        if expected_len > self.buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Error writing data: path too long.",
            ));
        }
        if let Some(block) = block {
            if self.file_off >= (1u64 << 40) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Export data file has grown too large",
                ));
            }
            let packed = (self.file_off << 24) | (block.len() as u64);
            self.entries[self.block_num as usize] = packed;
            self.file_off += block.len() as u64;
            self.out.write_all(&block)?;
        }
        self.off = 0;
        self.block_num = self.entries.len() as u32;
        self.entries.push(0);
        if 4 + self.entries.len() * 8 + 12 >= (1 << 28) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Too many data blocks",
            ));
        }
        let newsize = self.block_size(self.block_num);
        if self.buf.len() != newsize {
            self.buf.resize(newsize, 0);
        }
        Ok(())
    }

    fn cbor_head(&mut self, major: u8, arg: u64) {
        let start = self.off;
        let tag = major << 5;
        if arg <= 23 {
            self.buf[start] = tag | (arg as u8);
            self.off = start + 1;
        } else if arg <= u8::MAX as u64 {
            self.buf[start] = tag | 24;
            self.buf[start + 1] = arg as u8;
            self.off = start + 2;
        } else if arg <= u16::MAX as u64 {
            self.buf[start] = tag | 25;
            self.buf[start + 1..start + 3].copy_from_slice(&(arg as u16).to_be_bytes());
            self.off = start + 3;
        } else if arg <= u32::MAX as u64 {
            self.buf[start] = tag | 26;
            self.buf[start + 1..start + 5].copy_from_slice(&(arg as u32).to_be_bytes());
            self.off = start + 5;
        } else {
            self.buf[start] = tag | 27;
            self.buf[start + 1..start + 9].copy_from_slice(&arg.to_be_bytes());
            self.off = start + 9;
        }
    }

    fn cbor_indef(&mut self, major: u8) {
        self.buf[self.off] = (major << 5) | 31;
        self.off += 1;
    }

    fn item_key(&mut self, key: u64) {
        self.cbor_head(MAJOR_POS, key);
    }

    fn item_ref(&mut self, key: u64, r: Option<u64>) {
        let Some(r) = r else { return };
        self.item_key(key);
        if (r >> 24) == self.block_num as u64 && r < self.itemref {
            self.cbor_head(MAJOR_NEG, self.itemref - r - 1);
        } else {
            self.cbor_head(MAJOR_POS, r);
        }
    }

    fn item_start(&mut self, itype: EType, prev: Option<u64>, name: &[u8]) -> io::Result<u64> {
        let min_len = name.len().saturating_add(MAX_ITEM_LEN);
        if self.off.saturating_add(min_len) > self.buf.len() {
            self.flush(min_len)?;
        }
        self.itemref = ((self.block_num as u64) << 24) | (self.off as u64);
        self.cbor_indef(5); // indefinite map
        self.item_key(K_TYPE);
        let t = itype.to_i32();
        if t >= 0 {
            self.cbor_head(MAJOR_POS, t as u64);
        } else {
            self.cbor_head(MAJOR_NEG, (-1 - t) as u64);
        }
        self.item_key(K_NAME);
        self.cbor_head(MAJOR_BYTES, name.len() as u64);
        self.buf[self.off..self.off + name.len()].copy_from_slice(name);
        self.off += name.len();
        self.item_ref(K_PREV, prev);
        Ok(self.itemref)
    }

    fn item_ext(&mut self, ext: Option<&Ext>) {
        let Some(ext) = ext else { return };
        if ext.hasuid {
            self.item_key(K_UID);
            self.cbor_head(MAJOR_POS, ext.uid as u64);
        }
        if ext.hasgid {
            self.item_key(K_GID);
            self.cbor_head(MAJOR_POS, ext.gid as u64);
        }
        if ext.hasmode {
            self.item_key(K_MODE);
            self.cbor_head(MAJOR_POS, ext.mode as u64);
        }
        if ext.hasmtime {
            self.item_key(K_MTIME);
            self.cbor_head(MAJOR_POS, ext.mtime);
        }
    }

    fn item_end(&mut self) {
        self.cbor_indef(MAJOR_SIMPLE); // break
    }

    fn write_file_item(
        &mut self,
        etype: EType,
        prev: Option<u64>,
        name: &[u8],
        blocks: u64,
        size: u64,
        link: Option<(u64, u32)>,
        ext: Option<&Ext>,
    ) -> io::Result<u64> {
        let r = self.item_start(etype, prev, name)?;
        self.item_key(K_ASIZE);
        self.cbor_head(MAJOR_POS, size);
        self.item_key(K_DSIZE);
        self.cbor_head(MAJOR_POS, util::blocks_to_size(blocks));
        if let Some((ino, nlink)) = link {
            self.item_key(K_INO);
            self.cbor_head(MAJOR_POS, ino);
            self.item_key(K_NLINK);
            self.cbor_head(MAJOR_POS, nlink as u64);
        }
        self.item_ext(ext);
        self.item_end();
        Ok(r)
    }

    fn write_special_item(
        &mut self,
        etype: EType,
        prev: Option<u64>,
        name: &[u8],
    ) -> io::Result<u64> {
        let r = self.item_start(etype, prev, name)?;
        self.item_end();
        Ok(r)
    }

    fn export_dir(
        &mut self,
        dir: &Arc<DirSlot>,
        prev: Option<u64>,
        is_root: bool,
        parent_dev: Option<u64>,
    ) -> io::Result<u64> {
        let snap = dir.snapshot();
        let entries: Vec<(Name, EntryData, Option<Box<Ext>>)> = {
            let inner = dir.inner.lock().unwrap();
            inner
                .entries
                .iter()
                .map(|e| (e.name.clone(), e.data.clone(), e.ext.clone()))
                .collect()
        };

        let mut last_sub: Option<u64> = None;
        for (name, data, ext) in entries {
            let r = match data {
                EntryData::Dir(child) => {
                    self.export_dir(&child, last_sub, false, Some(snap.dev))?
                }
                EntryData::Reg { blocks, size } => self.write_file_item(
                    EType::Reg,
                    last_sub,
                    &name,
                    blocks,
                    size,
                    None,
                    ext.as_deref(),
                )?,
                EntryData::NonReg { blocks, size } => self.write_file_item(
                    EType::NonReg,
                    last_sub,
                    &name,
                    blocks,
                    size,
                    None,
                    ext.as_deref(),
                )?,
                EntryData::Link {
                    blocks,
                    size,
                    ino,
                    nlink,
                } => self.write_file_item(
                    EType::Link,
                    last_sub,
                    &name,
                    blocks,
                    size,
                    Some((ino, nlink)),
                    ext.as_deref(),
                )?,
                EntryData::Special(etype) => self.write_special_item(etype, last_sub, &name)?,
            };
            last_sub = Some(r);
        }

        let r = self.item_start(EType::Dir, prev, &snap.name)?;
        self.item_key(K_ASIZE);
        self.cbor_head(MAJOR_POS, snap.own_size);
        self.item_key(K_DSIZE);
        self.cbor_head(MAJOR_POS, util::blocks_to_size(snap.own_blocks));
        if is_root || parent_dev != Some(snap.dev) {
            self.item_key(K_DEV);
            self.cbor_head(MAJOR_POS, snap.dev);
        }
        if snap.read_error || snap.suberr {
            self.item_key(K_RDERR);
            let val = if snap.read_error { 21u8 } else { 20u8 };
            self.buf[self.off] = (MAJOR_SIMPLE << 5) | val;
            self.off += 1;
        }
        self.item_key(K_CUMASIZE);
        self.cbor_head(MAJOR_POS, snap.size);
        self.item_key(K_CUMDSIZE);
        self.cbor_head(MAJOR_POS, util::blocks_to_size(snap.blocks));
        if snap.shared_size > 0 {
            self.item_key(K_SHRASIZE);
            self.cbor_head(MAJOR_POS, snap.shared_size);
        }
        if snap.shared_blocks > 0 {
            self.item_key(K_SHRDSIZE);
            self.cbor_head(MAJOR_POS, util::blocks_to_size(snap.shared_blocks));
        }
        self.item_key(K_ITEMS);
        self.cbor_head(MAJOR_POS, snap.items as u64);
        self.item_ref(K_SUB, last_sub);
        self.item_ext(snap.own_ext.as_ref());
        self.item_end();
        Ok(r)
    }

    fn finish(&mut self, root_ref: u64) -> io::Result<()> {
        self.flush(0)?;
        while self.entries.last() == Some(&0) {
            self.entries.pop();
        }
        let total = 16usize
            .checked_add(self.entries.len() * 8)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "index too large"))?;
        if total >= (1 << 28) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Too many data blocks",
            ));
        }
        let hdr = (1u32 << 28) | (total as u32);
        let mut index = Vec::with_capacity(total);
        index.extend_from_slice(&hdr.to_be_bytes());
        for e in &self.entries {
            index.extend_from_slice(&e.to_be_bytes());
        }
        index.extend_from_slice(&root_ref.to_be_bytes());
        index.extend_from_slice(&hdr.to_be_bytes());
        self.out.write_all(&index)?;
        Ok(())
    }
}

pub fn export(
    root: &Arc<DirSlot>,
    out: &mut dyn Write,
    level: i32,
    export_block_size: Option<usize>,
) -> io::Result<()> {
    out.write_all(SIGNATURE)?;
    let mut exp = Exporter::new(out, level, export_block_size)?;
    let root_ref = exp.export_dir(root, None, true, None)?;
    exp.finish(root_ref)
}

// ---------------------------------------------------------------------------
// Import

struct Cbor<'a> {
    buf: &'a [u8],
    pos: usize,
}

#[derive(Clone, Copy)]
struct Val {
    major: u8,
    indef: bool,
    arg: u64,
}

impl Val {
    fn is_end(&self) -> bool {
        self.major == MAJOR_SIMPLE && self.indef
    }
}

impl<'a> Cbor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Cbor { buf, pos: 0 }
    }

    fn head(&mut self) -> Result<Val, String> {
        if self.pos >= self.buf.len() {
            return Err("Unexpected end of CBOR data".into());
        }
        let b = self.buf[self.pos];
        let major = b >> 5;
        let ai = b & 0x1f;
        let arg: u64;
        match ai {
            0..=23 => {
                arg = ai as u64;
                self.pos += 1;
            }
            24 => {
                if self.pos + 2 > self.buf.len() {
                    return Err("Unexpected end of CBOR data".into());
                }
                arg = self.buf[self.pos + 1] as u64;
                self.pos += 2;
            }
            25 => {
                if self.pos + 3 > self.buf.len() {
                    return Err("Unexpected end of CBOR data".into());
                }
                arg = u16::from_be_bytes([self.buf[self.pos + 1], self.buf[self.pos + 2]]) as u64;
                self.pos += 3;
            }
            26 => {
                if self.pos + 5 > self.buf.len() {
                    return Err("Unexpected end of CBOR data".into());
                }
                let mut a = [0u8; 4];
                a.copy_from_slice(&self.buf[self.pos + 1..self.pos + 5]);
                arg = u32::from_be_bytes(a) as u64;
                self.pos += 5;
            }
            27 => {
                if self.pos + 9 > self.buf.len() {
                    return Err("Unexpected end of CBOR data".into());
                }
                let mut a = [0u8; 8];
                a.copy_from_slice(&self.buf[self.pos + 1..self.pos + 9]);
                arg = u64::from_be_bytes(a);
                self.pos += 9;
            }
            31 => {
                if !matches!(major, 2 | 3 | 4 | 5 | 7) {
                    return Err("Invalid indefinite CBOR value".into());
                }
                self.pos += 1;
                return Ok(Val {
                    major,
                    indef: true,
                    arg: 0,
                });
            }
            _ => return Err("Invalid CBOR additional info".into()),
        }
        Ok(Val {
            major,
            indef: false,
            arg,
        })
    }

    // Read the next CBOR value, skipping tags.
    fn next(&mut self) -> Result<Val, String> {
        loop {
            let v = self.head()?;
            if v.major != 6 {
                return Ok(v);
            }
        }
    }

    fn bytes(&mut self, v: &Val) -> Result<&'a [u8], String> {
        if v.indef || !matches!(v.major, 2 | 3) {
            return Err("Expected CBOR byte/text string".into());
        }
        let rem = (self.buf.len() - self.pos) as u64;
        if v.arg > rem {
            return Err("Unexpected end of CBOR data".into());
        }
        let start = self.pos;
        self.pos += v.arg as usize;
        Ok(&self.buf[start..self.pos])
    }

    fn skip(&mut self, v: Val, depth: u32) -> Result<(), String> {
        if depth > 128 {
            return Err("CBOR nesting too deep".into());
        }
        if v.major != MAJOR_SIMPLE && v.indef {
            loop {
                let n = self.next()?;
                if n.is_end() {
                    return Ok(());
                }
                self.skip(n, depth + 1)?;
            }
        }
        match v.major {
            2 | 3 => {
                let rem = (self.buf.len() - self.pos) as u64;
                if v.arg > rem {
                    return Err("Unexpected end of CBOR data".into());
                }
                self.pos += v.arg as usize;
            }
            4 => {
                if v.arg > (1 << 24) {
                    return Err("CBOR array too large".into());
                }
                for _ in 0..v.arg {
                    let n = self.next()?;
                    self.skip(n, depth + 1)?;
                }
            }
            5 => {
                if v.arg > (1 << 24) {
                    return Err("CBOR map too large".into());
                }
                for _ in 0..(v.arg * 2) {
                    let n = self.next()?;
                    self.skip(n, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn val_u64(v: &Val) -> Result<u64, String> {
    if v.major == MAJOR_POS {
        Ok(v.arg)
    } else {
        Err("Expected unsigned CBOR integer".into())
    }
}

fn val_uint(v: &Val, max: u64) -> Result<u64, String> {
    let n = val_u64(v)?;
    if n > max {
        return Err("CBOR integer out of range".into());
    }
    Ok(n)
}

fn val_i32(v: &Val) -> Result<i32, String> {
    match v.major {
        MAJOR_POS => {
            if v.arg <= i32::MAX as u64 {
                Ok(v.arg as i32)
            } else {
                Err("CBOR integer out of range".into())
            }
        }
        MAJOR_NEG => {
            if v.arg <= i32::MAX as u64 {
                Ok(-1 - (v.arg as i64) as i32)
            } else {
                Err("CBOR integer out of range".into())
            }
        }
        _ => Err("Expected CBOR integer".into()),
    }
}

fn val_itemref(v: &Val, cur: u64) -> Result<u64, String> {
    match v.major {
        MAJOR_POS => Ok(v.arg),
        MAJOR_NEG => {
            if v.arg >= (cur & 0xffffff) {
                Err("Invalid relative item reference".into())
            } else {
                Ok(cur - v.arg - 1)
            }
        }
        _ => Err("Expected item reference".into()),
    }
}

fn parse_etype(v: &Val) -> Result<EType, String> {
    let n = val_i32(v)?;
    Ok(EType::from_i32(n).unwrap_or(if n < 0 { EType::Pattern } else { EType::NonReg }))
}

struct RawItem {
    etype: EType,
    name: Name,
    prev: Option<u64>,
    sub: Option<u64>,
    asize: u64,
    blocks: u64,
    dev: Option<u64>,
    rderr: bool,
    ino: u64,
    nlink: u32,
    ext: Ext,
}

fn parse_item_at(buf: &[u8], cur_ref: u64) -> Result<RawItem, String> {
    let mut cbor = Cbor::new(buf);
    let head = cbor.next()?;
    if head.major != 5 {
        return Err("Item is not a CBOR map".into());
    }
    let mut remaining: Option<u64> = if head.indef { None } else { Some(head.arg) };

    let mut etype: Option<EType> = None;
    let mut name: Option<Name> = None;
    let mut prev: Option<u64> = None;
    let mut sub: Option<u64> = None;
    let mut asize = 0u64;
    let mut blocks = 0u64;
    let mut dev: Option<u64> = None;
    let mut rderr = false;
    let mut ino = 0u64;
    let mut nlink = 0u32;
    let mut ext = Ext::default();

    loop {
        let key = match remaining {
            Some(0) => break,
            Some(n) => {
                remaining = Some(n - 1);
                cbor.next()?
            }
            None => {
                let k = cbor.next()?;
                if k.is_end() {
                    break;
                }
                k
            }
        };

        if key.major == MAJOR_POS && key.arg <= 18 {
            let val = cbor.next()?;
            match key.arg {
                K_TYPE => etype = Some(parse_etype(&val)?),
                K_NAME => {
                    let b = cbor.bytes(&val)?;
                    if b.is_empty() {
                        return Err("Empty item name".into());
                    }
                    name = Some(Arc::from(b));
                }
                K_PREV => prev = Some(val_itemref(&val, cur_ref)?),
                K_ASIZE => asize = val_u64(&val)?,
                K_DSIZE => blocks = val_u64(&val)? / 512,
                K_DEV => dev = Some(val_u64(&val)?),
                K_RDERR => rderr = val.major == MAJOR_SIMPLE && val.arg == 21,
                K_CUMASIZE | K_CUMDSIZE | K_SHRASIZE | K_SHRDSIZE | K_ITEMS => {
                    let _ = val_u64(&val)?;
                }
                K_SUB => sub = Some(val_itemref(&val, cur_ref)?),
                K_INO => ino = val_u64(&val)?,
                K_NLINK => nlink = val_uint(&val, u32::MAX as u64)? as u32,
                K_UID => {
                    ext.uid = val_uint(&val, u32::MAX as u64)? as u32;
                    ext.hasuid = true;
                }
                K_GID => {
                    ext.gid = val_uint(&val, u32::MAX as u64)? as u32;
                    ext.hasgid = true;
                }
                K_MODE => {
                    ext.mode = val_uint(&val, u16::MAX as u64)? as u16;
                    ext.hasmode = true;
                }
                K_MTIME => {
                    ext.mtime = val_u64(&val)?;
                    ext.hasmtime = true;
                }
                _ => cbor.skip(val, 0)?,
            }
        } else {
            cbor.skip(key, 0)?;
            let val = cbor.next()?;
            cbor.skip(val, 0)?;
        }
    }

    let etype = etype.ok_or_else(|| "Item missing type field".to_string())?;
    let name = name.ok_or_else(|| "Item missing name field".to_string())?;
    Ok(RawItem {
        etype,
        name,
        prev,
        sub,
        asize,
        blocks,
        dev,
        rderr,
        ino,
        nlink,
        ext,
    })
}

struct Importer<'a> {
    data: &'a [u8],
    block_index: Vec<u64>,
    blocks: Vec<Option<Vec<u8>>>,
    seen: HashSet<u64>,
}

impl<'a> Importer<'a> {
    fn ensure_block(&mut self, num: usize) -> Result<(), String> {
        if num >= self.block_index.len() {
            return Err("Block number out of range".into());
        }
        if self.blocks[num].is_some() {
            return Ok(());
        }
        let offlen = self.block_index[num];
        let off = (offlen >> 24) as usize;
        let len = (offlen & 0xffffff) as usize;
        if len <= 12 {
            return Err("Invalid data block length".into());
        }
        let end = off
            .checked_add(len)
            .ok_or_else(|| "Invalid data block offset".to_string())?;
        if end > self.data.len() || off < 8 {
            return Err("Data block outside file".into());
        }
        let header = u32::from_be_bytes([
            self.data[off],
            self.data[off + 1],
            self.data[off + 2],
            self.data[off + 3],
        ]);
        if (header >> 28) != 0 || (header & 0x0fffffff) as usize != len {
            return Err("Invalid data block header".into());
        }
        let bnum = u32::from_be_bytes([
            self.data[off + 4],
            self.data[off + 5],
            self.data[off + 6],
            self.data[off + 7],
        ]);
        if bnum as usize != num {
            return Err("Data block number mismatch".into());
        }
        let footer = u32::from_be_bytes([
            self.data[end - 4],
            self.data[end - 3],
            self.data[end - 2],
            self.data[end - 1],
        ]);
        if footer != header {
            return Err("Invalid data block footer".into());
        }
        let compressed = &self.data[off + 8..end - 4];
        let decoder = zstd::stream::read::Decoder::new(compressed)
            .map_err(|e| format!("Error decompressing block {}: {}", num, e))?;
        let mut raw = Vec::new();
        decoder
            .take((1u64 << 24) as u64)
            .read_to_end(&mut raw)
            .map_err(|e| format!("Error decompressing block {}: {}", num, e))?;
        if raw.is_empty() || raw.len() >= MAX_BLOCK_OFFSET {
            return Err("Invalid decompressed block size".into());
        }
        self.blocks[num] = Some(raw);
        Ok(())
    }

    fn parse_unique(&mut self, r: u64) -> Result<RawItem, String> {
        if r >= (1u64 << 56) {
            return Err("Invalid item reference".into());
        }
        if !self.seen.insert(r) {
            return Err("Duplicate item reference".into());
        }
        let block_num = (r >> 24) as usize;
        let off = (r & 0xffffff) as usize;
        self.ensure_block(block_num)?;
        let block = self.blocks[block_num].as_ref().unwrap();
        if off >= block.len() {
            return Err("Item offset outside block".into());
        }
        parse_item_at(&block[off..], r)
    }

    fn build_tree(&mut self, root_ref: u64, extended: bool) -> Result<Arc<DirSlot>, String> {
        let root_item = self.parse_unique(root_ref)?;
        if root_item.etype != EType::Dir {
            return Err("Root item is not a directory".into());
        }
        self.build_dir(root_item, None, 0, 0, extended)
    }

    fn build_dir(
        &mut self,
        item: RawItem,
        parent: Option<&Arc<DirSlot>>,
        parent_dev: u64,
        depth: u32,
        extended: bool,
    ) -> Result<Arc<DirSlot>, String> {
        if depth > 4096 {
            return Err("Directory nesting too deep".into());
        }
        let dev = item.dev.unwrap_or(parent_dev);
        let own_ext = if extended && !item.ext.is_empty() {
            Some(item.ext.clone())
        } else {
            None
        };
        let name = item.name.clone();
        let dir = DirSlot::new(
            name,
            parent.map(|p| Arc::downgrade(p) as Weak<DirSlot>),
            dev,
            item.blocks,
            item.asize,
            own_ext,
        );
        if item.rderr {
            dir.set_read_error();
        }

        let mut entries = Vec::new();
        let mut cur = item.sub;
        while let Some(cref) = cur {
            let child = self.parse_unique(cref)?;
            cur = child.prev;
            let entry = self.build_entry(child, &dir, dev, depth + 1, extended)?;
            entries.push(entry);
        }
        entries.reverse();
        dir.set_entries(entries);
        Ok(dir)
    }

    fn build_entry(
        &mut self,
        item: RawItem,
        parent: &Arc<DirSlot>,
        parent_dev: u64,
        depth: u32,
        extended: bool,
    ) -> Result<Entry, String> {
        let name = item.name.clone();
        let ext_opt = if extended && !item.ext.is_empty() {
            Some(Box::new(item.ext.clone()))
        } else {
            None
        };
        let data = match item.etype {
            EType::Dir => {
                let child = self.build_dir(item, Some(parent), parent_dev, depth, extended)?;
                EntryData::Dir(child)
            }
            EType::Reg => EntryData::Reg {
                blocks: item.blocks,
                size: item.asize,
            },
            EType::NonReg => EntryData::NonReg {
                blocks: item.blocks,
                size: item.asize,
            },
            EType::Link => EntryData::Link {
                blocks: item.blocks,
                size: item.asize,
                ino: item.ino,
                nlink: item.nlink,
            },
            other => EntryData::Special(other),
        };
        let ext = if matches!(data, EntryData::Dir(_)) {
            None
        } else {
            ext_opt
        };
        Ok(Entry { name, data, ext })
    }
}

pub fn import(head: &[u8], rest: Box<dyn Read>, extended: bool) -> Result<Arc<DirSlot>, String> {
    if head != &SIGNATURE[..] {
        return Err("Invalid file signature".into());
    }
    let mut rest = rest;
    let mut data = Vec::new();
    data.extend_from_slice(head);
    rest.read_to_end(&mut data)
        .map_err(|e| format!("Error reading from file: {}", e))?;
    let size = data.len();
    if size < 16 {
        return Err("Unexpected end of file".into());
    }

    let index_header = u32::from_be_bytes([
        data[size - 4],
        data[size - 3],
        data[size - 2],
        data[size - 1],
    ]);
    if (index_header >> 28) != 1 || (index_header & 7) != 0 {
        return Err("Invalid index block header".into());
    }
    let total_index_len = (index_header & 0x0fffffff) as usize;
    if total_index_len < 8 || total_index_len > size {
        return Err("Invalid index block length".into());
    }
    let index_start = size - total_index_len;
    if index_start < 8 {
        return Err("Invalid index block position".into());
    }
    let leading_header = u32::from_be_bytes([
        data[index_start],
        data[index_start + 1],
        data[index_start + 2],
        data[index_start + 3],
    ]);
    if leading_header != index_header {
        return Err("Index block header/footer mismatch".into());
    }
    let middle_len = total_index_len - 8;
    if middle_len < 8 || middle_len % 8 != 0 {
        return Err("Invalid index block contents".into());
    }
    let middle = &data[index_start + 4..size - 4];
    let nblocks = middle_len / 8 - 1;
    let mut block_index = Vec::with_capacity(nblocks);
    for i in 0..nblocks {
        let b = &middle[i * 8..i * 8 + 8];
        block_index.push(u64::from_be_bytes(b.try_into().unwrap()));
    }
    let root_ref = u64::from_be_bytes(middle[nblocks * 8..nblocks * 8 + 8].try_into().unwrap());

    let mut importer = Importer {
        data: &data,
        block_index,
        blocks: vec![None; nblocks],
        seen: HashSet::new(),
    };
    importer.build_tree(root_ref, extended)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_len() {
        assert_eq!(SIGNATURE.len(), 8);
    }
}
