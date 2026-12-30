// SPDX-License-Identifier: MIT
// CLI, config file handling and runtime configuration.

use std::ffi::CStr;
use std::sync::{LazyLock, RwLock};

use crate::util;

pub const PROGRAM_NAME: &str = "fastdu";
pub const PROGRAM_VERSION: &str = "2.9.2";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Name,
    Blocks,
    Size,
    Items,
    Mtime,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortOrder {
    Asc,
    Desc,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanUi {
    None,
    Line,
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorScheme {
    Off,
    Dark,
    DarkBg,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SharedCol {
    Off,
    Shared,
    Unique,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphStyle {
    Hash,
    Half,
    Eighth,
}

#[derive(Clone)]
pub struct Config {
    pub same_fs: bool,
    pub extended: bool,
    pub follow_symlinks: bool,
    pub exclude_caches: bool,
    pub exclude_kernfs: bool,
    pub threads: usize,
    pub complevel: i32,
    pub compress: bool,
    pub export_block_size: Option<usize>,

    pub update_delay: u64, // nanoseconds
    pub scan_ui: Option<ScanUi>,
    pub si: bool,
    pub nc_tty: bool,
    pub ui_color: ColorScheme,
    pub thousands_sep: Vec<u8>,

    pub show_hidden: bool,
    pub show_blocks: bool,
    pub show_shared: SharedCol,
    pub show_items: bool,
    pub show_mtime: bool,
    pub show_graph: bool,
    pub show_percent: bool,
    pub graph_style: GraphStyle,
    pub sort_col: SortCol,
    pub sort_order: SortOrder,
    pub sort_dirsfirst: bool,
    pub sort_natural: bool,

    pub imported: bool,
    pub binreader: bool,
    pub can_delete: Option<bool>,
    pub can_shell: Option<bool>,
    pub can_refresh: Option<bool>,
    pub confirm_quit: bool,
    pub confirm_delete: bool,
    pub ignore_delete_errors: bool,
    pub delete_command: Vec<u8>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            same_fs: false,
            extended: false,
            follow_symlinks: false,
            exclude_caches: false,
            exclude_kernfs: false,
            // 0 = automatic: use available CPU count. This is the main speed
            // difference from upstream 2.x, which defaults to one thread.
            threads: 0,
            complevel: 4,
            compress: false,
            export_block_size: None,

            update_delay: 100 * 1_000_000,
            scan_ui: None,
            si: false,
            nc_tty: false,
            ui_color: ColorScheme::Off,
            thousands_sep: b",".to_vec(),

            show_hidden: true,
            show_blocks: true,
            show_shared: SharedCol::Shared,
            show_items: false,
            show_mtime: false,
            show_graph: true,
            show_percent: false,
            graph_style: GraphStyle::Hash,
            sort_col: SortCol::Blocks,
            sort_order: SortOrder::Desc,
            sort_dirsfirst: false,
            sort_natural: true,

            imported: false,
            binreader: false,
            can_delete: None,
            can_shell: None,
            can_refresh: None,
            confirm_quit: false,
            confirm_delete: true,
            ignore_delete_errors: false,
            delete_command: Vec::new(),
        }
    }
}

pub static CONFIG: LazyLock<RwLock<Config>> = LazyLock::new(|| RwLock::new(Config::default()));

pub fn with_cfg<R>(f: impl FnOnce(&Config) -> R) -> R {
    f(&CONFIG.read().unwrap())
}

pub fn with_cfg_mut<R>(f: impl FnOnce(&mut Config) -> R) -> R {
    f(&mut CONFIG.write().unwrap())
}

pub fn init_locale() {
    unsafe {
        libc::setlocale(libc::LC_ALL, b"\0".as_ptr() as *const _);
        let lc = libc::localeconv();
        if !lc.is_null() {
            let sep = (*lc).thousands_sep;
            if !sep.is_null() {
                let bytes = CStr::from_ptr(sep).to_bytes();
                if !bytes.is_empty() {
                    with_cfg_mut(|c| c.thousands_sep = bytes.to_vec());
                }
            }
        }
    }
}

pub struct Cli {
    pub scan_dir: Option<Vec<u8>>,
    pub import_file: Option<Vec<u8>>,
    pub export_json: Option<Vec<u8>>,
    pub export_bin: Option<Vec<u8>>,
    pub quit_after_scan: bool,
}

struct ArgParser {
    lst: Vec<Vec<u8>>,
    idx: usize,
    short: Option<Vec<u8>>,
    last: Option<Vec<u8>>,
    last_arg: Option<Vec<u8>>,
    argsep: bool,
    ignerror: bool,
}

struct Opt {
    opt: bool,
    val: Vec<u8>,
}

impl Opt {
    fn is(&self, s: &[u8]) -> bool {
        self.opt && self.val == s
    }
}

impl ArgParser {
    fn new(lst: Vec<Vec<u8>>) -> Self {
        ArgParser {
            lst,
            idx: 0,
            short: None,
            last: None,
            last_arg: None,
            argsep: false,
            ignerror: false,
        }
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        if self.idx >= self.lst.len() {
            return None;
        }
        let v = self.lst[self.idx].clone();
        self.idx += 1;
        Some(v)
    }

    fn shortopt(&mut self, s: &[u8]) -> Opt {
        let val = vec![b'-', s[0]];
        self.short = if s.len() > 1 {
            Some(s[1..].to_vec())
        } else {
            None
        };
        self.last = Some(val.clone());
        Opt { opt: true, val }
    }

    fn next(&mut self) -> Result<Option<Opt>, String> {
        if let Some(a) = &self.last_arg {
            return Err(format!(
                "Option '{}' does not expect an argument.\n",
                String::from_utf8_lossy(a)
            ));
        }
        if let Some(s) = self.short.take() {
            return Ok(Some(self.shortopt(&s)));
        }
        let Some(val) = self.pop() else {
            return Ok(None);
        };
        if self.argsep || val.is_empty() || val[0] != b'-' || val == b"-" {
            return Ok(Some(Opt { opt: false, val }));
        }
        if val.len() == 1 {
            return Err("Invalid option '-'.\n".to_string());
        }
        if val.len() == 2 && val[1] == b'-' {
            self.argsep = true;
            return self.next();
        }
        if val[1] == b'-' {
            if let Some(sep) = val.iter().position(|&b| b == b'=') {
                if sep == 2 {
                    return Err(format!(
                        "Invalid option '{}'.\n",
                        String::from_utf8_lossy(&val)
                    ));
                }
                self.last_arg = Some(val[sep + 1..].to_vec());
                let key = val[0..sep].to_vec();
                self.last = Some(key.clone());
                return Ok(Some(Opt {
                    opt: true,
                    val: key,
                }));
            }
            self.last = Some(val.clone());
            return Ok(Some(Opt { opt: true, val }));
        }
        Ok(Some(self.shortopt(&val[1..])))
    }

    fn arg(&mut self) -> Result<Vec<u8>, String> {
        if let Some(a) = self.short.take() {
            return Ok(a);
        }
        if let Some(a) = self.last_arg.take() {
            return Ok(a);
        }
        if let Some(o) = self.pop() {
            return Ok(o);
        }
        let l = self
            .last
            .as_ref()
            .map(|x| String::from_utf8_lossy(x).into_owned())
            .unwrap_or_default();
        Err(format!("Option '{}' requires an argument.\n", l))
    }
}

fn parse_u64(val: &[u8]) -> Option<u64> {
    if val.is_empty() {
        return None;
    }
    let s = std::str::from_utf8(val).ok()?;
    s.parse::<u64>().ok()
}

fn arg_config(args: &mut ArgParser, opt: &Opt, infile: bool) -> Result<bool, String> {
    let key = opt.val.as_slice();
    let res: Result<(), String> = (|| {
        if opt.is(b"-q") || opt.is(b"--slow-ui-updates") {
            with_cfg_mut(|c| c.update_delay = 2 * 1_000_000_000);
        } else if opt.is(b"--fast-ui-updates") {
            with_cfg_mut(|c| c.update_delay = 100 * 1_000_000);
        } else if opt.is(b"-x") || opt.is(b"--one-file-system") {
            with_cfg_mut(|c| c.same_fs = true);
        } else if opt.is(b"--cross-file-system") {
            with_cfg_mut(|c| c.same_fs = false);
        } else if opt.is(b"-e") || opt.is(b"--extended") {
            with_cfg_mut(|c| c.extended = true);
        } else if opt.is(b"--no-extended") {
            with_cfg_mut(|c| c.extended = false);
        } else if opt.is(b"-r") {
            let can_delete_now = with_cfg(|c| c.can_delete.unwrap_or(true));
            if !can_delete_now {
                with_cfg_mut(|c| c.can_shell = Some(false));
            } else {
                with_cfg_mut(|c| c.can_delete = Some(false));
            }
        } else if opt.is(b"--enable-shell") {
            with_cfg_mut(|c| c.can_shell = Some(true));
        } else if opt.is(b"--disable-shell") {
            with_cfg_mut(|c| c.can_shell = Some(false));
        } else if opt.is(b"--enable-delete") {
            with_cfg_mut(|c| c.can_delete = Some(true));
        } else if opt.is(b"--disable-delete") {
            with_cfg_mut(|c| c.can_delete = Some(false));
        } else if opt.is(b"--enable-refresh") {
            with_cfg_mut(|c| c.can_refresh = Some(true));
        } else if opt.is(b"--disable-refresh") {
            with_cfg_mut(|c| c.can_refresh = Some(false));
        } else if opt.is(b"--show-hidden") {
            with_cfg_mut(|c| c.show_hidden = true);
        } else if opt.is(b"--hide-hidden") {
            with_cfg_mut(|c| c.show_hidden = false);
        } else if opt.is(b"--show-itemcount") {
            with_cfg_mut(|c| c.show_items = true);
        } else if opt.is(b"--hide-itemcount") {
            with_cfg_mut(|c| c.show_items = false);
        } else if opt.is(b"--show-mtime") {
            with_cfg_mut(|c| c.show_mtime = true);
        } else if opt.is(b"--hide-mtime") {
            with_cfg_mut(|c| c.show_mtime = false);
        } else if opt.is(b"--show-graph") {
            with_cfg_mut(|c| c.show_graph = true);
        } else if opt.is(b"--hide-graph") {
            with_cfg_mut(|c| c.show_graph = false);
        } else if opt.is(b"--show-percent") {
            with_cfg_mut(|c| c.show_percent = true);
        } else if opt.is(b"--hide-percent") {
            with_cfg_mut(|c| c.show_percent = false);
        } else if opt.is(b"--group-directories-first") {
            with_cfg_mut(|c| c.sort_dirsfirst = true);
        } else if opt.is(b"--no-group-directories-first") {
            with_cfg_mut(|c| c.sort_dirsfirst = false);
        } else if opt.is(b"--enable-natsort") {
            with_cfg_mut(|c| c.sort_natural = true);
        } else if opt.is(b"--disable-natsort") {
            with_cfg_mut(|c| c.sort_natural = false);
        } else if opt.is(b"--graph-style") {
            let val = args.arg()?;
            if val == b"hash" {
                with_cfg_mut(|c| c.graph_style = GraphStyle::Hash);
            } else if val == b"half-block" {
                with_cfg_mut(|c| c.graph_style = GraphStyle::Half);
            } else if val == b"eighth-block" || val == b"eigth-block" {
                with_cfg_mut(|c| c.graph_style = GraphStyle::Eighth);
            } else {
                return Err(format!(
                    "Unknown --graph-style option: {}.\n",
                    String::from_utf8_lossy(&val)
                ));
            }
        } else if opt.is(b"--sort") {
            let mut val = args.arg()?;
            let mut ord = None;
            if val.ends_with(b"-asc") {
                val.truncate(val.len() - 4);
                ord = Some(SortOrder::Asc);
            } else if val.ends_with(b"-desc") {
                val.truncate(val.len() - 5);
                ord = Some(SortOrder::Desc);
            }
            if val == b"name" {
                with_cfg_mut(|c| {
                    c.sort_col = SortCol::Name;
                    c.sort_order = ord.unwrap_or(SortOrder::Asc);
                });
            } else if val == b"disk-usage" {
                with_cfg_mut(|c| {
                    c.sort_col = SortCol::Blocks;
                    c.sort_order = ord.unwrap_or(SortOrder::Desc);
                });
            } else if val == b"apparent-size" {
                with_cfg_mut(|c| {
                    c.sort_col = SortCol::Size;
                    c.sort_order = ord.unwrap_or(SortOrder::Desc);
                });
            } else if val == b"itemcount" {
                with_cfg_mut(|c| {
                    c.sort_col = SortCol::Items;
                    c.sort_order = ord.unwrap_or(SortOrder::Desc);
                });
            } else if val == b"mtime" {
                with_cfg_mut(|c| {
                    c.sort_col = SortCol::Mtime;
                    c.sort_order = ord.unwrap_or(SortOrder::Asc);
                });
            } else {
                return Err(format!(
                    "Unknown --sort option: {}.\n",
                    String::from_utf8_lossy(&val)
                ));
            }
        } else if opt.is(b"--shared-column") {
            let val = args.arg()?;
            if val == b"off" {
                with_cfg_mut(|c| c.show_shared = SharedCol::Off);
            } else if val == b"shared" {
                with_cfg_mut(|c| c.show_shared = SharedCol::Shared);
            } else if val == b"unique" {
                with_cfg_mut(|c| c.show_shared = SharedCol::Unique);
            } else {
                return Err(format!(
                    "Unknown --shared-column option: {}.\n",
                    String::from_utf8_lossy(&val)
                ));
            }
        } else if opt.is(b"--apparent-size") {
            with_cfg_mut(|c| c.show_blocks = false);
        } else if opt.is(b"--disk-usage") {
            with_cfg_mut(|c| c.show_blocks = true);
        } else if opt.is(b"-0") {
            with_cfg_mut(|c| c.scan_ui = Some(ScanUi::None));
        } else if opt.is(b"-1") {
            with_cfg_mut(|c| c.scan_ui = Some(ScanUi::Line));
        } else if opt.is(b"-2") {
            with_cfg_mut(|c| c.scan_ui = Some(ScanUi::Full));
        } else if opt.is(b"--si") {
            with_cfg_mut(|c| c.si = true);
        } else if opt.is(b"--no-si") {
            with_cfg_mut(|c| c.si = false);
        } else if opt.is(b"-L") || opt.is(b"--follow-symlinks") {
            with_cfg_mut(|c| c.follow_symlinks = true);
        } else if opt.is(b"--no-follow-symlinks") {
            with_cfg_mut(|c| c.follow_symlinks = false);
        } else if opt.is(b"--exclude") {
            let mut arg = args.arg()?;
            if infile {
                arg = util::expanduser(&arg);
            }
            crate::exclude::add_pattern(&arg);
        } else if opt.is(b"-X") || opt.is(b"--exclude-from") {
            let mut arg = args.arg()?;
            if infile {
                arg = util::expanduser(&arg);
            }
            crate::exclude::read_exclude_file(&arg).map_err(|e| {
                format!(
                    "Error reading excludes from {}: {}.\n",
                    String::from_utf8_lossy(&arg),
                    util::error_string(&e)
                )
            })?;
        } else if opt.is(b"--exclude-caches") {
            with_cfg_mut(|c| c.exclude_caches = true);
        } else if opt.is(b"--include-caches") {
            with_cfg_mut(|c| c.exclude_caches = false);
        } else if opt.is(b"--exclude-kernfs") {
            with_cfg_mut(|c| c.exclude_kernfs = true);
        } else if opt.is(b"--include-kernfs") {
            with_cfg_mut(|c| c.exclude_kernfs = false);
        } else if opt.is(b"-c") || opt.is(b"--compress") {
            with_cfg_mut(|c| c.compress = true);
        } else if opt.is(b"--no-compress") {
            with_cfg_mut(|c| c.compress = false);
        } else if opt.is(b"--compress-level") {
            let val = args.arg()?;
            let num = parse_u64(&val)
                .and_then(|n| u8::try_from(n).ok())
                .filter(|&n| n > 0 && n <= 20)
                .ok_or_else(|| {
                    format!(
                        "Invalid number for --compress-level: {}.\n",
                        String::from_utf8_lossy(&val)
                    )
                })?;
            with_cfg_mut(|c| c.complevel = num as i32);
        } else if opt.is(b"--export-block-size") {
            let val = args.arg()?;
            let num = parse_u64(&val)
                .filter(|&n| n >= 4 && n <= 16_000)
                .ok_or_else(|| {
                    format!(
                        "Invalid number for --export-block-size: {}.\n",
                        String::from_utf8_lossy(&val)
                    )
                })?;
            with_cfg_mut(|c| c.export_block_size = Some(num as usize * 1024));
        } else if opt.is(b"--confirm-quit") {
            with_cfg_mut(|c| c.confirm_quit = true);
        } else if opt.is(b"--no-confirm-quit") {
            with_cfg_mut(|c| c.confirm_quit = false);
        } else if opt.is(b"--confirm-delete") {
            with_cfg_mut(|c| c.confirm_delete = true);
        } else if opt.is(b"--no-confirm-delete") {
            with_cfg_mut(|c| c.confirm_delete = false);
        } else if opt.is(b"--delete-command") {
            let val = args.arg()?;
            with_cfg_mut(|c| c.delete_command = val);
        } else if opt.is(b"--color") {
            let val = args.arg()?;
            if val == b"off" {
                with_cfg_mut(|c| c.ui_color = ColorScheme::Off);
            } else if val == b"dark" {
                with_cfg_mut(|c| c.ui_color = ColorScheme::Dark);
            } else if val == b"dark-bg" {
                with_cfg_mut(|c| c.ui_color = ColorScheme::DarkBg);
            } else {
                return Err(format!(
                    "Unknown --color option: {}.\n",
                    String::from_utf8_lossy(&val)
                ));
            }
        } else if opt.is(b"-t") || opt.is(b"--threads") {
            let val = args.arg()?;
            let n = parse_u64(&val)
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| {
                    format!(
                        "Invalid number of --threads: {}.\n",
                        String::from_utf8_lossy(&val)
                    )
                })?;
            with_cfg_mut(|c| c.threads = n as usize);
        } else {
            let _ = key;
            return Err("UnknownOption".to_string());
        }
        Ok(())
    })();
    match res {
        Ok(()) => Ok(true),
        Err(e) if e == "UnknownOption" => Ok(false),
        Err(e) => {
            if args.ignerror {
                Err(String::new())
            } else {
                Err(e)
            }
        }
    }
}

fn read_args_file(path: &[u8]) {
    let p = match std::path::PathBuf::from(std::ffi::OsString::from({
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(path.to_vec())
    })) {
        p => p,
    };
    let file = match std::fs::File::open(&p) {
        Ok(f) => f,
        Err(e) => {
            let code = e.raw_os_error();
            if code == Some(libc::ENOENT) || code == Some(libc::ENOTDIR) {
                return;
            }
            crate::ui::die(&format!(
                "Error opening {}: {}\nRun with --ignore-config to skip reading config files.\n",
                String::from_utf8_lossy(path),
                util::error_string(&e)
            ));
        }
    };
    use std::io::BufRead;
    let reader = std::io::BufReader::new(file);
    for line in reader.split(b'\n') {
        let line = match line {
            Ok(l) => l,
            Err(e) => crate::ui::die(&format!(
                "Error reading from {}: {}\nRun with --ignore-config to skip reading config files.\n",
                String::from_utf8_lossy(path),
                util::error_string(&e)
            )),
        };
        let mut line = line.as_slice();
        // trim ascii whitespace
        while let Some((&first, rest)) = line.split_first() {
            if first.is_ascii_whitespace() {
                line = rest;
            } else {
                break;
            }
        }
        while let Some((&last, rest)) = line.split_last() {
            if last.is_ascii_whitespace() {
                line = rest;
            } else {
                break;
            }
        }
        let mut ignerror = false;
        if line.first() == Some(&b'@') {
            ignerror = true;
            line = &line[1..];
        }
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let mut arglist: Vec<Vec<u8>> = Vec::new();
        let split = line
            .iter()
            .position(|&b| b == b' ' || b == b'\t' || b == b'=');
        if let Some(i) = split {
            arglist.push(line[..i].to_vec());
            let mut rest = &line[i + 1..];
            while let Some((&first, r)) = rest.split_first() {
                if first.is_ascii_whitespace() {
                    rest = r;
                } else {
                    break;
                }
            }
            arglist.push(rest.to_vec());
        } else {
            arglist.push(line.to_vec());
        }
        let mut args = ArgParser::new(arglist);
        args.ignerror = ignerror;
        loop {
            match args.next() {
                Ok(Some(opt)) => match arg_config(&mut args, &opt, true) {
                    Ok(true) => {}
                    Ok(false) => {
                        if ignerror {
                            break;
                        }
                        crate::ui::die(&format!(
                                "Unrecognized option in config file '{}': {}.\nRun with --ignore-config to skip reading config files.\n",
                                String::from_utf8_lossy(path),
                                String::from_utf8_lossy(&opt.val)
                            ));
                    }
                    Err(e) => {
                        if ignerror {
                            break;
                        }
                        if e.is_empty() {
                            crate::ui::die("Error parsing config file.\nRun with --ignore-config to skip reading config files.\n");
                        } else {
                            crate::ui::die(&e);
                        }
                    }
                },
                Ok(None) => break,
                Err(e) => {
                    if ignerror {
                        break;
                    }
                    crate::ui::die(&if e.is_empty() {
                        "Error parsing config file.\nRun with --ignore-config to skip reading config files.\n".to_string()
                    } else {
                        e
                    });
                }
            }
        }
    }
}

fn os_args() -> Vec<Vec<u8>> {
    use std::os::unix::ffi::OsStringExt;
    std::env::args_os().map(|a| a.into_vec()).collect()
}

pub fn parse_args() -> Cli {
    let all = os_args();
    let load_conf = !all.iter().any(|a| a == b"--ignore-config");
    if load_conf {
        read_args_file(b"/etc/ncdu.conf");
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            use std::os::unix::ffi::OsStrExt;
            let mut p = xdg.as_bytes().to_vec();
            p.extend_from_slice(b"/ncdu/config");
            read_args_file(&p);
        } else if let Some(home) = std::env::var_os("HOME") {
            use std::os::unix::ffi::OsStrExt;
            let mut p = home.as_bytes().to_vec();
            p.extend_from_slice(b"/.config/ncdu/config");
            read_args_file(&p);
        }
    }

    let mut scan_dir: Option<Vec<u8>> = None;
    let mut import_file: Option<Vec<u8>> = None;
    let mut export_json: Option<Vec<u8>> = None;
    let mut export_bin: Option<Vec<u8>> = None;
    let mut quit_after_scan = false;

    let mut args = ArgParser::new(all);
    let _ = args.next(); // program name
    loop {
        match args.next() {
            Ok(Some(opt)) => {
                if !opt.opt {
                    if scan_dir.is_some() {
                        crate::ui::die("Multiple directories given, see fastdu -h for help.\n");
                    }
                    scan_dir = Some(opt.val);
                    continue;
                }
                if opt.is(b"-h") || opt.is(b"-?") || opt.is(b"--help") {
                    help();
                } else if opt.is(b"-v") || opt.is(b"-V") || opt.is(b"--version") {
                    version();
                } else if opt.is(b"-o") {
                    if export_json.is_some() || export_bin.is_some() {
                        crate::ui::die("The -o flag can only be given once.\n");
                    }
                    export_json = Some(args.arg().unwrap_or_else(|e| crate::ui::die(&e)));
                } else if opt.is(b"-O") {
                    if export_json.is_some() || export_bin.is_some() {
                        crate::ui::die("The -O flag can only be given once.\n");
                    }
                    export_bin = Some(args.arg().unwrap_or_else(|e| crate::ui::die(&e)));
                } else if opt.is(b"-f") {
                    if import_file.is_some() {
                        crate::ui::die("The -f flag can only be given once.\n");
                    }
                    import_file = Some(args.arg().unwrap_or_else(|e| crate::ui::die(&e)));
                } else if opt.is(b"--ignore-config") {
                } else if opt.is(b"--quit-after-scan") {
                    quit_after_scan = true;
                } else {
                    match arg_config(&mut args, &opt, false) {
                        Ok(true) => {}
                        Ok(false) => crate::ui::die(&format!(
                            "Unrecognized option '{}'.\n",
                            String::from_utf8_lossy(&opt.val)
                        )),
                        Err(e) => {
                            if !e.is_empty() {
                                crate::ui::die(&e);
                            } else {
                                crate::ui::die(&format!(
                                    "Unrecognized option '{}'.\n",
                                    String::from_utf8_lossy(&opt.val)
                                ));
                            }
                        }
                    }
                }
            }
            Ok(None) => break,
            Err(e) => crate::ui::die(&e),
        }
    }
    if with_cfg(|c| c.threads) == 0 {
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        with_cfg_mut(|c| c.threads = n);
    }
    if cfg!(not(target_os = "linux")) && with_cfg(|c| c.exclude_kernfs) {
        crate::ui::die("The --exclude-kernfs flag is currently only supported on Linux.\n");
    }
    Cli {
        scan_dir,
        import_file,
        export_json,
        export_bin,
        quit_after_scan,
    }
}

