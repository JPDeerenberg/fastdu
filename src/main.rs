// SPDX-License-Identifier: MIT
// ncdu 2.9.2 Rust port - entry point and event loop.

mod binfmt;
mod browser;
mod config;
mod delete;
mod exclude;
mod json;
mod model;
mod scan;
mod ui;
mod util;

use std::cell::Cell;
use std::io::{IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::ScanUi;
use crate::model::DirSlot;
use crate::util::FmtSize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Scan,
    Browse,
    Refresh,
    Shell,
    Delete,
}

static STATE: AtomicU8 = AtomicU8::new(State::Scan as u8);

pub fn state() -> State {
    match STATE.load(Ordering::Relaxed) {
        0 => State::Scan,
        1 => State::Browse,
        2 => State::Refresh,
        3 => State::Shell,
        _ => State::Delete,
    }
}

pub fn set_state(s: State) {
    STATE.store(s as u8, Ordering::Relaxed);
}

static NEED_CONFIRM_QUIT: AtomicBool = AtomicBool::new(false);

thread_local! {
    static LAST_DRAW: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn handle_event(block: bool, force_draw: bool) {
    let delay = config::with_cfg(|c| Duration::from_nanos(c.update_delay));
    let due = block
        || force_draw
        || LAST_DRAW.with(|t| match t.get() {
            Some(prev) => prev.elapsed() >= delay,
            None => true,
        });
    if due {
        if ui::inited() {
            ui::clear_screen();
        }
        match state() {
            State::Scan | State::Refresh => draw_scan(),
            State::Browse => browser::draw(),
            State::Delete => delete::draw(),
            State::Shell => {}
        }
        if ui::inited() {
            ui::refresh_screen();
        }
        LAST_DRAW.with(|t| t.set(Some(Instant::now())));
    }
    if !ui::inited() {
        debug_assert!(!block);
        return;
    }
    let mut firstblock = block;
    loop {
        let ch = ui::getch(firstblock);
        if ch == 0 {
            return;
        }
        if ch == -1 {
            handle_event(firstblock, true);
            return;
        }
        match state() {
            State::Scan | State::Refresh => scan_key_input(ch),
            State::Browse => browser::key_input(ch),
            State::Delete => delete::key_input(ch),
            State::Shell => {}
        }
        firstblock = false;
    }
}

fn scan_key_input(ch: i32) {
    match scan::state() {
        scan::ScanState::Err => {
            if state() == State::Refresh {
                set_state(State::Browse);
            }
        }
        scan::ScanState::Done => {}
        scan::ScanState::Running => match ch {
            c if c == b'q' as i32 => {
                if config::with_cfg(|c| c.confirm_quit) {
                    NEED_CONFIRM_QUIT.store(
                        !NEED_CONFIRM_QUIT.load(Ordering::Relaxed),
                        Ordering::Relaxed,
                    );
                } else {
                    ui::quit();
                }
            }
            c if c == b'y' as i32 || c == b'Y' as i32 => {
                if NEED_CONFIRM_QUIT.load(Ordering::Relaxed) {
                    ui::quit();
                }
            }
            _ => NEED_CONFIRM_QUIT.store(false, Ordering::Relaxed),
        },
    }
}

thread_local! {
    static CONSOLE_LINES: Cell<usize> = const { Cell::new(0) };
    static CONSOLE_ANSI: Cell<Option<bool>> = const { Cell::new(None) };
}

fn draw_console() {
    let ansi = CONSOLE_ANSI.with(|a| {
        if let Some(v) = a.get() {
            v
        } else {
            let is_tty = unsafe { libc::isatty(2) } != 0;
            let term_ok = std::env::var("TERM").map(|t| t != "dumb").unwrap_or(false);
            let v = is_tty && term_ok;
            a.set(Some(v));
            v
        }
    });
    let mut out: Vec<u8> = Vec::new();
    let mut lines = CONSOLE_LINES.with(|l| l.get());
    if ansi {
        while lines > 0 {
            out.extend_from_slice(b"\x1b[1F\x1b[2K");
            lines -= 1;
        }
    }
    let st = scan::state();
    if st == scan::ScanState::Running {
        let (bytes, files, paths, err) = scan::progress_snapshot();
        let r = FmtSize::fmt(bytes, config::with_cfg(|c| c.si));
        let mut line = Vec::new();
        line.extend_from_slice(format!("{} files / ", files).as_bytes());
        line.extend_from_slice(&r.num);
        line.extend_from_slice(r.unit);
        line.push(b'\n');
        out.extend_from_slice(&line);
        lines += 1;
        for (i, p) in paths.iter().enumerate() {
            let text = match p {
                Some(path) => ui::to_utf8_display(path),
                None => b"(waiting)".to_vec(),
            };
            let maxw = 73;
            let s = if text.len() > maxw {
                util::shorten(&text, maxw as u32, &mut Vec::new()).into_owned()
            } else {
                text
            };
            out.extend_from_slice(format!("  #{}: ", i + 1).as_bytes());
            out.extend_from_slice(&s);
            out.push(b'\n');
            lines += 1;
        }
        let _ = err;
    }
    let _ = std::io::stderr().write_all(&out);
    let _ = std::io::stderr().flush();
    CONSOLE_LINES.with(|l| l.set(lines));
}

fn draw_progress() {
    let (bytes, files, paths, err) = scan::progress_snapshot();
    let width = ui::cols().saturating_sub(5);
    let rows = ui::rows();
    let numthreads = (paths.len() as u32)
        .min(rows.saturating_sub(10).max(1))
        .max(1);
    let bxi = ui::Boxed::create(8 + numthreads, width, b"Scanning...");
    bxi.mv(2, 2);
    ui::addstr(b"Total items: ");
    ui::addnum(ui::Bg::Default, files);
    if width > 48 {
        bxi.mv(2, 30);
        ui::addstr(b"size: ");
        ui::addsize(ui::Bg::Default, bytes);
    }
    for i in 0..numthreads {
        bxi.mv(3 + i, 4);
        let text = paths
            .get(i as usize)
            .and_then(|p| p.as_ref().map(|x| ui::to_utf8_display(x)))
            .unwrap_or_else(|| b"(waiting)".to_vec());
        let s = ui::shorten_ui(&text, width.saturating_sub(6));
        ui::addstr(&s);
    }
    if let Some(e) = err {
        let e = ui::to_utf8_display(&e);
        bxi.mv(4 + numthreads, 2);
        ui::style(ui::Style::Bold);
        ui::addstr(b"Warning: ");
        ui::style(ui::Style::Default);
        ui::addstr(b"error scanning ");
        let s = ui::shorten_ui(&e, width.saturating_sub(28));
        ui::addstr(&s);
        bxi.mv(5 + numthreads, 3);
        ui::addstr(b"some directory sizes may not be correct.");
    }
    if NEED_CONFIRM_QUIT.load(Ordering::Relaxed) {
        bxi.mv(6 + numthreads, width.saturating_sub(20));
        ui::addstr(b"Press ");
        ui::style(ui::Style::Key);
        ui::addch(b'y' as u32);
        ui::style(ui::Style::Default);
        ui::addstr(b" to confirm");
    } else {
        bxi.mv(6 + numthreads, width.saturating_sub(18));
        ui::addstr(b"Press ");
        ui::style(ui::Style::Key);
        ui::addch(b'q' as u32);
        ui::style(ui::Style::Default);
        ui::addstr(b" to abort");
    }
    let upd = config::with_cfg(|c| c.update_delay);
    if upd < 1_000_000_000 && width > 40 {
        thread_local! {
            static ANIM: Cell<usize> = const { Cell::new(0) };
        }
        let txt = b"Scanning...";
        ANIM.with(|a| {
            let mut pos = a.get();
            pos += 1;
            if pos >= txt.len() * 2 {
                pos = 0;
            }
            a.set(pos);
            bxi.mv(6 + numthreads, 2);
            if pos < txt.len() {
                for c in &txt[..pos + 1] {
                    ui::addch(*c as u32);
                }
            } else {
                let mut i = txt.len() - 1;
                while i > pos - txt.len() {
                    bxi.mv(6 + numthreads, 2 + i as u32);
                    ui::addch(txt[i] as u32);
                    i -= 1;
                }
            }
        });
    }
}

fn draw_scan_error() {
    let width = ui::cols().saturating_sub(5);
    let bxi = ui::Boxed::create(6, width, b"Scan error");
    bxi.mv(2, 2);
    ui::addstr(b"Unable to open directory:");
    let err = scan::PROGRESS
        .last_error
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_default();
    let e = ui::to_utf8_display(&err);
    bxi.mv(3, 4);
    let s = ui::shorten_ui(&e, width.saturating_sub(10));
    ui::addstr(&s);
    bxi.mv(4, width.saturating_sub(27));
    ui::addstr(b"Press any key to continue");
}

fn draw_scan() {
    let mode = config::with_cfg(|c| c.scan_ui);
    match mode {
        Some(ScanUi::None) | None => {}
        Some(ScanUi::Line) => draw_console(),
        Some(ScanUi::Full) => {
            ui::init();
            match scan::state() {
                scan::ScanState::Done => {}
                scan::ScanState::Err => draw_scan_error(),
                scan::ScanState::Running => draw_progress(),
            }
        }
    }
}

enum Output {
    File(std::fs::File),
    Stdout(std::io::Stdout),
}

impl Output {
    fn writer(&mut self) -> &mut dyn Write {
        match self {
            Output::File(f) => f,
            Output::Stdout(s) => s,
        }
    }
}

fn open_output(path: &[u8]) -> Output {
    if path == b"-" {
        Output::Stdout(std::io::stdout())
    } else {
        use std::os::unix::ffi::OsStringExt;
        let p = std::path::PathBuf::from(std::ffi::OsString::from_vec(path.to_vec()));
        match std::fs::File::create(p) {
            Ok(f) => Output::File(f),
            Err(e) => ui::die(&format!(
                "Error opening export file: {}.\n",
                util::error_string(&e)
            )),
        }
    }
}

fn import_from_file(path: &[u8]) -> Result<(Arc<DirSlot>, bool), String> {
    let mut head = [0u8; 8];
    let rest: Box<dyn Read>;
    if path == b"-" {
        let mut stdin = std::io::stdin();
        let mut got = 0;
        while got < 8 {
            match stdin.read(&mut head[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(util::error_string(&e)),
            }
        }
        if got != 8 {
            return Err("Unexpected end of file".to_string());
        }
        rest = Box::new(std::io::stdin());
    } else {
        use std::os::unix::ffi::OsStringExt;
        let p = std::path::PathBuf::from(std::ffi::OsString::from_vec(path.to_vec()));
        let mut f = match std::fs::File::open(p) {
            Ok(f) => f,
            Err(e) => return Err(util::error_string(&e)),
        };
        let mut got = 0;
        while got < 8 {
            match f.read(&mut head[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(util::error_string(&e)),
            }
        }
        if got != 8 {
            return Err("Unexpected end of file".to_string());
        }
        rest = Box::new(f);
    }
    let extended = config::with_cfg(|c| c.extended);
    if &head == binfmt::SIGNATURE {
        let root = binfmt::import(&head, rest, extended)?;
        model::recalculate_stats(&root);
        Ok((root, true))
    } else {
        let root = json::import(&head, rest, extended)?;
        model::recalculate_stats(&root);
        Ok((root, false))
    }
}

struct UiGuard;
impl Drop for UiGuard {
    fn drop(&mut self) {
        ui::deinit();
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        ui::deinit();
        eprintln!("{}", info);
    }));
    let _ui_guard = UiGuard;
    config::init_locale();
    let cli = config::parse_args();

    let stdout_tty = std::io::stdout().is_terminal();
    let stdin_tty = std::io::stdin().is_terminal();
    config::with_cfg_mut(|c| {
        if c.scan_ui.is_none() {
            c.scan_ui = if cli.export_json.is_some() || cli.export_bin.is_some() {
                let f = cli
                    .export_json
                    .as_deref()
                    .or(cli.export_bin.as_deref())
                    .unwrap();
                if !stdout_tty || f == b"-" {
                    Some(ScanUi::None)
                } else {
                    Some(ScanUi::Line)
                }
            } else {
                Some(ScanUi::Full)
            };
        }
        c.nc_tty = !stdin_tty
            || cli
                .export_json
                .as_deref()
                .or(cli.export_bin.as_deref())
                .map(|f| f == b"-")
                .unwrap_or(false);
    });

    if !stdin_tty
        && cli.import_file.is_none()
        && cli.export_json.is_none()
        && cli.export_bin.is_none()
        && !cli.quit_after_scan
    {
        ui::die("Standard input is not a TTY. Did you mean to import a file using '-f -'?\n");
    }

    // Open export files before scanning, like the original implementation.
    let mut export_json: Option<Output> = cli.export_json.as_deref().map(open_output);
    let mut export_bin: Option<Output> = cli.export_bin.as_deref().map(open_output);

    let root: Arc<DirSlot>;
    if let Some(f) = &cli.import_file {
        match import_from_file(f) {
            Ok((r, binary)) => {
                root = r;
                config::with_cfg_mut(|c| {
                    c.imported = true;
                    c.binreader = binary;
                });
            }
            Err(e) => ui::die(&format!(
                "Error reading file '{}': {}.\n",
                String::from_utf8_lossy(f),
                e
            )),
        }
    } else {
        let raw = cli.scan_dir.clone().unwrap_or_else(|| b".".to_vec());
        let path = scan::realpath_bytes(&raw);
        match scan::scan(&path) {
            Ok(r) => root = r,
            Err(e) => ui::die(&format!(
                "Error opening directory: {}.\n",
                util::error_string(&e)
            )),
        }
    }

    if cli.quit_after_scan || export_json.is_some() || export_bin.is_some() {
        let (compress, level, extended, block_size) =
            config::with_cfg(|c| (c.compress, c.complevel, c.extended, c.export_block_size));
        if let Some(out) = export_json.as_mut() {
            if let Err(e) = json::export(&root, out.writer(), compress, level, extended) {
                ui::die(&format!(
                    "Error writing to file: {}.\n",
                    util::error_string(&e)
                ));
            }
            let _ = out.writer().flush();
        }
        if let Some(out) = export_bin.as_mut() {
            if let Err(e) = binfmt::export(&root, out.writer(), level, block_size) {
                ui::die(&format!(
                    "Error writing to file: {}.\n",
                    util::error_string(&e)
                ));
            }
            let _ = out.writer().flush();
        }
        return;
    }

    config::with_cfg_mut(|c| {
        if c.can_shell.is_none() {
            c.can_shell = Some(!c.imported);
        }
        if c.can_delete.is_none() {
            c.can_delete = Some(!c.imported);
        }
        if c.can_refresh.is_none() {
            c.can_refresh = Some(!c.imported);
        }
        c.scan_ui = Some(ScanUi::Full);
    });
    ui::init();
    set_state(State::Browse);
    browser::init_root(root);
    NEED_CONFIRM_QUIT.store(false, Ordering::Relaxed);

    loop {
        match state() {
            State::Refresh => {
                NEED_CONFIRM_QUIT.store(false, Ordering::Relaxed);
                let full_path = browser::current_path();
                let res = scan::scan(&full_path);
                match res {
                    Ok(new_root) => {
                        browser::replace_current(new_root);
                        let root = browser::root_slot();
                        model::recalculate_stats(&root);
                        set_state(State::Browse);
                        browser::load_dir(0);
                    }
                    Err(_) => {
                        scan::set_last_error(full_path);
                        scan::set_state(scan::ScanState::Err);
                        while state() == State::Refresh {
                            handle_event(true, true);
                        }
                        set_state(State::Browse);
                        browser::load_dir(0);
                    }
                }
            }
            State::Shell => {
                let cwd = browser::current_path();
                ui::run_shell(&cwd);
                set_state(State::Browse);
            }
            State::Delete => {
                let next = delete::run();
                set_state(State::Browse);
                browser::load_dir(next.unwrap_or(0));
            }
            _ => handle_event(true, false),
        }
    }
}
