// SPDX-License-Identifier: MIT
// ncurses FFI wrapper and TUI helpers, ported from ui.zig.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::config;
use crate::config::ColorScheme;
use crate::util;

pub const A_BOLD: u32 = 1 << 21;
pub const A_REVERSE: u32 = 1 << 18;
const COLOR_PAIR_SHIFT: u32 = 8;

pub const COLOR_BLACK: i16 = 0;
pub const COLOR_RED: i16 = 1;
pub const COLOR_GREEN: i16 = 2;
pub const COLOR_YELLOW: i16 = 3;
pub const COLOR_BLUE: i16 = 4;
pub const COLOR_MAGENTA: i16 = 5;
pub const COLOR_CYAN: i16 = 6;
pub const COLOR_WHITE: i16 = 7;

pub const KEY_DOWN: i32 = 0o402;
pub const KEY_UP: i32 = 0o403;
pub const KEY_LEFT: i32 = 0o404;
pub const KEY_RIGHT: i32 = 0o405;
pub const KEY_HOME: i32 = 0o406;
pub const KEY_BACKSPACE: i32 = 0o407;
pub const KEY_NPAGE: i32 = 0o522;
pub const KEY_PPAGE: i32 = 0o523;
pub const KEY_LL: i32 = 0o533;
pub const KEY_END: i32 = 0o550;
pub const KEY_RESIZE: i32 = 0o632;

type Chtype = u32;
type AttrT = u32;

#[repr(C)]
pub struct WINDOW {
    _private: [u8; 0],
}
#[repr(C)]
pub struct SCREEN {
    _private: [u8; 0],
}

#[link(name = "ncursesw")]
extern "C" {
    #[link_name = "initscr"]
    fn nc_initscr() -> *mut WINDOW;
    #[link_name = "newterm"]
    fn nc_newterm(
        ty: *const libc::c_char,
        outf: *mut libc::FILE,
        inf: *mut libc::FILE,
    ) -> *mut SCREEN;
    #[link_name = "set_term"]
    fn nc_set_term(s: *mut SCREEN) -> *mut SCREEN;
    #[link_name = "cbreak"]
    fn nc_cbreak() -> libc::c_int;
    #[link_name = "noecho"]
    fn nc_noecho() -> libc::c_int;
    #[link_name = "curs_set"]
    fn nc_curs_set(v: libc::c_int) -> libc::c_int;
    #[link_name = "keypad"]
    fn nc_keypad(w: *mut WINDOW, b: bool) -> libc::c_int;
    #[link_name = "start_color"]
    fn nc_start_color() -> libc::c_int;
    #[link_name = "use_default_colors"]
    fn nc_use_default_colors() -> libc::c_int;
    #[link_name = "init_pair"]
    fn nc_init_pair(pair: libc::c_short, fg: libc::c_short, bg: libc::c_short) -> libc::c_int;
    #[link_name = "bkgd"]
    fn nc_bkgd(ch: Chtype) -> libc::c_int;
    #[link_name = "attr_set"]
    fn nc_attr_set(attrs: AttrT, pair: libc::c_short, opts: *mut libc::c_void) -> libc::c_int;
    #[link_name = "erase"]
    fn nc_erase() -> libc::c_int;
    #[link_name = "refresh"]
    fn nc_refresh() -> libc::c_int;
    #[link_name = "endwin"]
    fn nc_endwin() -> libc::c_int;
    #[link_name = "move"]
    fn nc_move(y: libc::c_int, x: libc::c_int) -> libc::c_int;
    #[link_name = "addstr"]
    fn nc_addstr(s: *const libc::c_char) -> libc::c_int;
    #[link_name = "addch"]
    fn nc_addch(ch: Chtype) -> libc::c_int;
    #[link_name = "hline"]
    fn nc_hline(ch: Chtype, n: libc::c_int) -> libc::c_int;
    #[link_name = "getch"]
    fn nc_getch() -> libc::c_int;
    #[link_name = "nodelay"]
    fn nc_nodelay(w: *mut WINDOW, b: bool) -> libc::c_int;
    #[link_name = "getmaxx"]
    fn nc_getmaxx(w: *mut WINDOW) -> libc::c_int;
    #[link_name = "getmaxy"]
    fn nc_getmaxy(w: *mut WINDOW) -> libc::c_int;
}

#[link(name = "tinfo")]
extern "C" {
    static mut stdscr: *mut WINDOW;
    static mut acs_map: [Chtype; 128];
}

