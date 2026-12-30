// SPDX-License-Identifier: MIT
// Small helpers ported from the Zig ncdu implementation.

use rustc_hash::FxHasher;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::ffi::CStr;
use std::hash::Hasher;
use std::io;

pub fn name_hash(b: &[u8]) -> u64 {
    let mut h = FxHasher::default();
    h.write(b);
    h.finish()
}

pub fn blocks_to_size(b: u64) -> u64 {
    b.saturating_mul(512)
}

pub fn fmt5dec(n: u64) -> [u8; 5] {
    debug_assert!(n <= 9999);
    let mut buf = *b"  0.0";
    let mut v = n;
    buf[4] += (v % 10) as u8;
    v /= 10;
    buf[2] += (v % 10) as u8;
    v /= 10;
    if v == 0 {
        return buf;
    }
    buf[1] = b'0' + (v % 10) as u8;
    v /= 10;
    if v == 0 {
        return buf;
    }
    buf[0] = b'0' + v as u8;
    buf
}

pub fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

pub fn is_whitespace(b: u8) -> bool {
    b.is_ascii_whitespace()
}

/// Port of the strnatcmp() implementation used by ncdu.
pub fn strnatcmp(a: &[u8], b: &[u8]) -> Ordering {
    let at = |i: usize| -> u8 {
        if i < a.len() {
            a[i]
        } else {
            0
        }
    };
    let bt = |i: usize| -> u8 {
        if i < b.len() {
            b[i]
        } else {
            0
        }
    };
    let mut ai: usize = 0;
    let mut bi: usize = 0;
    loop {
        while is_whitespace(at(ai)) {
            ai += 1;
        }
        while is_whitespace(bt(bi)) {
            bi += 1;
        }
        if is_digit(at(ai)) && is_digit(bt(bi)) {
            if at(ai) == b'0' || bt(bi) == b'0' {
                // compare_left
                loop {
                    if !is_digit(at(ai)) && !is_digit(bt(bi)) {
                        break;
                    }
                    if !is_digit(at(ai)) {
                        return Ordering::Less;
                    }
                    if !is_digit(bt(bi)) {
                        return Ordering::Greater;
                    }
                    if at(ai) < bt(bi) {
                        return Ordering::Less;
                    }
                    if at(ai) > bt(bi) {
                        return Ordering::Greater;
                    }
                    ai += 1;
                    bi += 1;
                }
            } else {
                // compare_right - for right-aligned numbers
                let mut bias = Ordering::Equal;
                loop {
                    if !is_digit(at(ai)) && !is_digit(bt(bi)) {
                        if bias != Ordering::Equal || (at(ai) == 0 && bt(bi) == 0) {
                            return bias;
                        } else {
                            break;
                        }
                    }
                    if !is_digit(at(ai)) {
                        return Ordering::Less;
                    }
                    if !is_digit(bt(bi)) {
                        return Ordering::Greater;
                    }
                    if bias == Ordering::Equal {
                        if at(ai) < bt(bi) {
                            bias = Ordering::Less;
                        }
                        if at(ai) > bt(bi) {
                            bias = Ordering::Greater;
                        }
                    }
                    ai += 1;
                    bi += 1;
                }
            }
        }
        if at(ai) == 0 && bt(bi) == 0 {
            return Ordering::Equal;
        }
        if at(ai) < bt(bi) {
            return Ordering::Less;
        }
        if at(ai) > bt(bi) {
            return Ordering::Greater;
        }
        ai += 1;
        bi += 1;
    }
}

