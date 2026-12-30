// SPDX-License-Identifier: MIT
// Interactive directory browser, ported from browser.zig.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use crate::config;
use crate::config::{GraphStyle, SharedCol, SortCol, SortOrder};
use crate::delete;
use crate::model::{self, DirSlot, EType, EntryData, Ext, LinkInfo};
use crate::ui::{self, Bg, Boxed, Style};
use crate::util;

#[derive(Clone)]
struct RowItem {
    name: model::Name,
    kind: EType,
    is_dir: bool,
    blocks: u64,
    size: u64,
    items: u32,
    shared_blocks: u64,
    shared_size: u64,
    read_error: bool,
    suberr: bool,
    empty_dir: bool,
    ext: Option<Ext>,
    dir: Option<Arc<DirSlot>>,
    ino: u64,
    nlink: u32,
}

impl RowItem {
    fn is_directory(&self) -> bool {
        self.kind.is_directory()
    }
    fn has_ext(&self) -> bool {
        self.ext.is_some()
    }
}

#[derive(Clone, Copy, Default)]
struct View {
    top: usize,
    cursor_hash: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Overlay {
    Main,
    Quit,
    Help,
    Info,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelpTab {
    Keys,
    Flags,
    About,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InfoTab {
    Info,
    Links,
}

#[derive(Default)]
struct InfoState {
    tab: Option<InfoTab>,
    selected: Option<RowItem>,
    selected_parent: Option<Arc<DirSlot>>,
    links: Option<Vec<LinkInfo>>,
    links_top: usize,
    links_idx: usize,
}

struct Browser {
    parents: Vec<Arc<DirSlot>>,
    dir_path: Vec<u8>,
    rows: Vec<Option<RowItem>>,
    dir_max_blocks: u64,
    dir_max_size: u64,
    dir_has_shared: bool,
    cursor_idx: usize,
    view: View,
    opened_views: HashMap<u64, View>,
    overlay: Overlay,
    message: Option<Vec<Vec<u8>>>,
    help_tab: HelpTab,
    help_offset: u32,
    info: InfoState,
}

impl Browser {
    fn new() -> Self {
        Browser {
            parents: Vec::new(),
            dir_path: Vec::new(),
            rows: Vec::new(),
            dir_max_blocks: 1,
            dir_max_size: 1,
            dir_has_shared: false,
            cursor_idx: 0,
            view: View::default(),
            opened_views: HashMap::new(),
            overlay: Overlay::Main,
            message: None,
            help_tab: HelpTab::Keys,
            help_offset: 0,
            info: InfoState::default(),
        }
    }

    fn current(&self) -> Arc<DirSlot> {
        self.parents.last().unwrap().clone()
    }

    fn dir_hash(&self) -> u64 {
        util::name_hash(&self.dir_path)
    }

    fn save_view(&mut self) {
        let cursor_hash = if self.rows.is_empty() {
            0
        } else {
            self.rows
                .get(self.cursor_idx)
                .and_then(|r| r.as_ref())
                .map(|r| util::name_hash(&r.name))
                .unwrap_or(0)
        };
        self.view.cursor_hash = cursor_hash;
        let h = self.dir_hash();
        self.opened_views.insert(h, self.view);
    }

    fn load_view(&mut self, sel: u64) {
        let h = self.dir_hash();
        let v = self.opened_views.get(&h).copied().unwrap_or_default();
        self.cursor_idx = 0;
        for (i, e) in self.rows.iter().enumerate() {
            let eh = e.as_ref().map(|x| util::name_hash(&x.name)).unwrap_or(0);
            let matched = if sel != 0 {
                eh == sel
            } else {
                v.cursor_hash == eh
            };
            if matched {
                self.cursor_idx = i;
                break;
            }
        }
        self.view = v;
    }

    fn sort_dir(&mut self, next_sel: u64) {
        let start = if self.rows.first().map(|r| r.is_none()).unwrap_or(false) {
            1
        } else {
            0
        };
        let cfg = config::with_cfg(|c| c.clone());
        let slice = &mut self.rows[start..];
        slice.sort_by(|a, b| {
            let a = a.as_ref().unwrap();
            let b = b.as_ref().unwrap();
            if sort_less(a, b, &cfg) {
                Ordering::Less
            } else if sort_less(b, a, &cfg) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        });
        self.load_view(next_sel);
    }

    fn load_dir(&mut self, next_sel: u64) {
        self.rows.clear();
        self.dir_max_size = 1;
        self.dir_max_blocks = 1;
        self.dir_has_shared = false;
        let dir = self.current();
        let is_sub = self.parents.len() > 1;
        if is_sub {
            self.rows.push(None);
        }
        let show_hidden = config::with_cfg(|c| c.show_hidden);
        let mut new_rows: Vec<RowItem> = Vec::new();
        {
            let inner = dir.inner.lock().unwrap();
            for e in inner.entries.iter() {
                let (
                    kind,
                    blocks,
                    size,
                    items,
                    shared_blocks,
                    shared_size,
                    read_error,
                    suberr,
                    empty_dir,
                    ext,
                    dref,
                    ino,
                    nlink,
                ) = match &e.data {
                    EntryData::Dir(d) => {
                        let sn = d.snapshot();
                        (
                            EType::Dir,
                            sn.blocks,
                            sn.size,
                            sn.items,
                            sn.shared_blocks,
                            sn.shared_size,
                            sn.read_error,
                            sn.suberr,
                            sn.entry_count == 0,
                            sn.display_ext,
                            Some(d.clone()),
                            0,
                            0,
                        )
                    }
                    EntryData::Reg { blocks, size } => (
                        EType::Reg,
                        *blocks,
                        *size,
                        0,
                        0,
                        0,
                        false,
                        false,
                        false,
                        e.ext.as_ref().map(|x| (**x).clone()),
                        None,
                        0,
                        0,
                    ),
                    EntryData::NonReg { blocks, size } => (
                        EType::NonReg,
                        *blocks,
                        *size,
                        0,
                        0,
                        0,
                        false,
                        false,
                        false,
                        e.ext.as_ref().map(|x| (**x).clone()),
                        None,
                        0,
                        0,
                    ),
                    EntryData::Link {
                        blocks,
                        size,
                        ino,
                        nlink,
                    } => (
                        EType::Link,
                        *blocks,
                        *size,
                        0,
                        0,
                        0,
                        false,
                        false,
                        false,
                        e.ext.as_ref().map(|x| (**x).clone()),
                        None,
                        *ino,
                        *nlink,
                    ),
                    EntryData::Special(t) => {
                        (*t, 0, 0, 0, 0, 0, false, false, false, None, None, 0, 0)
                    }
                };
                if blocks > self.dir_max_blocks {
                    self.dir_max_blocks = blocks;
                }
                if size > self.dir_max_size {
                    self.dir_max_size = size;
                }
                let excluded = matches!(kind, EType::Pattern | EType::OtherFs | EType::Kernfs);
                let name = &e.name;
                let shown = show_hidden
                    || (!excluded
                        && !name.is_empty()
                        && name[0] != b'.'
                        && name[name.len() - 1] != b'~');
                if shown {
                    if kind == EType::Dir && (shared_blocks > 0 || shared_size > 0) {
                        self.dir_has_shared = true;
                    }
                    new_rows.push(RowItem {
                        name: e.name.clone(),
                        kind,
                        is_dir: kind == EType::Dir,
                        blocks,
                        size,
                        items,
                        shared_blocks,
                        shared_size,
                        read_error,
                        suberr,
                        empty_dir,
                        ext,
                        dir: dref,
                        ino,
                        nlink,
                    });
                }
            }
        }
        self.rows.extend(new_rows.into_iter().map(Some));
        self.sort_dir(next_sel);
    }

    fn enter_sub(&mut self, d: Arc<DirSlot>, name: &[u8]) {
        self.parents.push(d);
        if !self.dir_path.ends_with(b"/") {
            self.dir_path.push(b'/');
        }
        self.dir_path.extend_from_slice(name);
        self.load_dir(0);
    }

    fn enter_parent(&mut self) {
        if self.parents.len() <= 1 {
            return;
        }
        self.parents.pop();
        let mut p = self.dir_path.clone();
        while p.len() > 1 && p.last() == Some(&b'/') {
            p.pop();
        }
        if let Some(idx) = p.iter().rposition(|&c| c == b'/') {
            if idx == 0 {
                p.truncate(1);
            } else {
                p.truncate(idx);
            }
        }
        self.dir_path = p;
        self.load_dir(0);
    }

    fn navigate_to(&mut self, parent: Arc<DirSlot>, sel: u64) {
        let mut chain: Vec<Arc<DirSlot>> = Vec::new();
        let mut cur = parent;
        loop {
            chain.push(cur.clone());
            match cur.parent() {
                Some(p) => cur = p,
                None => break,
            }
        }
        chain.reverse();
        self.parents = chain;
        self.dir_path = self.parents.last().unwrap().path();
        self.load_dir(sel);
    }
}

static BROWSER: LazyLock<Mutex<Browser>> = LazyLock::new(|| Mutex::new(Browser::new()));

fn sort_int_lt(a: u64, b: u64, order: SortOrder) -> Option<bool> {
    if a == b {
        None
    } else if order == SortOrder::Asc {
        Some(a < b)
    } else {
        Some(a > b)
    }
}

fn sort_name_less(a: &RowItem, b: &RowItem, cfg: &config::Config) -> bool {
    let (an, bn) = if cfg.sort_order == SortOrder::Asc {
        (a, b)
    } else {
        (b, a)
    };
    if cfg.sort_natural {
        util::strnatcmp(&an.name, &bn.name) == Ordering::Less
    } else {
        an.name.as_ref() < bn.name.as_ref()
    }
}

fn sort_less(a: &RowItem, b: &RowItem, cfg: &config::Config) -> bool {
    if cfg.sort_dirsfirst && a.is_directory() != b.is_directory() {
        return a.is_directory();
    }
    match cfg.sort_col {
        SortCol::Name => {}
        SortCol::Blocks => {
            if let Some(r) = sort_int_lt(a.blocks, b.blocks, cfg.sort_order) {
                return r;
            }
            if let Some(r) = sort_int_lt(a.size, b.size, cfg.sort_order) {
                return r;
            }
        }
        SortCol::Size => {
            if let Some(r) = sort_int_lt(a.size, b.size, cfg.sort_order) {
                return r;
            }
            if let Some(r) = sort_int_lt(a.blocks, b.blocks, cfg.sort_order) {
                return r;
            }
        }
        SortCol::Items => {
            let ai = if a.is_dir { a.items as u64 } else { 0 };
            let bi = if b.is_dir { b.items as u64 } else { 0 };
            if let Some(r) = sort_int_lt(ai, bi, cfg.sort_order) {
                return r;
            }
            if let Some(r) = sort_int_lt(a.blocks, b.blocks, cfg.sort_order) {
                return r;
            }
            if let Some(r) = sort_int_lt(a.size, b.size, cfg.sort_order) {
                return r;
            }
        }
        SortCol::Mtime => {
            if !a.has_ext() || !b.has_ext() {
                return a.has_ext();
            }
            let am = a.ext.as_ref().map(|e| e.mtime).unwrap_or(0);
            let bm = b.ext.as_ref().map(|e| e.mtime).unwrap_or(0);
            if let Some(r) = sort_int_lt(am, bm, cfg.sort_order) {
                return r;
            }
        }
    }
    sort_name_less(a, b, cfg)
}

fn sort_toggle(col: SortCol, default_order: SortOrder, b: &mut Browser) {
    config::with_cfg_mut(|c| {
        if c.sort_col != col {
            c.sort_order = default_order;
        } else if c.sort_order == SortOrder::Asc {
            c.sort_order = SortOrder::Desc;
        } else {
            c.sort_order = SortOrder::Asc;
        }
        c.sort_col = col;
    });
    b.sort_dir(0);
}

fn row_flag(row: &RowItem) -> Option<char> {
    match row.kind {
        EType::Dir => {
            if row.read_error {
                Some('!')
            } else if row.suberr {
                Some('.')
            } else if row.empty_dir {
                Some('e')
            } else {
                None
            }
        }
        EType::Link => Some('H'),
        EType::Pattern => Some('<'),
        EType::OtherFs => Some('>'),
        EType::Kernfs => Some('^'),
        EType::NonReg => Some('@'),
        _ => None,
    }
}

struct RowDraw<'a> {
    row: u32,
    col: u32,
    bg: Bg,
    item: Option<&'a RowItem>,
    parent_ext: Option<Ext>,
    dir_max_blocks: u64,
    dir_max_size: u64,
    has_shared: bool,
    parent_blocks: u64,
    parent_size: u64,
    cols: u32,
}

impl<'a> RowDraw<'a> {
    fn draw(&mut self) {
        if self.bg == Bg::Sel {
            ui::set_bg_fg(self.bg, Style::Default);
            ui::move_cursor(self.row, 0);
            ui::hline(b' ' as u32, self.cols);
        }
        self.flag();
        self.size();
        self.graph();
        self.items();
        self.mtime();
        self.name();
    }

    fn flag(&mut self) {
        self.col += 2;
        let Some(item) = self.item else { return };
        let Some(ch) = row_flag(item) else { return };
        ui::move_cursor(self.row, self.col - 2);
        ui::set_bg_fg(self.bg, Style::Flag);
        ui::addch(ch as u32);
    }

    fn size(&mut self) {
        let (si, show_shared) = config::with_cfg(|c| (c.si, c.show_shared));
        let mut width: u32 = if si { 9 } else { 10 };
        if self.has_shared && show_shared != SharedCol::Off {
            width += 2 + width;
        }
        let start_col = self.col;
        self.col += width;
        let Some(item) = self.item else { return };
        let show_blocks = config::with_cfg(|c| c.show_blocks);
        let siz = if show_blocks {
            util::blocks_to_size(item.blocks)
        } else {
            item.size
        };
        let mut shr = if item.is_dir {
            if show_blocks {
                util::blocks_to_size(item.shared_blocks)
            } else {
                item.shared_size
            }
        } else {
            0
        };
        if show_shared == SharedCol::Unique {
            shr = siz.saturating_sub(shr);
        }
        ui::move_cursor(self.row, start_col);
        ui::addsize(self.bg, siz);
        if self.has_shared && shr > 0 && show_shared != SharedCol::Off {
            ui::set_bg_fg(self.bg, Style::Flag);
            ui::addstr(if show_shared == SharedCol::Unique {
                b" U "
            } else {
                b" S "
            });
            ui::addsize(self.bg, shr);
        }
    }

    fn graph(&mut self) {
        let (show_graph, show_percent) = config::with_cfg(|c| (c.show_graph, c.show_percent));
        if (!show_graph && !show_percent) || self.col + 20 > self.cols {
            return;
        }
        let bar_size = (self.cols / 7).max(10);
        let start_col = self.col;
        self.col += 3
            + if show_graph { bar_size } else { 0 }
            + if show_percent { 6 } else { 0 }
            + if show_graph && show_percent { 1 } else { 0 };
        let Some(item) = self.item else { return };
        ui::move_cursor(self.row, start_col);
        ui::set_bg_fg(self.bg, Style::Default);
        ui::addch(b'[' as u32);
        let show_blocks = config::with_cfg(|c| c.show_blocks);
        if show_percent {
            ui::set_bg_fg(self.bg, Style::Num);
            let mut num: u64 = if show_blocks { item.blocks } else { item.size };
            let mut denom: u64 = if show_blocks {
                self.parent_blocks
            } else {
                self.parent_size
            };
            if num > (1u64 << 54) {
                num >>= 10;
                denom >>= 10;
            }
            let v = ((num.saturating_mul(1000).saturating_add(denom / 2)) / denom.max(1)).min(1000);
            let s = util::fmt5dec(v);
            ui::addstr(&s);
            ui::set_bg_fg(self.bg, Style::Default);
            ui::addch(b'%' as u32);
        }
        if show_graph && show_percent {
            ui::addch(b' ' as u32);
        }
        if show_graph {
            let mut max = if show_blocks {
                self.dir_max_blocks
            } else {
                self.dir_max_size
            };
            let mut num = if show_blocks { item.blocks } else { item.size };
            if max < bar_size as u64 {
                max *= bar_size as u64;
                num *= bar_size as u64;
            }
            let perblock = (max / bar_size as u64).max(1);
            ui::set_bg_fg(self.bg, Style::Graph);
            let style = config::with_cfg(|c| c.graph_style);
            let chars_hash = [" ", " ", " ", " ", " ", " ", " ", " ", "#"];
            let chars_half = [" ", " ", " ", " ", "▌", "▌", "▌", "▌", "█"];
            let chars_eighth = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];
            let chars: &[&str; 9] = match style {
                GraphStyle::Hash => &chars_hash,
                GraphStyle::Half => &chars_half,
                GraphStyle::Eighth => &chars_eighth,
            };
            for _ in 0..bar_size {
                let frac = ((num.saturating_mul(8)) / perblock).min(8) as usize;
                ui::addstr(chars[frac].as_bytes());
                num = num.saturating_sub(perblock);
            }
        }
        ui::set_bg_fg(self.bg, Style::Default);
        ui::addch(b']' as u32);
    }

    fn items(&mut self) {
        let show_items = config::with_cfg(|c| c.show_items);
        if !show_items || self.col + 10 > self.cols {
            return;
        }
        let start_col = self.col;
        self.col += 7;
        let Some(item) = self.item else { return };
        if !item.is_dir {
            return;
        }
        let n = item.items;
        ui::move_cursor(self.row, start_col);
        ui::set_bg_fg(self.bg, Style::Num);
        if n < 1000 {
            ui::addstr(format!("  {:>4}", n).as_bytes());
        } else if n < 10_000 {
            ui::addch(b' ' as u32);
            ui::addnum(self.bg, n as u64);
        } else if n < 100_000 {
            ui::addnum(self.bg, n as u64);
        } else if n < 999_950 {
            let s = util::fmt5dec(((n as u64) + 50) / 100);
            ui::addstr(&s);
            ui::set_bg_fg(self.bg, Style::Default);
            ui::addch(b'k' as u32);
        } else if n < 999_950_000 {
            let s = util::fmt5dec(((n as u64) + 50_000) / 100_000);
            ui::addstr(&s);
            ui::set_bg_fg(self.bg, Style::Default);
            ui::addch(b'M' as u32);
        } else {
            ui::set_bg_fg(self.bg, Style::Default);
            ui::addstr(b"  > ");
            ui::set_bg_fg(self.bg, Style::Num);
            ui::addch(b'1' as u32);
            ui::set_bg_fg(self.bg, Style::Default);
            ui::addch(b'G' as u32);
        }
    }

    fn mtime(&mut self) {
        let show_mtime = config::with_cfg(|c| c.show_mtime);
        if !show_mtime || self.col + 37 > self.cols {
            return;
        }
        let start_col = self.col;
        self.col += 27;
        ui::move_cursor(self.row, start_col + 1);
        let ext = match self.item {
            Some(i) => i.ext.as_ref(),
            None => self.parent_ext.as_ref(),
        };
        if let Some(e) = ext {
            if e.hasmtime {
                ui::addts(self.bg, e.mtime);
                return;
            }
        }
        ui::addstr(b"                 no mtime");
    }

    fn name(&mut self) {
        let start_col = self.col;
        ui::move_cursor(self.row, start_col);
        if let Some(i) = self.item {
            if i.kind == EType::Dir {
                ui::set_bg_fg(self.bg, Style::Dir);
            } else {
                ui::set_bg_fg(self.bg, Style::Default);
            }
            ui::addch(if i.kind.is_directory() {
                b'/' as u32
            } else {
                b' ' as u32
            });
            let max_w = self.cols.saturating_sub(start_col).saturating_sub(1);
            let s = ui::shorten_ui(&i.name, max_w);
            ui::addstr(&s);
        } else {
            ui::set_bg_fg(self.bg, Style::Dir);
            ui::addstr(b"/..");
        }
    }
}

const HELP_KEYS: [&str; 40] = [
    "up, k",
    "Move cursor up",
    "down, j",
    "Move cursor down",
    "right/enter",
    "Open selected directory",
    "left, <, h",
    "Open parent directory",
    "n",
    "Sort by name (ascending/descending)",
    "s",
    "Sort by size (ascending/descending)",
    "C",
    "Sort by items (ascending/descending)",
    "M",
    "Sort by mtime (-e flag)",
    "d",
    "Delete selected file or directory",
    "t",
    "Toggle dirs before files when sorting",
    "g",
    "Show percentage and/or graph",
    "u",
    "Show/hide hard link shared sizes",
    "a",
    "Toggle between apparent size and disk usage",
    "c",
    "Toggle display of child item counts",
    "m",
    "Toggle display of latest mtime (-e flag)",
    "e",
    "Show/hide hidden or excluded files",
    "i",
    "Show information about selected item",
    "r",
    "Recalculate the current directory",
    "b",
    "Spawn shell in current directory",
    "q",
    "Quit fastdu",
];

const HELP_FLAGS: [&str; 16] = [
    "!",
    "An error occurred while reading this directory",
    ".",
    "An error occurred while reading a subdirectory",
    "<",
    "File or directory is excluded from the statistics",
    "e",
    "Empty directory",
    ">",
    "Directory was on another filesystem",
    "@",
    "This is not a file nor a dir (symlink, socket, ...)",
    "^",
    "Excluded Linux pseudo-filesystem",
    "H",
    "Same file was already counted (hard link)",
];

const LOGO: [u32; 5] = [
    0b11111100111110000001100110011,
    0b11001100110000000001100110011,
    0b11001100110000011111100110011,
    0b11001100110000011001100110011,
    0b11001100111110011111100111111,
];

fn key_input_selection(ch: i32, idx: &mut usize, len: usize, page: u32) -> bool {
    match ch {
        c if c == b'j' as i32 || c == ui::KEY_DOWN => {
            if *idx + 1 < len {
                *idx += 1;
            }
            true
        }
        c if c == b'k' as i32 || c == ui::KEY_UP => {
            if *idx > 0 {
                *idx -= 1;
            }
            true
        }
        c if c == ui::KEY_HOME => {
            *idx = 0;
            true
        }
        c if c == ui::KEY_END || c == ui::KEY_LL => {
            *idx = len.saturating_sub(1);
            true
        }
        c if c == ui::KEY_PPAGE => {
            *idx = idx.saturating_sub(page as usize);
            true
        }
        c if c == ui::KEY_NPAGE => {
            *idx = (*idx + page as usize).min(len.saturating_sub(1));
            true
        }
        _ => false,
    }
}

fn open_info(b: &mut Browser, row_idx: usize, tab: InfoTab) {
    let row = b.rows.get(row_idx).and_then(|r| r.clone());
    let Some(row) = row else {
        b.info.selected = None;
        b.overlay = Overlay::Main;
        return;
    };
    let parent = b.current();
    let same = b
        .info
        .selected
        .as_ref()
        .map(|s| s.name == row.name && s.kind == row.kind)
        .unwrap_or(false);
    if !same {
        b.info.links = None;
        b.info.links_top = 0;
        b.info.links_idx = 0;
    }
    b.info.selected = Some(row.clone());
    b.info.selected_parent = Some(parent.clone());
    b.info.tab = Some(tab);
    b.overlay = Overlay::Info;
    if tab == InfoTab::Links
        && b.info.links.is_none()
        && !config::with_cfg(|c| c.binreader)
        && row.kind == EType::Link
    {
        let dev = parent.dev();
        let key = (dev, row.ino);
        let mut list: Vec<LinkInfo> = model::LINKS
            .read()
            .unwrap()
            .get(&key)
            .cloned()
            .unwrap_or_default();
        list.sort_by(|x, y| {
            let xp = link_path(x);
            let yp = link_path(y);
            xp.cmp(&yp)
        });
        for (i, l) in list.iter().enumerate() {
            if Arc::ptr_eq(&l.parent, &parent) && l.name == row.name {
                b.info.links_idx = i;
            }
        }
        b.info.links = Some(list);
    }
}

fn link_path(l: &LinkInfo) -> Vec<u8> {
    let mut p = l.parent.path_relative();
    if !p.ends_with(b"/") {
        p.push(b'/');
    }
    p.extend_from_slice(&l.name);
    p
}

fn info_key_input(b: &mut Browser, ch: i32) -> bool {
    let Some(sel) = b.info.selected.clone() else {
        b.overlay = Overlay::Main;
        return true;
    };
    if sel.kind == EType::Link {
        if ch == b'1' as i32 || ch == b'h' as i32 || ch == ui::KEY_LEFT {
            open_info(b, b.cursor_idx, InfoTab::Info);
            return true;
        }
        if ch == b'2' as i32 || ch == b'l' as i32 || ch == ui::KEY_RIGHT {
            open_info(b, b.cursor_idx, InfoTab::Links);
            return true;
        }
    }
    if b.info.tab == Some(InfoTab::Links) && !config::with_cfg(|c| c.binreader) {
        let len = b.info.links.as_ref().map(|l| l.len()).unwrap_or(0);
        let mut idx = b.info.links_idx;
        if key_input_selection(ch, &mut idx, len, 5) {
            b.info.links_idx = idx;
            return true;
        }
        if ch == 10 && len > 0 {
            if let Some(l) = b.info.links.as_ref().and_then(|v| v.get(idx)).cloned() {
                let sel_hash = util::name_hash(&l.name);
                b.navigate_to(l.parent, sel_hash);
                b.info = InfoState::default();
                b.overlay = Overlay::Main;
                return true;
            }
        }
    }
    let rows_len = b.rows.len();
    let page = ui::rows().saturating_sub(3);
    if key_input_selection(ch, &mut b.cursor_idx, rows_len, page) {
        open_info(b, b.cursor_idx, InfoTab::Info);
        return true;
    }
    match ch {
        c if c == b'i' as i32 || c == b'q' as i32 || c == 27 => {
            b.info = InfoState::default();
            b.overlay = Overlay::Main;
            true
        }
        _ => false,
    }
}

fn info_draw(b: &mut Browser) {
    let Some(sel) = b.info.selected.clone() else {
        return;
    };
    let tab = b.info.tab.unwrap_or(InfoTab::Info);
    let binreader = config::with_cfg(|c| c.binreader);
    let rows: u32 = 5 + if tab == InfoTab::Links && !binreader {
        8
    } else {
        4 + if sel.ext.is_some() { 1 } else { 0 }
            + if sel.kind == EType::Link { 1 } else { 0 }
            + if sel.is_dir {
                1 + if sel.shared_size > 0 { 2 } else { 0 }
                    + if sel.shared_blocks > 0 { 2 } else { 0 }
            } else {
                0
            }
    };
    let cols = 60;
    let bxi = Boxed::create(rows, cols, b"Item info");
    let mut row: u32 = 2;
    if sel.kind == EType::Link {
        bxi.tab(cols - 19, tab == InfoTab::Info, 1, b"Info");
        bxi.tab(cols - 10, tab == InfoTab::Links, 2, b"Links");
    }
    match tab {
        InfoTab::Info => {
            // Name
            bxi.mv(row, 3);
            ui::style(Style::Bold);
            ui::addstr(b"Name: ");
            ui::style(Style::Default);
            let maxw = cols.saturating_sub(11);
            let s = ui::shorten_ui(&sel.name, maxw);
            ui::addstr(&s);
            row += 1;
            // Type / Mode
            bxi.mv(row, 3);
            ui::style(Style::Bold);
            if let Some(ext) = &sel.ext {
                if ext.hasmode {
                    ui::addstr(b"Mode: ");
                    ui::style(Style::Default);
                    ui::addmode(ext.mode as u32);
                    ui::style(Style::Bold);
                }
                if ext.hasuid {
                    ui::addstr(b"  UID: ");
                    ui::style(Style::Default);
                    ui::addstr(format!("{:<6}", ext.uid).as_bytes());
                    ui::style(Style::Bold);
                }
                if ext.hasgid {
                    ui::addstr(b" GID: ");
                    ui::style(Style::Default);
                    ui::addstr(format!("{:<6}", ext.gid).as_bytes());
                }
            } else {
                ui::addstr(b"Type: ");
                ui::style(Style::Default);
                let t = match sel.kind {
                    EType::Dir => "Directory",
                    EType::NonReg => "Other",
                    EType::Reg | EType::Link => "File",
                    _ => "Excluded",
                };
                ui::addstr(t.as_bytes());
            }
            row += 1;
            if let Some(ext) = &sel.ext {
                if ext.hasmtime {
                    bxi.mv(row, 3);
                    ui::style(Style::Bold);
                    ui::addstr(b"Last modified: ");
                    ui::addts(Bg::Default, ext.mtime);
                    row += 1;
                }
            }
            let draw_size_row = |bxi: &Boxed, row: &mut u32, label: &[u8], size: u64| {
                bxi.mv(*row, 3);
                ui::addstr(label);
                ui::addsize(Bg::Default, size);
                ui::addstr(b" (");
                ui::addnum(Bg::Default, size);
                ui::addch(b')' as u32);
                *row += 1;
            };
            let draw_size = |bxi: &Boxed, row: &mut u32, label: &[u8], size: u64, shared: u64| {
                ui::style(Style::Bold);
                draw_size_row(bxi, row, label, size);
                if shared > 0 {
                    ui::style(Style::Default);
                    draw_size_row(bxi, row, b"     > shared: ", shared);
                    draw_size_row(bxi, row, b"     > unique: ", size.saturating_sub(shared));
                }
            };
            let eblocks = util::blocks_to_size(sel.blocks);
            let sblocks = util::blocks_to_size(sel.shared_blocks);
            draw_size(
                &bxi,
                &mut row,
                b"   Disk usage: ",
                eblocks,
                if sel.is_dir { sblocks } else { 0 },
            );
            draw_size(
                &bxi,
                &mut row,
                b"Apparent size: ",
                sel.size,
                if sel.is_dir { sel.shared_size } else { 0 },
            );
            if sel.is_dir {
                bxi.mv(row, 3);
                ui::style(Style::Bold);
                ui::addstr(b"    Sub items: ");
                ui::addnum(Bg::Default, sel.items as u64);
            }
            if sel.kind == EType::Link {
                bxi.mv(row, 3);
                ui::style(Style::Bold);
                ui::addstr(b"   Link count: ");
                ui::addnum(Bg::Default, sel.nlink as u64);
                bxi.mv(row, 23);
                ui::style(Style::Bold);
                ui::addstr(b"  Inode: ");
                ui::style(Style::Default);
                ui::addstr(sel.ino.to_string().as_bytes());
            }
        }
        InfoTab::Links => {
            if binreader {
                bxi.mv(2, 2);
                ui::addstr(b"This feature is not available when reading from file.");
            } else {
                let numrows = rows.saturating_sub(4);
                let links = b.info.links.clone().unwrap_or_default();
                if b.info.links_idx < b.info.links_top {
                    b.info.links_top = b.info.links_idx;
                }
                if b.info.links_idx >= b.info.links_top + numrows as usize {
                    b.info.links_top = b.info.links_idx - numrows as usize + 1;
                }
                for i in 0..numrows as usize {
                    let idx = i + b.info.links_top;
                    if idx >= links.len() {
                        break;
                    }
                    let e = &links[idx];
                    ui::style(if idx == b.info.links_idx {
                        Style::Sel
                    } else {
                        Style::Default
                    });
                    bxi.mv(row, 2);
                    let is_sel = b
                        .info
                        .selected_parent
                        .as_ref()
                        .map(|p| Arc::ptr_eq(p, &e.parent))
                        .unwrap_or(false)
                        && b.info
                            .selected
                            .as_ref()
                            .map(|s| s.name == e.name)
                            .unwrap_or(false);
                    ui::addch(if is_sel { b'*' as u32 } else { b' ' as u32 });
                    let path = link_path(e);
                    let s = ui::shorten_ui(&path, cols.saturating_sub(5));
                    ui::addstr(&s);
                    row += 1;
                }
                ui::style(Style::Default);
                bxi.mv(rows - 2, 4);
                ui::addstr(format!("{:>3}/{}", b.info.links_idx + 1, links.len()).as_bytes());
            }
        }
    }
    bxi.mv(rows - 2, cols - 30);
    ui::style(Style::Default);
    ui::addstr(b"Press ");
    ui::style(Style::Key);
    ui::addch(b'i' as u32);
    ui::style(Style::Default);
    ui::addstr(b" to close this window");
}

fn help_keylines() -> usize {
    let term_rows = ui::rows();
    let max_height = term_rows.saturating_sub(2).max(9);
    let height = (5 + (HELP_KEYS.len() / 2) as u32).min(max_height);
    height.saturating_sub(5).max(1) as usize
}

fn help_draw(b: &mut Browser) {
    let total_keys = HELP_KEYS.len() / 2;
    let max_height = ui::rows().saturating_sub(2).max(9);
    let height = match b.help_tab {
        HelpTab::Keys => (5 + total_keys as u32).min(max_height),
        _ => 15u32.min(max_height.max(9)),
    };
    let width = 60u32.min(ui::cols().saturating_sub(2).max(40));
    let bxi = Boxed::create(height, width, b"fastdu help");
    let tab_pos = |off: u32| width.saturating_sub(30) + off;
    bxi.tab(tab_pos(0), b.help_tab == HelpTab::Keys, 1, b"Keys");
    bxi.tab(tab_pos(9), b.help_tab == HelpTab::Flags, 2, b"Format");
    bxi.tab(tab_pos(20), b.help_tab == HelpTab::About, 3, b"About");
    // Footer with navigation hints.
    let footer = b"j/k scroll  h/l / 1-3 tabs  q close";
    bxi.mv(height - 2, (width.saturating_sub(footer.len() as u32)) / 2);
    let mut pos = 0usize;
    let parts: [(&[u8], bool); 8] = [
        (b"j/k", true),
        (b" scroll  ", false),
        (b"h/l", true),
        (b" / ", false),
        (b"1-3", true),
        (b" tabs  ", false),
        (b"q", true),
        (b" close", false),
    ];
    for (text, is_key) in parts {
        ui::style(if is_key { Style::Key } else { Style::Default });
        ui::addstr(text);
        pos += text.len();
    }
    let _ = pos;
    ui::style(Style::Default);
    match b.help_tab {
        HelpTab::Keys => {
            let keylines = help_keylines();
            let max_offset = total_keys.saturating_sub(keylines);
            if b.help_offset as usize > max_offset {
                b.help_offset = max_offset as u32;
            }
            let start = b.help_offset as usize;
            let end = (start + keylines).min(total_keys);
            let mut line: u32 = 1;
            for idx in start..end {
                line += 1;
                let key = HELP_KEYS[idx * 2];
                let desc = HELP_KEYS[idx * 2 + 1];
                bxi.mv(line, 13u32.saturating_sub(key.len() as u32));
                ui::style(Style::Key);
                ui::addstr(key.as_bytes());
                ui::style(Style::Default);
                ui::addch(b' ' as u32);
                ui::addstr(desc.as_bytes());
            }
            if max_offset > 0 {
                bxi.mv(height - 3, 18);
                ui::style(Style::Key);
                ui::addstr(b"j/k");
                ui::style(Style::Default);
                let msg = format!(
                    " {}-{} of {} {}",
                    start + 1,
                    end,
                    total_keys,
                    if end < total_keys {
                        "more below"
                    } else {
                        "end"
                    }
                );
                ui::addstr(msg.as_bytes());
            }
        }
        HelpTab::Flags => {
            bxi.mv(2, 3);
            ui::style(Style::Bold);
            ui::addstr(b"X  [size] [graph] [file or directory]");
            bxi.mv(3, 4);
            ui::style(Style::Default);
            ui::addstr(b"The X is only present in the following cases:");
            let mut i = 0usize;
            while i + 1 < HELP_FLAGS.len() {
                bxi.mv((i / 2) as u32 + 5, 4);
                ui::style(Style::Flag);
                ui::addstr(HELP_FLAGS[i].as_bytes());
                ui::style(Style::Default);
                ui::addch(b' ' as u32);
                ui::addstr(HELP_FLAGS[i + 1].as_bytes());
                i += 2;
            }
        }
        HelpTab::About => {
            for (n, s) in LOGO.iter().enumerate() {
                bxi.mv(n as u32 + 3, 10);
                let mut i: u32 = 29;
                while i > 1 {
                    i -= 1;
                    ui::style(if s & (1u32 << i) > 0 {
                        Style::Sel
                    } else {
                        Style::Default
                    });
                    ui::addch(b' ' as u32);
                }
            }
            ui::style(Style::Default);
            bxi.mv(3, 43);
            ui::addstr(b"Fast");
            bxi.mv(4, 43);
            ui::addstr(b"Disk");
            bxi.mv(5, 43);
            ui::addstr(b"Usage");
            ui::style(Style::Num);
            bxi.mv(7, 43);
            ui::addstr(config::PROGRAM_VERSION.as_bytes());
            ui::style(Style::Default);
            bxi.mv(9, 8);
            ui::addstr(b"Original ncdu by Yorhel <projects@yorhel.nl>");
            bxi.mv(10, 16);
            ui::addstr(b"Rust port by Joris Deerenberg");
            bxi.mv(11, 12);
            ui::addstr(b"github.com/JPDeerenberg/fastdu");
        }
    }
}

fn help_key_input(b: &mut Browser, ch: i32) {
    let old_tab = b.help_tab;
    let old_state = b.overlay;
    match ch {
        c if c == b'1' as i32 => b.help_tab = HelpTab::Keys,
        c if c == b'2' as i32 => b.help_tab = HelpTab::Flags,
        c if c == b'3' as i32 => b.help_tab = HelpTab::About,
        c if c == b'h' as i32 || c == ui::KEY_LEFT => {
            b.help_tab = if b.help_tab == HelpTab::About {
                HelpTab::Flags
            } else {
                HelpTab::Keys
            };
        }
        c if c == b'l' as i32 || c == ui::KEY_RIGHT => {
            b.help_tab = if b.help_tab == HelpTab::Keys {
                HelpTab::Flags
            } else {
                HelpTab::About
            };
        }
        c if c == b'j' as i32 || c == b' ' as i32 || c == ui::KEY_DOWN || c == ui::KEY_NPAGE => {
            let max = if b.help_tab == HelpTab::Keys {
                (HELP_KEYS.len() / 2).saturating_sub(help_keylines()) as u32
            } else {
                0
            };
            if b.help_offset < max {
                b.help_offset += 1;
            }
        }
        c if c == b'k' as i32 || c == ui::KEY_UP || c == ui::KEY_PPAGE => {
            if b.help_offset > 0 {
                b.help_offset -= 1;
            }
        }
        _ => b.overlay = Overlay::Main,
    }
    if old_tab != b.help_tab || b.overlay != old_state {
        b.help_offset = 0;
    }
}

fn draw_quit() {
    let bxi = Boxed::create(4, 22, b"Confirm quit");
    bxi.mv(2, 2);
    ui::addstr(b"Really quit? (");
    ui::style(Style::Key);
    ui::addch(b'y' as u32);
    ui::style(Style::Default);
    ui::addch(b'/' as u32);
    ui::style(Style::Key);
    ui::addch(b'N' as u32);
    ui::style(Style::Default);
    ui::addch(b')' as u32);
}

pub fn draw() {
    let mut b = BROWSER.lock().unwrap();
    ui::style(Style::Hd);
    ui::move_cursor(0, 0);
    ui::hline(b' ' as u32, ui::cols());
    ui::move_cursor(0, 0);
    ui::addstr(
        format!(
            "{} {} ~ Use the arrow keys to navigate, press ",
            config::PROGRAM_NAME,
            config::PROGRAM_VERSION
        )
        .as_bytes(),
    );
    ui::style(Style::KeyHd);
    ui::addch(b'?' as u32);
    ui::style(Style::Hd);
    ui::addstr(b" for help");
    let (binreader, imported, can_delete) =
        config::with_cfg(|c| (c.binreader, c.imported, c.can_delete.unwrap_or(true)));
    if binreader {
        ui::move_cursor(0, ui::cols().saturating_sub(11));
        ui::addstr(b"[from file]");
    } else if imported {
        ui::move_cursor(0, ui::cols().saturating_sub(10));
        ui::addstr(b"[imported]");
    } else if !can_delete {
        ui::move_cursor(0, ui::cols().saturating_sub(10));
        ui::addstr(b"[readonly]");
    }

    ui::style(Style::Default);
    ui::move_cursor(1, 0);
    ui::hline(b'-' as u32, ui::cols());
    ui::move_cursor(1, 3);
    ui::addch(b' ' as u32);
    ui::style(Style::Dir);
    let p = ui::shorten_ui(&b.dir_path, ui::cols().saturating_sub(5));
    ui::addstr(&p);
    ui::style(Style::Default);
    ui::addch(b' ' as u32);

    let numrows = ui::rows().saturating_sub(3) as usize;
    if b.cursor_idx < b.view.top {
        b.view.top = b.cursor_idx;
    }
    if b.cursor_idx >= b.view.top + numrows && numrows > 0 {
        b.view.top = b.cursor_idx + 1 - numrows;
    }
    let parent = b.current();
    let ps = parent.snapshot();
    let mut sel_row: u32 = 0;
    let rows_len = b.rows.len();
    let mut i = 0usize;
    while i < numrows {
        let idx = i + b.view.top;
        if idx >= rows_len {
            break;
        }
        let bg = if idx == b.cursor_idx {
            Bg::Sel
        } else {
            Bg::Default
        };
        if bg == Bg::Sel {
            sel_row = i as u32 + 2;
        }
        let item = b.rows[idx].as_ref();
        let mut rd = RowDraw {
            row: i as u32 + 2,
            col: 0,
            bg,
            item,
            parent_ext: ps.display_ext.clone(),
            dir_max_blocks: b.dir_max_blocks,
            dir_max_size: b.dir_max_size,
            has_shared: b.dir_has_shared,
            parent_blocks: ps.blocks,
            parent_size: ps.size,
            cols: ui::cols(),
        };
        rd.draw();
        i += 1;
    }

    ui::style(Style::Hd);
    ui::move_cursor(ui::rows().saturating_sub(1), 0);
    ui::hline(b' ' as u32, ui::cols());
    ui::move_cursor(ui::rows().saturating_sub(1), 0);
    let show_blocks = config::with_cfg(|c| c.show_blocks);
    ui::addch(if show_blocks {
        b'*' as u32
    } else {
        b' ' as u32
    });
    ui::style(if show_blocks {
        Style::BoldHd
    } else {
        Style::Hd
    });
    ui::addstr(b"Total disk usage: ");
    ui::addsize(Bg::Hd, util::blocks_to_size(ps.blocks));
    ui::style(if show_blocks {
        Style::Hd
    } else {
        Style::BoldHd
    });
    ui::addstr(b"  ");
    ui::addch(if show_blocks {
        b' ' as u32
    } else {
        b'*' as u32
    });
    ui::addstr(b"Apparent size: ");
    ui::addsize(Bg::Hd, ps.size);
    ui::addstr(b"   Items: ");
    ui::addnum(Bg::Hd, ps.items as u64);

    match b.overlay {
        Overlay::Main => {}
        Overlay::Quit => draw_quit(),
        Overlay::Help => help_draw(&mut b),
        Overlay::Info => info_draw(&mut b),
    }
    if let Some(m) = &b.message {
        let bxi = Boxed::create(m.len() as u32 + 5, 60, b"Message");
        let mut r = 2u32;
        for line in m {
            bxi.mv(r, 2);
            ui::addstr(line);
            r += 1;
        }
        bxi.mv(r + 1, 33);
        ui::addstr(b"Press any key to continue");
    }
    if sel_row > 0 {
        ui::move_cursor(sel_row, 0);
    }
}

fn key_input_inner(b: &mut Browser, ch: i32) {
    if b.message.is_some() {
        b.message = None;
        return;
    }
    match b.overlay {
        Overlay::Quit => {
            if ch == b'y' as i32 || ch == b'Y' as i32 {
                ui::quit();
            } else {
                b.overlay = Overlay::Main;
            }
            return;
        }
        Overlay::Help => {
            help_key_input(b, ch);
            return;
        }
        Overlay::Info => {
            if info_key_input(b, ch) {
                return;
            }
        }
        Overlay::Main => {}
    }
    match ch {
        c if c == b'q' as i32 => {
            if config::with_cfg(|c| c.confirm_quit) {
                b.overlay = Overlay::Quit;
            } else {
                ui::quit();
            }
        }
        c if c == b'?' as i32 => b.overlay = Overlay::Help,
        c if c == b'i' as i32 => {
            if !b.rows.is_empty() {
                open_info(b, b.cursor_idx, InfoTab::Info);
            }
        }
        c if c == b'r' as i32 => {
            let (binreader, can_refresh, imported) =
                config::with_cfg(|c| (c.binreader, c.can_refresh.unwrap_or(true), c.imported));
            if binreader {
                b.message = Some(vec![
                    b"Refresh feature is not available when reading from file.".to_vec(),
                ]);
            } else if !can_refresh && imported {
                b.message = Some(vec![
                    b"Refresh feature disabled.".to_vec(),
                    b"Re-run with --enable-refresh to enable this option.".to_vec(),
                ]);
            } else if !can_refresh {
                b.message = Some(vec![b"Directory refresh feature disabled.".to_vec()]);
            } else {
                crate::set_state(crate::State::Refresh);
            }
        }
        c if c == b'b' as i32 => {
            let can_shell = config::with_cfg(|c| c.can_shell.unwrap_or(true));
            if !can_shell {
                b.message = Some(vec![
                    b"Shell feature disabled.".to_vec(),
                    b"Re-run with --enable-shell to enable this option.".to_vec(),
                ]);
            } else {
                crate::set_state(crate::State::Shell);
            }
        }
        c if c == b'd' as i32 => {
            let (binreader, can_delete, imported) =
                config::with_cfg(|c| (c.binreader, c.can_delete.unwrap_or(true), c.imported));
            if b.rows.is_empty() {
            } else if binreader {
                b.message = Some(vec![
                    b"File deletion is not available when reading from file.".to_vec(),
                ]);
            } else if !can_delete && imported {
                b.message = Some(vec![
                    b"File deletion is disabled.".to_vec(),
                    b"Re-run with --enable-delete to enable this option.".to_vec(),
                ]);
            } else if !can_delete {
                b.message = Some(vec![b"File deletion is disabled.".to_vec()]);
            } else if let Some(Some(row)) = b.rows.get(b.cursor_idx).cloned() {
                let next = if b.cursor_idx + 1 < b.rows.len() {
                    b.rows
                        .get(b.cursor_idx + 1)
                        .and_then(|r| r.as_ref())
                        .map(|r| util::name_hash(&r.name))
                } else if b.cursor_idx == 0 {
                    None
                } else {
                    b.rows
                        .get(b.cursor_idx - 1)
                        .and_then(|r| r.as_ref())
                        .map(|r| util::name_hash(&r.name))
                };
                let parent = b.current();
                delete::setup(parent, row.name.clone(), row.kind == EType::Dir, next);
                crate::set_state(crate::State::Delete);
            }
        }
        c if c == b'n' as i32 => sort_toggle(SortCol::Name, SortOrder::Asc, b),
        c if c == b's' as i32 => {
            let col = if config::with_cfg(|c| c.show_blocks) {
                SortCol::Blocks
            } else {
                SortCol::Size
            };
            sort_toggle(col, SortOrder::Desc, b);
        }
        c if c == b'C' as i32 => sort_toggle(SortCol::Items, SortOrder::Desc, b),
        c if c == b'M' as i32 => {
            if config::with_cfg(|c| c.extended) {
                sort_toggle(SortCol::Mtime, SortOrder::Desc, b);
            }
        }
        c if c == b'e' as i32 => {
            config::with_cfg_mut(|c| c.show_hidden = !c.show_hidden);
            b.load_dir(0);
            b.overlay = Overlay::Main;
        }
        c if c == b't' as i32 => {
            config::with_cfg_mut(|c| c.sort_dirsfirst = !c.sort_dirsfirst);
            b.sort_dir(0);
        }
        c if c == b'a' as i32 => {
            let mut resort = false;
            config::with_cfg_mut(|c| {
                c.show_blocks = !c.show_blocks;
                if c.show_blocks && c.sort_col == SortCol::Size {
                    c.sort_col = SortCol::Blocks;
                    resort = true;
                }
                if !c.show_blocks && c.sort_col == SortCol::Blocks {
                    c.sort_col = SortCol::Size;
                    resort = true;
                }
            });
            if resort {
                b.sort_dir(0);
            }
        }
        c if c == 10 || c == b'l' as i32 || c == ui::KEY_RIGHT => {
            if !b.rows.is_empty() {
                let row = b.rows.get(b.cursor_idx).cloned().unwrap_or(None);
                match row {
                    Some(r) => {
                        if let Some(d) = r.dir.clone() {
                            let name = r.name.clone();
                            b.enter_sub(d, &name);
                            b.overlay = Overlay::Main;
                        }
                    }
                    None => {
                        if b.parents.len() > 1 {
                            b.enter_parent();
                            b.overlay = Overlay::Main;
                        }
                    }
                }
            }
        }
        c if c == b'h' as i32
            || c == b'<' as i32
            || c == ui::KEY_BACKSPACE
            || c == ui::KEY_LEFT =>
        {
            if b.parents.len() > 1 {
                b.enter_parent();
                b.overlay = Overlay::Main;
            }
        }
        c if c == b'c' as i32 => config::with_cfg_mut(|c| c.show_items = !c.show_items),
        c if c == b'm' as i32 => {
            if config::with_cfg(|c| c.extended) {
                config::with_cfg_mut(|c| c.show_mtime = !c.show_mtime);
            }
        }
        c if c == b'g' as i32 => {
            config::with_cfg_mut(|c| {
                if !c.show_graph && !c.show_percent {
                    c.show_graph = true;
                    c.show_percent = false;
                } else if c.show_graph && !c.show_percent {
                    c.show_graph = false;
                    c.show_percent = true;
                } else if !c.show_graph && c.show_percent {
                    c.show_graph = true;
                    c.show_percent = true;
                } else {
                    c.show_graph = false;
                    c.show_percent = false;
                }
            });
        }
        c if c == b'u' as i32 => {
            config::with_cfg_mut(|c| {
                c.show_shared = match c.show_shared {
                    SharedCol::Off => SharedCol::Shared,
                    SharedCol::Shared => SharedCol::Unique,
                    SharedCol::Unique => SharedCol::Off,
                };
            });
        }
        _ => {
            let len = b.rows.len();
            let page = ui::rows().saturating_sub(3);
            key_input_selection(ch, &mut b.cursor_idx, len, page);
        }
    }
}

pub fn key_input(ch: i32) {
    let mut b = BROWSER.lock().unwrap();
    key_input_inner(&mut b, ch);
    b.save_view();
}

pub fn init_root(root: Arc<DirSlot>) {
    let mut b = BROWSER.lock().unwrap();
    let name = root.name();
    b.dir_path = name.as_ref().to_vec();
    b.parents = vec![root];
    b.opened_views.clear();
    b.view = View::default();
    b.cursor_idx = 0;
    b.overlay = Overlay::Main;
    b.message = None;
    b.load_dir(0);
}

pub fn current_path() -> Vec<u8> {
    BROWSER.lock().unwrap().dir_path.clone()
}

pub fn root_slot() -> Arc<DirSlot> {
    BROWSER.lock().unwrap().parents[0].clone()
}

pub fn replace_current(new_root: Arc<DirSlot>) {
    let b = BROWSER.lock().unwrap();
    let cur = b.current();
    model::replace_dir_contents(&cur, new_root);
}

pub fn load_dir(next_sel: u64) {
    BROWSER.lock().unwrap().load_dir(next_sel);
}