static INITED: AtomicBool = AtomicBool::new(false);
static ROWS: AtomicU32 = AtomicU32::new(0);
static COLS: AtomicU32 = AtomicU32::new(0);

pub fn inited() -> bool {
    INITED.load(Ordering::Relaxed)
}

pub fn rows() -> u32 {
    ROWS.load(Ordering::Relaxed)
}

pub fn cols() -> u32 {
    COLS.load(Ordering::Relaxed)
}

fn clear_scr() {
    use std::io::Write;
    let _ = std::io::stderr().write_all(b"\x1b[J");
    let _ = std::io::stderr().flush();
}

pub fn die(msg: &str) -> ! {
    deinit();
    eprint!("{}", msg);
    std::process::exit(1);
}

pub fn quit() -> ! {
    deinit();
    std::process::exit(0);
}

#[derive(Clone, Copy)]
struct StyleAttr {
    fg: i16,
    bg: i16,
    attr: u32,
}

#[derive(Clone, Copy)]
struct StyleDef {
    off: StyleAttr,
    dark: StyleAttr,
    darkbg: StyleAttr,
}

const fn sa(fg: i16, bg: i16, attr: u32) -> StyleAttr {
    StyleAttr { fg, bg, attr }
}

const STYLES: [StyleDef; 17] = [
    // default
    StyleDef {
        off: sa(-1, -1, 0),
        dark: sa(-1, -1, 0),
        darkbg: sa(COLOR_WHITE, COLOR_BLACK, 0),
    },
    // bold
    StyleDef {
        off: sa(-1, -1, A_BOLD),
        dark: sa(-1, -1, A_BOLD),
        darkbg: sa(COLOR_WHITE, COLOR_BLACK, A_BOLD),
    },
    // bold_hd
    StyleDef {
        off: sa(-1, -1, A_BOLD | A_REVERSE),
        dark: sa(COLOR_BLACK, COLOR_CYAN, A_BOLD),
        darkbg: sa(COLOR_BLACK, COLOR_CYAN, A_BOLD),
    },
    // box_title
    StyleDef {
        off: sa(-1, -1, A_BOLD),
        dark: sa(COLOR_BLUE, -1, A_BOLD),
        darkbg: sa(COLOR_BLUE, COLOR_BLACK, A_BOLD),
    },
    // hd
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_BLACK, COLOR_CYAN, 0),
        darkbg: sa(COLOR_BLACK, COLOR_CYAN, 0),
    },
    // sel
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_WHITE, COLOR_GREEN, A_BOLD),
        darkbg: sa(COLOR_WHITE, COLOR_GREEN, A_BOLD),
    },
    // num
    StyleDef {
        off: sa(-1, -1, 0),
        dark: sa(COLOR_YELLOW, -1, A_BOLD),
        darkbg: sa(COLOR_YELLOW, COLOR_BLACK, A_BOLD),
    },
    // num_hd
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_YELLOW, COLOR_CYAN, A_BOLD),
        darkbg: sa(COLOR_YELLOW, COLOR_CYAN, A_BOLD),
    },
    // num_sel
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_YELLOW, COLOR_GREEN, A_BOLD),
        darkbg: sa(COLOR_YELLOW, COLOR_GREEN, A_BOLD),
    },
    // key
    StyleDef {
        off: sa(-1, -1, A_BOLD),
        dark: sa(COLOR_YELLOW, -1, A_BOLD),
        darkbg: sa(COLOR_YELLOW, COLOR_BLACK, A_BOLD),
    },
    // key_hd
    StyleDef {
        off: sa(-1, -1, A_BOLD | A_REVERSE),
        dark: sa(COLOR_YELLOW, COLOR_CYAN, A_BOLD),
        darkbg: sa(COLOR_YELLOW, COLOR_CYAN, A_BOLD),
    },
    // dir
    StyleDef {
        off: sa(-1, -1, 0),
        dark: sa(COLOR_BLUE, -1, A_BOLD),
        darkbg: sa(COLOR_BLUE, COLOR_BLACK, A_BOLD),
    },
    // dir_sel
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_BLUE, COLOR_GREEN, A_BOLD),
        darkbg: sa(COLOR_BLUE, COLOR_GREEN, A_BOLD),
    },
    // flag
    StyleDef {
        off: sa(-1, -1, 0),
        dark: sa(COLOR_RED, -1, 0),
        darkbg: sa(COLOR_RED, COLOR_BLACK, 0),
    },
    // flag_sel
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_RED, COLOR_GREEN, 0),
        darkbg: sa(COLOR_RED, COLOR_GREEN, 0),
    },
    // graph
    StyleDef {
        off: sa(-1, -1, 0),
        dark: sa(COLOR_MAGENTA, -1, 0),
        darkbg: sa(COLOR_MAGENTA, COLOR_BLACK, 0),
    },
    // graph_sel
    StyleDef {
        off: sa(-1, -1, A_REVERSE),
        dark: sa(COLOR_MAGENTA, COLOR_GREEN, 0),
        darkbg: sa(COLOR_MAGENTA, COLOR_GREEN, 0),
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Default = 0,
    Bold = 1,
    BoldHd = 2,
    BoxTitle = 3,
    Hd = 4,
    Sel = 5,
    Num = 6,
    NumHd = 7,
    NumSel = 8,
    Key = 9,
    KeyHd = 10,
    Dir = 11,
    DirSel = 12,
    Flag = 13,
    FlagSel = 14,
    Graph = 15,
    GraphSel = 16,
}