pub fn expanduser(path: &[u8]) -> Vec<u8> {
    if path.is_empty() || path[0] != b'~' {
        return path.to_vec();
    }
    let len = path.iter().position(|&c| c == b'/').unwrap_or(path.len());
    let home: Option<Vec<u8>> = unsafe {
        if len == 1 {
            if let Some(h) = std::env::var_os("HOME") {
                use std::os::unix::ffi::OsStrExt;
                Some(h.as_bytes().to_vec())
            } else {
                let pw = libc::getpwuid(libc::getuid());
                if pw.is_null() {
                    None
                } else {
                    Some(CStr::from_ptr((*pw).pw_dir).to_bytes().to_vec())
                }
            }
        } else {
            let name = match std::ffi::CString::new(&path[1..len]) {
                Ok(n) => n,
                Err(_) => return path.to_vec(),
            };
            let pw = libc::getpwnam(name.as_ptr());
            if pw.is_null() {
                None
            } else {
                Some(CStr::from_ptr((*pw).pw_dir).to_bytes().to_vec())
            }
        }
    };
    let Some(mut home) = home else {
        return path.to_vec();
    };
    while home.ends_with(b"/") {
        home.pop();
    }
    if home.is_empty() && path.len() == len {
        return b"/".to_vec();
    }
    let mut out = home;
    out.extend_from_slice(&path[len..]);
    out
}

/// Error messages matching the ones ncdu shows for common I/O errors.
pub fn error_string(e: &io::Error) -> String {
    let Some(code) = e.raw_os_error() else {
        return e.to_string();
    };
    let s = match code {
        libc::EACCES | libc::EPERM => "Access denied",
        libc::ENOTEMPTY => "Directory not empty",
        libc::EDQUOT => "Disk quota exceeded",
        libc::ETXTBSY => "File is busy",
        libc::ENOENT => "No such file or directory",
        libc::EIO => "I/O error",
        libc::EFBIG => "File too big",
        libc::ENOEXEC => "Invalid executable",
        libc::EISDIR => "Is a directory",
        libc::ENAMETOOLONG => "Filename too long",
        libc::ENOSPC => "No space left on device",
        libc::ENOTDIR => "Not a directory",
        libc::ENOMEM => "Out of memory",
        libc::EMFILE => "Process file descriptor limit exceeded",
        libc::EROFS => "Read-only filesystem",
        libc::ELOOP => "Symlink loop",
        libc::ENFILE => "System file descriptor limit exceeded",
        _ => return e.to_string(),
    };
    s.to_string()
}

pub fn is_valid_utf8_printable(input: &[u8]) -> bool {
    if std::str::from_utf8(input).is_err() {
        return false;
    }
    !input.iter().any(|&b| b <= 0x1f || b == 0x7f)
}

/// Convert arbitrary bytes to printable (mostly) UTF-8 like ncdu's toUtf8().
pub fn to_utf8_into(input: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(input.len());
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        if b <= 0x1f || b == 0x7f {
            out.extend_from_slice(format!("\\x{:02X}", b).as_bytes());
            i += 1;
            continue;
        }
        if b < 0x80 {
            out.push(b);
            i += 1;
            continue;
        }
        let width = match b {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 0,
        };
        if width > 0
            && i + width <= input.len()
            && std::str::from_utf8(&input[i..i + width]).is_ok()
        {
            out.extend_from_slice(&input[i..i + width]);
            i += width;
        } else {
            out.extend_from_slice(format!("\\x{:02X}", b).as_bytes());
            i += 1;
        }
    }
}

fn utf8_chars(s: &[u8]) -> Vec<(usize, usize, i32)> {
    // (byte offset, byte len, codepoint)
    let mut res = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let b = s[i];
        let w = match b {
            0x00..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 1,
        };
        if i + w <= s.len() && std::str::from_utf8(&s[i..i + w]).is_ok() {
            let cp = std::str::from_utf8(&s[i..i + w])
                .ok()
                .and_then(|x| x.chars().next())
                .map(|c| c as i32)
                .unwrap_or(0xfffd);
            res.push((i, w, cp));
            i += w;
        } else {
            res.push((i, 1, 0xfffd));
            i += 1;
        }
    }
    res
}

extern "C" {
    fn wcwidth(c: i32) -> i32;
}

fn cp_width(cp: i32) -> u32 {
    let w = unsafe { wcwidth(cp) };
    if w < 0 {
        0
    } else {
        w as u32
    }
}