pub fn version() -> ! {
    print!("{} {}\n", PROGRAM_NAME, PROGRAM_VERSION);
    std::process::exit(0);
}

pub fn help() -> ! {
    print!(
        "{}",
        r#"fastdu <options> <directory>

Mode selection:
  -h, --help                 This help message
  -v, -V, --version          Print version
  -f FILE                    Import scanned directory from FILE
  -o FILE                    Export scanned directory to FILE in JSON format
  -O FILE                    Export scanned directory to FILE in binary format
  -e, --extended             Enable extended information
  --ignore-config            Don't load config files

Scan options:
  -x, --one-file-system      Stay on the same filesystem
  --exclude PATTERN          Exclude files that match PATTERN
  -X, --exclude-from FILE    Exclude files that match any pattern in FILE
  --exclude-caches           Exclude directories containing CACHEDIR.TAG
  -L, --follow-symlinks      Follow symbolic links (excluding directories)
  --exclude-kernfs           Exclude Linux pseudo filesystems (procfs,sysfs,cgroup,...)
  -t NUM                     Scan with NUM threads

Export options:
  -c, --compress             Use Zstandard compression with `-o`
  --compress-level NUM       Set compression level
  --export-block-size KIB    Set export block size with `-O`

Interface options:
  -0, -1, -2                 UI to use when scanning (0=none,2=full ncurses)
  -q, --slow-ui-updates      "Quiet" mode, refresh interval 2 seconds
  --enable-shell             Enable/disable shell spawning feature
  --enable-delete            Enable/disable file deletion feature
  --enable-refresh           Enable/disable directory refresh feature
  -r                         Read only (--disable-delete)
  -rr                        Read only++ (--disable-delete & --disable-shell)
  --si                       Use base 10 (SI) prefixes instead of base 2
  --apparent-size            Show apparent size instead of disk usage by default
  --hide-hidden              Hide "hidden" or excluded files by default
  --show-itemcount           Show item count column by default
  --show-mtime               Show mtime column by default (requires `-e`)
  --show-graph               Show graph column by default
  --show-percent             Show percent column by default
  --graph-style STYLE        hash / half-block / eighth-block
  --shared-column            off / shared / unique
  --sort COLUMN-(asc/desc)   disk-usage / name / apparent-size / itemcount / mtime
  --enable-natsort           Use natural order when sorting by name
  --group-directories-first  Sort directories before files
  --confirm-quit             Ask confirmation before quitting fastdu
  --no-confirm-delete        Don't ask confirmation before deletion
  --delete-command CMD       Command to run for file deletion
  --color SCHEME             off / dark / dark-bg

More information: https://github.com/JPDeerenberg/fastdu
"#
    );
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arg_parser_test() {
        let raw: [&[u8]; 12] = [
            b"a",
            b"-abcd=e",
            b"--opt1=arg1",
            b"--opt2",
            b"arg2",
            b"-x",
            b"foo",
            b"",
            b"--",
            b"--arg",
            b"",
            b"-",
        ];
        let lst: Vec<Vec<u8>> = raw.into_iter().map(|s| s.to_vec()).collect();
        let mut p = ArgParser::new(lst);
        let mut o = p.next().unwrap().unwrap();
        assert!(!o.opt);
        assert_eq!(o.val, b"a");
        o = p.next().unwrap().unwrap();
        assert!(o.is(b"-a"));
        o = p.next().unwrap().unwrap();
        assert!(o.is(b"-b"));
        assert_eq!(p.arg().unwrap(), b"cd=e");
        o = p.next().unwrap().unwrap();
        assert!(o.is(b"--opt1"));
        assert_eq!(p.arg().unwrap(), b"arg1");
        o = p.next().unwrap().unwrap();
        assert!(o.is(b"--opt2"));
        assert_eq!(p.arg().unwrap(), b"arg2");
        o = p.next().unwrap().unwrap();
        assert!(o.is(b"-x"));
        assert_eq!(p.arg().unwrap(), b"foo");
        o = p.next().unwrap().unwrap();
        assert!(!o.opt && o.val.is_empty());
        o = p.next().unwrap().unwrap();
        assert!(!o.opt && o.val == b"--arg");
        o = p.next().unwrap().unwrap();
        assert!(!o.opt && o.val.is_empty());
        o = p.next().unwrap().unwrap();
        assert!(!o.opt && o.val == b"-");
        assert!(p.next().unwrap().is_none());
    }
}