impl StyleDef {
    fn resolve(&self, scheme: ColorScheme) -> StyleAttr {
        match scheme {
            ColorScheme::Off => self.off,
            ColorScheme::Dark => self.dark,
            ColorScheme::DarkBg => self.darkbg,
        }
    }
}

fn update_size() {
    unsafe {
        let y = nc_getmaxy(stdscr);
        let x = nc_getmaxx(stdscr);
        if y > 0 {
            ROWS.store(y as u32, Ordering::Relaxed);
        }
        if x > 0 {
            COLS.store(x as u32, Ordering::Relaxed);
        }
    }
}

pub fn init() {
    if INITED.load(Ordering::Relaxed) {
        return;
    }
    clear_scr();
    let nc_tty = config::with_cfg(|c| c.nc_tty);
    unsafe {
        if nc_tty {
            let tty = libc::fopen(
                b"/dev/tty\0".as_ptr() as *const libc::c_char,
                b"r+\0".as_ptr() as *const libc::c_char,
            );
            if tty.is_null() {
                die("Error opening /dev/tty: No such file or directory.\n");
            }
            let term = nc_newterm(std::ptr::null(), tty, tty);
            if term.is_null() {
                die("Error initializing ncurses.\n");
            }
            nc_set_term(term);
        } else if nc_initscr().is_null() {
            die("Error initializing ncurses.\n");
        }
    }
    update_size();
    unsafe {
        nc_cbreak();
        nc_noecho();
        nc_curs_set(0);
        nc_keypad(stdscr, true);
        nc_start_color();
        nc_use_default_colors();
        let scheme = config::with_cfg(|c| c.ui_color);
        for (i, s) in STYLES.iter().enumerate() {
            let a = s.resolve(scheme);
            nc_init_pair((i + 1) as i16, a.fg, a.bg);
        }
        nc_bkgd((1u32) << COLOR_PAIR_SHIFT);
    }
    INITED.store(true, Ordering::Relaxed);
}

pub fn deinit() {
    if !INITED.load(Ordering::Relaxed) {
        clear_scr();
        return;
    }
    unsafe {
        nc_erase();
        nc_refresh();
        nc_endwin();
    }
    INITED.store(false, Ordering::Relaxed);
}

pub fn clear_screen() {
    if INITED.load(Ordering::Relaxed) {
        unsafe {
            nc_erase();
        }
    }
}

pub fn refresh_screen() {
    if INITED.load(Ordering::Relaxed) {
        unsafe {
            nc_refresh();
        }
    }
}

pub fn style(s: Style) {
    let scheme = config::with_cfg(|c| c.ui_color);
    let a = STYLES[s as usize].resolve(scheme);
    unsafe {
        nc_attr_set(a.attr, s as i16 + 1, std::ptr::null_mut());
    }
}

pub fn move_cursor(y: u32, x: u32) {
    unsafe {
        nc_move(y as libc::c_int, x as libc::c_int);
    }
}