/// Shorten a UTF-8 string to at most max_width terminal columns, keeping prefix and suffix.
pub fn shorten<'a>(input: &'a [u8], max_width: u32, scratch: &'a mut Vec<u8>) -> Cow<'a, [u8]> {
    if max_width < 4 {
        return Cow::Borrowed(b"...");
    }
    let chars = utf8_chars(input);
    let mut total_width: u32 = 0;
    let mut prefix_width: u32 = 0;
    let mut prefix_end: usize = 0;
    let mut prefix_done = false;
    for &(off, len, cp) in &chars {
        let cw = cp_width(cp);
        total_width += cw;
        if !prefix_done && prefix_width + cw <= (max_width - 1) / 2 - 1 {
            prefix_width += cw;
            prefix_end = off + len;
        } else {
            prefix_done = true;
        }
    }
    if total_width <= max_width {
        return Cow::Borrowed(input);
    }
    scratch.clear();
    scratch.extend_from_slice(&input[..prefix_end]);
    scratch.extend_from_slice(b"...");
    let mut start_width = prefix_width;
    for &(off, len, cp) in &chars {
        if off < prefix_end {
            continue;
        }
        let cw = cp_width(cp);
        start_width += cw;
        if total_width.saturating_sub(start_width) <= max_width - prefix_width - 3 {
            scratch.extend_from_slice(&input[off + len..]);
            break;
        }
    }
    Cow::Borrowed(scratch.as_slice())
}

pub struct FmtSize {
    pub num: [u8; 5],
    pub unit: &'static [u8],
}

impl FmtSize {
    pub fn fmt(v: u64, si: bool) -> FmtSize {
        fn init(unit: &'static [u8], n: u64, mul: u64, div: u64) -> FmtSize {
            let val = (n.saturating_mul(mul).saturating_add(div / 2)) / div;
            FmtSize {
                num: fmt5dec(val.min(9999)),
                unit,
            }
        }
        if si {
            if v < 1000 {
                init(b"  B", v, 10, 1)
            } else if v < 999_950 {
                init(b" kB", v, 1, 100)
            } else if v < 999_950_000 {
                init(b" MB", v, 1, 100_000)
            } else if v < 999_950_000_000 {
                init(b" GB", v, 1, 100_000_000)
            } else if v < 999_950_000_000_000 {
                init(b" TB", v, 1, 100_000_000_000)
            } else if v < 999_950_000_000_000_000 {
                init(b" PB", v, 1, 100_000_000_000_000)
            } else {
                init(b" EB", v, 1, 100_000_000_000_000_000)
            }
        } else {
            if v < 1000 {
                init(b"   B", v, 10, 1)
            } else if v < 1_023_949 {
                init(b" KiB", v, 10, 1 << 10)
            } else if v < 1_048_523_572 {
                init(b" MiB", v, 10, 1 << 20)
            } else if v < 1_073_688_136_909 {
                init(b" GiB", v, 10, 1 << 30)
            } else if v < 1_099_456_652_194_612 {
                init(b" TiB", v, 10, 1 << 40)
            } else if v < 1_125_843_611_847_281_869 {
                init(b" PiB", v, 10, 1 << 50)
            } else {
                init(b" EiB", v, 1, (1u64 << 60) / 10)
            }
        }
    }
}

pub fn fmt_num_sep(v: u64, sep: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let s = v.to_string();
    let bytes = s.as_bytes();
    for (n, &d) in bytes.iter().enumerate() {
        if n != 0 && (bytes.len() - n) % 3 == 0 {
            out.extend_from_slice(sep);
        }
        out.push(d);
    }
}