thread_local! {
    static STR_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

pub fn addstr(s: &[u8]) {
    STR_BUF.with(|b| {
        let mut b = b.borrow_mut();
        b.clear();
        b.extend_from_slice(s);
        b.push(0);
        unsafe {
            nc_addstr(b.as_ptr() as *const libc::c_char);
        }
    });
}

pub fn addch(ch: u32) {
    unsafe {
        nc_addch(ch as Chtype);
    }
}

pub fn hline(ch: u32, len: u32) {
    unsafe {
        nc_hline(ch as Chtype, len as libc::c_int);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Bg {
    Default,
    Hd,
    Sel,
}

impl Bg {
    pub fn fg(self, s: Style) -> Style {
        match self {
            Bg::Default => s,
            Bg::Hd => match s {
                Style::Default => Style::Hd,
                Style::Key => Style::KeyHd,
                Style::Num => Style::NumHd,
                _ => Style::Hd,
            },
            Bg::Sel => match s {
                Style::Default => Style::Sel,
                Style::Num => Style::NumSel,
                Style::Dir => Style::DirSel,
                Style::Flag => Style::FlagSel,
                Style::Graph => Style::GraphSel,
                _ => Style::Sel,
            },
        }
    }
}

pub fn set_bg_fg(bg: Bg, s: Style) {
    style(bg.fg(s));
}

thread_local! {
    static NUM_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static SHORTEN_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static UTF8_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

pub fn addsize(bg: Bg, v: u64) {
    let si = config::with_cfg(|c| c.si);
    let r = util::FmtSize::fmt(v, si);
    set_bg_fg(bg, Style::Num);
    addstr(&r.num);
    set_bg_fg(bg, Style::Default);
    addstr(r.unit);
}

pub fn addnum(bg: Bg, v: u64) {
    let sep = config::with_cfg(|c| c.thousands_sep.clone());
    NUM_BUF.with(|buf| {
        let mut b = buf.borrow_mut();
        util::fmt_num_sep(v, &sep, &mut b);
        set_bg_fg(bg, Style::Num);
        addstr(&b);
        set_bg_fg(bg, Style::Default);
    });
}

pub fn addmode(mode: u32) {
    let fmt = mode & libc::S_IFMT as u32;
    let ch = if fmt == libc::S_IFDIR as u32 {
        'd'
    } else if fmt == libc::S_IFREG as u32 {
        '-'
    } else if fmt == libc::S_IFLNK as u32 {
        'l'
    } else if fmt == libc::S_IFIFO as u32 {
        'p'
    } else if fmt == libc::S_IFSOCK as u32 {
        's'
    } else if fmt == libc::S_IFCHR as u32 {
        'c'
    } else if fmt == libc::S_IFBLK as u32 {
        'b'
    } else {
        '?'
    };
    addch(ch as u32);
    let c = |bit: u32, yes: char, no: char| {
        addch(if mode & bit > 0 {
            yes as u32
        } else {
            no as u32
        });
    };
    c(0o400, 'r', '-');
    c(0o200, 'w', '-');
    addch(if mode & 0o4000 > 0 {
        's' as u32
    } else if mode & 0o100 > 0 {
        'x' as u32
    } else {
        '-' as u32
    });
    c(0o040, 'r', '-');
    c(0o020, 'w', '-');
    addch(if mode & 0o2000 > 0 {
        's' as u32
    } else if mode & 0o010 > 0 {
        'x' as u32
    } else {
        '-' as u32
    });
    c(0o004, 'r', '-');
    c(0o002, 'w', '-');
    addch(if mode & 0o1000 > 0 {
        if fmt == libc::S_IFDIR as u32 {
            't' as u32
        } else {
            'T' as u32
        }
    } else if mode & 0o001 > 0 {
        'x' as u32
    } else {
        '-' as u32
    });
}

pub fn addts(bg: Bg, ts: u64) {
    let t = ts.min(i64::MAX as u64) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let mut buf = [0u8; 32];
    let fmt = b"%Y-%m-%d %H:%M:%S %z\0";
    let len = unsafe {
        libc::localtime_r(&t, &mut tm);
        libc::strftime(
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            fmt.as_ptr() as *const libc::c_char,
            &tm,
        )
    };
    if len > 0 {
        set_bg_fg(bg, Style::Num);
        addstr(&buf[..len]);
    } else {
        set_bg_fg(bg, Style::Default);
        addstr(b"            invalid mtime");
    }
}

pub fn shorten_ui(inp: &[u8], max_width: u32) -> Vec<u8> {
    let owned: Option<Vec<u8>> = if util::is_valid_utf8_printable(inp) {
        None
    } else {
        let mut v = Vec::new();
        util::to_utf8_into(inp, &mut v);
        Some(v)
    };
    let s: &[u8] = owned.as_deref().unwrap_or(inp);
    let mut b = Vec::new();
    let r = util::shorten(s, max_width, &mut b);
    r.into_owned()
}

pub fn to_utf8_display(inp: &[u8]) -> Vec<u8> {
    if util::is_valid_utf8_printable(inp) {
        inp.to_vec()
    } else {
        let mut out = Vec::new();
        util::to_utf8_into(inp, &mut out);
        out
    }
}

pub struct Boxed {
    pub start_row: u32,
    pub start_col: u32,
}

impl Boxed {
    pub fn create(height: u32, width: u32, title: &[u8]) -> Boxed {
        let rows = rows();
        let cols = cols();
        let s = Boxed {
            start_row: (rows >> 1).saturating_sub(height >> 1),
            start_col: (cols >> 1).saturating_sub(width >> 1),
        };
        style(Style::Default);
        if width < 6 || height < 3 {
            return s;
        }
        unsafe {
            let ul = acs_map[b'l' as usize];
            let ll = acs_map[b'm' as usize];
            let ur = acs_map[b'k' as usize];
            let lr = acs_map[b'j' as usize];
            let hl = acs_map[b'q' as usize];
            let vl = acs_map[b'x' as usize];
            let mut i: u32 = 0;
            while i < height {
                s.mv(i, 0);
                addch(if i == 0 {
                    ul
                } else if i == height - 1 {
                    ll
                } else {
                    vl
                });
                nc_hline(
                    if i == 0 || i == height - 1 {
                        hl
                    } else {
                        b' ' as u32
                    },
                    (width - 2) as libc::c_int,
                );
                s.mv(i, width - 1);
                addch(if i == 0 {
                    ur
                } else if i == height - 1 {
                    lr
                } else {
                    vl
                });
                i += 1;
            }
            s.mv(0, 3);
            style(Style::BoxTitle);
            addch(b' ' as u32);
            addstr(title);
            addch(b' ' as u32);
            style(Style::Default);
        }
        s
    }

    pub fn mv(&self, row: u32, col: u32) {
        move_cursor(self.start_row + row, self.start_col + col);
    }

    pub fn tab(&self, col: u32, sel: bool, num: u8, label: &[u8]) {
        let bg = if sel { Bg::Hd } else { Bg::Default };
        self.mv(0, col);
        set_bg_fg(bg, Style::Key);
        addch((b'0' + num) as u32);
        set_bg_fg(bg, Style::Default);
        addch(b':' as u32);
        addstr(label);
        style(Style::Default);
    }
}

pub fn getch(block: bool) -> i32 {
    unsafe {
        nc_nodelay(stdscr, !block);
        for _ in 0..100 {
            let ch = nc_getch();
            if ch == KEY_RESIZE {
                update_size();
                return -1;
            }
            if ch == -1 {
                if !block {
                    return 0;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            return ch;
        }
    }
    die("Error reading keyboard input, assuming TTY has been lost.\n");
}

fn wait_input() {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
}

fn increment_level(cmd: &mut std::process::Command) {
    let cur = std::env::var("NCDU_LEVEL").ok();
    let next = match cur.as_deref() {
        None => "1".to_string(),
        Some("") => "1".to_string(),
        Some(s) => match s.as_bytes()[0] {
            b'0'..=b'8' => ((s.as_bytes()[0] + 1) as char).to_string(),
            b'9' => "9".to_string(),
            _ => "1".to_string(),
        },
    };
    cmd.env("NCDU_LEVEL", next);
}

pub fn run_command(cmd: &mut std::process::Command, reporterr: bool) {
    deinit();
    increment_level(cmd);
    let status = cmd.status();
    match status {
        Err(e) => {
            eprintln!(
                "Error running command: {}\n\nPress enter to continue.\n",
                util::error_string(&e)
            );
            wait_input();
        }
        Ok(st) => {
            if st.code().is_none() || (reporterr && st.code() != Some(0)) {
                use std::os::unix::process::ExitStatusExt;
                let (kind, v) = if let Some(code) = st.code() {
                    ("error", code)
                } else if let Some(sig) = st.signal() {
                    ("signal", sig)
                } else {
                    ("unknown", 0)
                };
                eprintln!(
                    "\nCommand returned with {} code {}.\nPress enter to continue.\n",
                    kind, v
                );
                wait_input();
            }
        }
    }
    init();
}

pub fn run_shell(cwd: &[u8]) {
    let shell = std::env::var_os("NCDU_SHELL")
        .or_else(|| std::env::var_os("SHELL"))
        .unwrap_or_else(|| std::ffi::OsString::from("/bin/sh"));
    let cwd_os = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(cwd.to_vec())
    };
    let mut cmd = std::process::Command::new(shell);
    cmd.current_dir(cwd_os);
    run_command(&mut cmd, false);
}