pub fn cstring(bytes: &[u8]) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(bytes).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt5dec_tests() {
        assert_eq!(&fmt5dec(0), b"  0.0");
        assert_eq!(&fmt5dec(5), b"  0.5");
        assert_eq!(&fmt5dec(95), b"  9.5");
        assert_eq!(&fmt5dec(125), b" 12.5");
        assert_eq!(&fmt5dec(1239), b"123.9");
        assert_eq!(&fmt5dec(9999), b"999.9");
    }

    #[test]
    fn natsort_tests() {
        let w = [
            "1-02",
            "1-2",
            "1-20",
            "1.002.01",
            "1.002.03",
            "1.002.08",
            "1.009.02",
            "1.009.10",
            "1.009.20",
            "1.010.12",
            "1.011.02",
            "10-20",
            "1999-3-3",
            "1999-12-25",
            "2000-1-2",
            "2000-1-10",
            "2000-3-23",
            "fred",
            "jane",
            "pic01",
            "pic02",
            "pic02a",
            "pic02000",
            "pic05",
            "pic2",
            "pic3",
            "pic4",
            "pic 4 else",
            "pic 5",
            "pic 5 ",
            "pic 5 something",
            "pic 6",
            "pic   7",
            "pic100",
            "pic100a",
            "pic120",
            "pic121",
            "tom",
            "x2-g8",
            "x2-y08",
            "x2-y7",
            "x8-y8",
        ];
        for i in 0..w.len() {
            assert_eq!(strnatcmp(w[i].as_bytes(), w[i].as_bytes()), Ordering::Equal);
            for j in 0..i {
                assert_eq!(
                    strnatcmp(w[i].as_bytes(), w[j].as_bytes()),
                    Ordering::Greater,
                    "{} vs {}",
                    w[i],
                    w[j]
                );
            }
            for j in (i + 1)..w.len() {
                assert_eq!(
                    strnatcmp(w[i].as_bytes(), w[j].as_bytes()),
                    Ordering::Less,
                    "{} vs {}",
                    w[i],
                    w[j]
                );
            }
        }
    }

    #[test]
    fn fmt_size_tests() {
        let f = |v, si| {
            let x = FmtSize::fmt(v, si);
            format!(
                "{}{}",
                String::from_utf8_lossy(&x.num),
                String::from_utf8_lossy(x.unit)
            )
        };
        assert_eq!(f(0, true), "  0.0  B");
        assert_eq!(f(999, true), "999.0  B");
        assert_eq!(f(1000, true), "  1.0 kB");
        assert_eq!(f(1049, true), "  1.0 kB");
        assert_eq!(f(1050, true), "  1.1 kB");
        assert_eq!(f(999_949, true), "999.9 kB");
        assert_eq!(f(999_950, true), "  1.0 MB");
        assert_eq!(f(u64::MAX, true), " 18.4 EB");
        assert_eq!(f(0, false), "  0.0   B");
        assert_eq!(f(999, false), "999.0   B");
        assert_eq!(f(1000, false), "  1.0 KiB");
        assert_eq!(f(1_048_523_571, false), "999.9 MiB");
        assert_eq!(f(1_048_523_572, false), "  1.0 GiB");
        assert_eq!(f(u64::MAX, false), " 16.0 EiB");
    }

    #[test]
    fn shorten_tests() {
        unsafe {
            libc::setlocale(libc::LC_ALL, b"\0".as_ptr() as *const _);
        }
        let mut buf = Vec::new();
        let sh = |s: &str, w: u32, buf: &mut Vec<u8>| -> String {
            let r = shorten(s.as_bytes(), w, buf);
            String::from_utf8_lossy(&r).into_owned()
        };
        assert_eq!(sh("abcde", 3, &mut buf), "...");
        assert_eq!(sh("abcde", 5, &mut buf), "abcde");
        assert_eq!(sh("abcde", 4, &mut buf), "...e");
        assert_eq!(sh("abcdefgh", 6, &mut buf), "a...gh");
        assert_eq!(sh("abcdefgh", 7, &mut buf), "ab...gh");
        assert_eq!(sh("ＡＢＣＤＥＦＧＨ", 16, &mut buf), "ＡＢＣＤＥＦＧＨ");
        assert_eq!(sh("ＡＢＣＤＥＦＧＨ", 7, &mut buf), "Ａ...Ｈ");
        assert_eq!(sh("ＡＢＣＤＥＦＧＨ", 8, &mut buf), "Ａ...Ｈ");
        assert_eq!(sh("ＡＢＣＤＥＦＧＨ", 9, &mut buf), "Ａ...ＧＨ");
        assert_eq!(sh("ＡaＢＣＤＥＦＧＨ", 8, &mut buf), "Ａ...Ｈ");
        assert_eq!(sh("ＡＢＣＤＥＦＧaＨ", 8, &mut buf), "Ａ...aＨ");
        assert_eq!(sh("ＡＢＣＤＥＦＧＨ", 15, &mut buf), "ＡＢＣ...ＦＧＨ");
    }
}
