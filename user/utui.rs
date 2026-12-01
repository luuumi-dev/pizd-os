//! udesktop — рабочий стол в текстовом режиме VGA (80×25, символ + атрибут).
//!
//! Всё строится из знакомест: рамки, панель задач, меню, окна приложений.
//! Экран принадлежит этому процессу: он собирает кадр в буфер и отправляет в
//! ядро только изменившиеся строки.
//!
//! Терминальные окна — настоящие сессии: дочерний процесс (ush или любая
//! программа) работает через два канала, поэтому у каждой сессии свой ввод,
//! вывод и история. Ядро даёт каналы, `dup2`, `poll`, экран и ввод; логика окон,
//! меню, файлового менеджера и редактора живёт здесь.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

mod config {
    include!("../build/sysconf_gen.rs");
}

const W: usize = 80;
const H: usize = 25;
const ALL_ROWS: u32 = (1 << H) - 1;

const MAX_WIN: usize = 8;
const MAX_SESS: usize = 4;
const SESS_COLS: usize = 76;
const SESS_ROWS: usize = 16;
const EDIT_CAP: usize = 4096;
const LIST_CAP: usize = 1024;
const PS_CAP: usize = 1024;

// Клавиши, которые ядро отдаёт отдельными кодами.
const KEY_UP: u8 = 0x80;
const KEY_DOWN: u8 = 0x81;
const KEY_LEFT: u8 = 0x82;
const KEY_RIGHT: u8 = 0x83;
const KEY_PGUP: u8 = 0x86;
const KEY_PGDN: u8 = 0x87;
const KEY_F1: u8 = 0x90;
const KEY_F2: u8 = 0x91;
const KEY_F3: u8 = 0x92;
const KEY_F4: u8 = 0x93;
const KEY_F5: u8 = 0x94;
const KEY_F6: u8 = 0x95;
const KEY_F7: u8 = 0x96;
const KEY_F8: u8 = 0x97;
const KEY_F9: u8 = 0x98;

type Cell = u16;

const fn cell(ch: u8, attr: u16) -> Cell {
    ((attr & 0xFF) << 8) | ch as u16
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Kind {
    Terminal,
    Files,
    Editor,
    Procs,
    Settings,
    Help,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Terminal => "Terminal",
            Kind::Files => "Files",
            Kind::Editor => "Editor",
            Kind::Procs => "Processes",
            Kind::Settings => "Settings",
            Kind::Help => "Help",
        }
    }
}

#[derive(Copy, Clone)]
struct Window {
    used: bool,
    kind: Kind,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    z: u8,
    title: [u8; 24],
    title_len: usize,
    session: usize,
    minimized: bool,
}

impl Window {
    const fn empty() -> Self {
        Self {
            used: false,
            kind: Kind::Help,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            z: 0,
            title: [0; 24],
            title_len: 0,
            session: 0,
            minimized: false,
        }
    }

    fn title_str(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len]).unwrap_or("?")
    }

    fn cx(&self) -> usize {
        self.x + 1
    }
    fn cy(&self) -> usize {
        self.y + 1
    }
    fn cw(&self) -> usize {
        self.w.saturating_sub(2)
    }
    fn ch(&self) -> usize {
        self.h.saturating_sub(2)
    }
}

struct Session {
    used: bool,
    pid: u32,
    read_fd: i64,
    write_fd: i64,
    alive: bool,
    grid: [u8; SESS_COLS * SESS_ROWS],
    cx: usize,
    cy: usize,
    lines: usize,
}

impl Session {
    const fn empty() -> Self {
        Self {
            used: false,
            pid: 0,
            read_fd: -1,
            write_fd: -1,
            alive: false,
            grid: [b' '; SESS_COLS * SESS_ROWS],
            cx: 0,
            cy: 0,
            lines: 1,
        }
    }

    fn clear(&mut self) {
        self.grid = [b' '; SESS_COLS * SESS_ROWS];
        self.cx = 0;
        self.cy = 0;
        self.lines = 1;
    }

    fn scroll(&mut self) {
        self.grid.copy_within(SESS_COLS.., 0);
        let last = (SESS_ROWS - 1) * SESS_COLS;
        self.grid[last..last + SESS_COLS].fill(b' ');
        self.cy = SESS_ROWS - 1;
    }

    fn put(&mut self, ch: u8) {
        if self.cy >= SESS_ROWS {
            self.scroll();
        }
        self.grid[self.cy * SESS_COLS + self.cx] = ch;
        self.cx += 1;
        if self.cx >= SESS_COLS {
            self.cx = 0;
            self.cy += 1;
            if self.cy >= SESS_ROWS {
                self.scroll();
            }
        }
        self.lines = self.cy + 1;
    }

    fn newline(&mut self) {
        self.cx = 0;
        self.cy += 1;
        if self.cy >= SESS_ROWS {
            self.scroll();
        }
        self.lines = self.cy + 1;
    }

    fn backspace(&mut self) {
        if self.cx > 0 {
            self.cx -= 1;
            self.grid[self.cy * SESS_COLS + self.cx] = b' ';
        }
    }

    /// Разбирает вывод дочернего процесса. Поддержаны перевод строки, возврат
    /// каретки, забой и пропуск ESC-последовательностей.
    fn feed(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            match b {
                b'\n' => self.newline(),
                b'\r' => {
                    self.cx = 0;
                }
                0x08 => self.backspace(),
                0x1B => {
                    // ESC [ ... <финальный байт 0x40..0x7E> — пропускаем.
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'[' {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                            i += 1;
                        }
                    }
                }
                0x07 => {}
                b if b >= 0x20 => self.put(b),
                _ => {}
            }
            i += 1;
        }
    }
}

struct Editor {
    buf: [u8; EDIT_CAP],
    len: usize,
    cursor: usize,
    name: [u8; 40],
    name_len: usize,
    dirty: bool,
}

impl Editor {
    const fn empty() -> Self {
        Self {
            buf: [0; EDIT_CAP],
            len: 0,
            cursor: 0,
            name: [0; 40],
            name_len: 0,
            dirty: false,
        }
    }

    fn name_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }

    fn load(&mut self, path: &str) -> bool {
        let n = fread(path, &mut self.buf);
        if n < 0 {
            return false;
        }
        self.len = n as usize;
        self.cursor = self.len;
        let bytes = path.as_bytes();
        let take = bytes.len().min(self.name.len());
        self.name[..take].copy_from_slice(&bytes[..take]);
        self.name_len = take;
        self.dirty = false;
        true
    }

    fn save(&mut self) -> i64 {
        let path = self.name_str();
        let n = fwrite(path, &self.buf[..self.len]);
        if n >= 0 {
            self.dirty = false;
        }
        n
    }

    fn insert(&mut self, ch: u8) {
        if self.len < self.buf.len() {
            self.buf.copy_within(self.cursor..self.len, self.cursor + 1);
            self.buf[self.cursor] = ch;
            self.cursor += 1;
            self.len += 1;
            self.dirty = true;
        }
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.buf.copy_within(self.cursor..self.len, self.cursor - 1);
            self.cursor -= 1;
            self.len -= 1;
            self.dirty = true;
        }
    }

    fn left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    fn right(&mut self) {
        if self.cursor < self.len {
            self.cursor += 1;
        }
    }

    fn line_bounds(&self, at: usize) -> (usize, usize) {
        let mut start = at;
        while start > 0 && self.buf[start - 1] != b'\n' {
            start -= 1;
        }
        let mut end = at;
        while end < self.len && self.buf[end] != b'\n' {
            end += 1;
        }
        (start, end)
    }

    fn up(&mut self) {
        let (start, _) = self.line_bounds(self.cursor);
        if start == 0 {
            return;
        }
        let col = self.cursor - start;
        let (prev_start, prev_end) = self.line_bounds(start - 1);
        self.cursor = (prev_start + col).min(prev_end);
    }

    fn down(&mut self) {
        let (start, end) = self.line_bounds(self.cursor);
        if end >= self.len {
            return;
        }
        let col = self.cursor - start;
        let (next_start, next_end) = self.line_bounds(end + 1);
        self.cursor = (next_start + col).min(next_end);
    }

    fn row_col(&self) -> (usize, usize) {
        let (start, _) = self.line_bounds(self.cursor);
        let row = self.buf[..start].iter().filter(|b| **b == b'\n').count();
        (row, self.cursor - start)
    }
}

struct Files {
    text: [u8; LIST_CAP],
    len: usize,
    starts: [u16; 48],
    count: usize,
    sel: usize,
    cwd: [u8; 40],
    cwd_len: usize,
}

impl Files {
    const fn empty() -> Self {
        Self {
            text: [0; LIST_CAP],
            len: 0,
            starts: [0; 48],
            count: 0,
            sel: 0,
            cwd: [0; 40],
            cwd_len: 0,
        }
    }

    fn cwd_str(&self) -> &str {
        if self.cwd_len == 0 {
            "/mnt"
        } else {
            core::str::from_utf8(&self.cwd[..self.cwd_len]).unwrap_or("/mnt")
        }
    }

    fn refresh(&mut self) {
        let mut path = [0u8; 40];
        let len = self.cwd_len;
        path[..len].copy_from_slice(&self.cwd[..len]);
        let cwd = if len == 0 {
            "/mnt"
        } else {
            core::str::from_utf8(&path[..len]).unwrap_or("/mnt")
        };
        let n = list(cwd, &mut self.text);
        self.len = if n > 0 { n as usize } else { 0 };
        self.count = 0;
        if self.len == 0 {
            return;
        }
        let mut start = 0usize;
        for i in 0..self.len {
            if self.text[i] == b'\n' {
                if self.count < self.starts.len() {
                    self.starts[self.count] = start as u16;
                    self.count += 1;
                }
                start = i + 1;
            }
        }
        if self.sel >= self.count {
            self.sel = self.count.saturating_sub(1);
        }
    }

    fn line(&self, index: usize) -> &[u8] {
        if index >= self.count {
            return b"";
        }
        let start = self.starts[index] as usize;
        let end = if index + 1 < self.count {
            self.starts[index + 1] as usize - 1
        } else {
            self.len
        };
        &self.text[start..end.min(self.len)]
    }
}

/// Вспомогательный типаж: в no_std нет Vec, поэтому копируем в массив.
trait LimitedCopy {
    fn to_vec_limited(&self) -> [u8; 32];
}

impl LimitedCopy for [u8] {
    fn to_vec_limited(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        let n = self.len().min(32);
        out[..n].copy_from_slice(&self[..n]);
        out
    }
}

struct Procs {
    text: [u8; PS_CAP],
    len: usize,
    sel: usize,
}

impl Procs {
    const fn empty() -> Self {
        Self {
            text: [0; PS_CAP],
            len: 0,
            sel: 0,
        }
    }

    fn refresh(&mut self) {
        let n = ps(&mut self.text);
        self.len = if n > 0 { n as usize } else { 0 };
    }

    fn line(&self, index: usize) -> &[u8] {
        let mut seen = 0usize;
        let mut start = 0usize;
        for i in 0..self.len {
            if self.text[i] == b'\n' {
                if seen == index {
                    return &self.text[start..i];
                }
                seen += 1;
                start = i + 1;
            }
        }
        if seen == index && start < self.len {
            return &self.text[start..self.len];
        }
        b""
    }

    fn count(&self) -> usize {
        self.text[..self.len].iter().filter(|b| **b == b'\n').count()
    }

    /// PID из выбранной строки таблицы `ps`.
    fn selected_pid(&self) -> Option<u32> {
        let line = self.line(self.sel);
        let text = core::str::from_utf8(line).ok()?;
        let pid: u32 = text.split_whitespace().next()?.parse().ok()?;
        if pid == 0 {
            None
        } else {
            Some(pid)
        }
    }
}

struct Screen {
    cells: [Cell; W * H],
    prev: [Cell; W * H],
    dirty: u32,
    blits: u32,
    rows: u32,
}

impl Screen {
    const fn new() -> Self {
        Self {
            cells: [cell(b' ', 0); W * H],
            prev: [cell(b' ', 0); W * H],
            dirty: ALL_ROWS,
            blits: 0,
            rows: 0,
        }
    }

    fn clear(&mut self, attr: u16) {
        for c in self.cells.iter_mut() {
            *c = cell(b' ', attr);
        }
    }

    fn put(&mut self, x: usize, y: usize, ch: u8, attr: u16) {
        if x < W && y < H {
            self.cells[y * W + x] = cell(ch, attr);
        }
    }

    fn text(&mut self, x: usize, y: usize, s: &str, attr: u16) {
        for (i, b) in s.bytes().enumerate() {
            self.put(x + i, y, b, attr);
        }
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, ch: u8, attr: u16) {
        for row in 0..h {
            for col in 0..w {
                self.put(x + col, y + row, ch, attr);
            }
        }
    }

    /// Рамка на обычных ASCII-символах.
    fn frame(&mut self, x: usize, y: usize, w: usize, h: usize, attr: u16, focused: bool) {
        if w < 2 || h < 2 {
            return;
        }
        let corner = if focused { b'#' } else { b'+' };
        for col in 0..w {
            let ch = if col == 0 || col + 1 == w { corner } else { b'-' };
            self.put(x + col, y, ch, attr);
            self.put(x + col, y + h - 1, ch, attr);
        }
        for row in 1..h - 1 {
            self.put(x, y + row, b'|', attr);
            self.put(x + w - 1, y + row, b'|', attr);
        }
    }

    /// Отправляет только изменившиеся строки. Возвращает число экранных вызовов.
    fn flush(&mut self) -> u32 {
        let mut calls = 0u32;
        if self.dirty == ALL_ROWS {
            screen_blit(0, 0, W, H, &self.cells);
            self.prev.copy_from_slice(&self.cells);
            self.dirty = 0;
            self.blits += 1;
            self.rows += H as u32;
            return 1;
        }
        for row in 0..H {
            if self.dirty & (1 << row) == 0 {
                continue;
            }
            let base = row * W;
            if self.cells[base..base + W] == self.prev[base..base + W] {
                continue;
            }
            screen_blit(0, row, W, 1, &self.cells[base..base + W]);
            self.prev[base..base + W].copy_from_slice(&self.cells[base..base + W]);
            calls += 1;
        }
        self.dirty = 0;
        self.blits += calls;
        self.rows += calls;
        calls
    }

    fn mark_all(&mut self) {
        self.dirty = ALL_ROWS;
    }
}

struct Metrics {
    startup_ms: u64,
    polls: u64,
    keys: u64,
    frames: u64,
    screen_calls: u64,
    rows_sent: u64,
    bytes_out: u64,
}

impl Metrics {
    const fn new() -> Self {
        Self {
            startup_ms: 0,
            polls: 0,
            keys: 0,
            frames: 0,
            screen_calls: 0,
            rows_sent: 0,
            bytes_out: 0,
        }
    }
}

struct Desktop {
    screen: Screen,
    windows: [Window; MAX_WIN],
    sessions: [Session; MAX_SESS],
    focus: usize,
    next_z: u8,
    menu: bool,
    menu_sel: usize,
    files: Files,
    editor: Editor,
    procs: Procs,
    /// 0 — нет вопроса, 1 — сохранить несохранённый документ.
    prompt: u8,
    /// Режим окна: 0 — обычный, 1 — перемещение, 2 — изменение размера.
    mode: u8,
    prompt_win: usize,
    status: [u8; 64],
    status_len: usize,
    metrics: Metrics,
    theme_text: u16,
    theme_bg: u16,
    theme_bar: u16,
    theme_accent: u16,
}

static mut DESKTOP: Desktop = Desktop {
    screen: Screen::new(),
    windows: [Window::empty(); MAX_WIN],
    sessions: [
        Session::empty(),
        Session::empty(),
        Session::empty(),
        Session::empty(),
    ],
    focus: MAX_WIN,
    next_z: 1,
    menu: false,
    menu_sel: 0,
    files: Files::empty(),
    editor: Editor::empty(),
    procs: Procs::empty(),
    prompt: 0,
    mode: 0,
    prompt_win: MAX_WIN,
    status: [0; 64],
    status_len: 0,
    metrics: Metrics::new(),
    theme_text: 7,
    theme_bg: 0,
    theme_bar: 0x70,
    theme_accent: 0x0B,
};

impl Desktop {
    fn init(&mut self) {
        // Тема из system.toml: текст и фон рабочего стола.
        self.theme_text = config::DESKTOP_TEXT as u16;
        self.theme_bg = config::DESKTOP_BG as u16;
        self.theme_bar =
            (((config::DESKTOP_BAR_BG & 0x0F) as u16) << 4) | (config::DESKTOP_BAR_TEXT & 0x0F) as u16;
        self.theme_accent = config::DESKTOP_ACCENT as u16;

        screen_quiet(true);
        self.files.refresh();
        self.procs.refresh();
        self.set_status("F1 help  F2 menu  Ctrl+T terminal");

        // Стартовые приложения из конфигурации.
        let terminals = config::DESKTOP_STARTUP_TERMINALS.min(2) as usize;
        for i in 0..terminals {
            self.open_terminal();
            if i == 0 {
                self.open_window(Kind::Files, 2, 3, 34, 14);
            }
        }
        if terminals == 0 {
            self.open_window(Kind::Files, 2, 3, 40, 16);
        }
    }

    fn files_enter(&mut self) {
        let name = self.files.line(self.files.sel).to_vec_limited();
        if name.is_empty() {
            return;
        }
        let name_len = self.files.line(self.files.sel).len().min(32);
        let is_dir = name_len > 0 && name[name_len - 1] == b'/';
        if is_dir {
            let mut path = [0u8; 40];
            let mut n = self.files.cwd_len;
            path[..n].copy_from_slice(&self.files.cwd[..n]);
            let component = if name[0] == b'/' { 0 } else { 0 };
            let _ = component;
            if n + name_len <= path.len() {
                path[n..n + name_len].copy_from_slice(&name[..name_len]);
                n += name_len;
                self.files.cwd[..n].copy_from_slice(&path[..n]);
                self.files.cwd_len = n;
                self.files.sel = 0;
                self.files.refresh();
                self.set_status("directory opened");
            }
            return;
        }
        let mut path = [0u8; 40];
        let mut n = self.files.cwd_len;
        path[..n].copy_from_slice(&self.files.cwd[..n]);
        if n + 1 + name_len <= path.len() {
            path[n] = b'/';
            n += 1;
            path[n..n + name_len].copy_from_slice(&name[..name_len]);
            n += name_len;
            if let Ok(p) = core::str::from_utf8(&path[..n]) {
                if self.editor.load(p) {
                    self.open_window(Kind::Editor, 44, 5, 34, 16);
                    self.set_status("loaded into editor");
                } else {
                    self.set_status("cannot read file");
                }
            }
        }
    }

    fn set_status(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let n = bytes.len().min(self.status.len());
        self.status[..n].copy_from_slice(&bytes[..n]);
        self.status_len = n;
    }

    fn status_str(&self) -> &str {
        core::str::from_utf8(&self.status[..self.status_len]).unwrap_or("")
    }

    fn focused_index(&self) -> Option<usize> {
        if self.focus < MAX_WIN && self.windows[self.focus].used {
            Some(self.focus)
        } else {
            None
        }
    }

    fn focused_kind(&self) -> Option<Kind> {
        self.focused_index().map(|i| self.windows[i].kind)
    }

    fn raise(&mut self, index: usize) {
        if index >= MAX_WIN || !self.windows[index].used {
            return;
        }
        self.windows[index].z = self.next_z;
        self.next_z = self.next_z.wrapping_add(1).max(1);
        self.focus = index;
    }

    fn open_window(&mut self, kind: Kind, x: usize, y: usize, w: usize, h: usize) -> usize {
        // Уже открытое уникальное окно поднимаем, а не дублируем.
        if matches!(kind, Kind::Files | Kind::Procs | Kind::Settings | Kind::Help | Kind::Editor) {
            for i in 0..MAX_WIN {
                if self.windows[i].used && self.windows[i].kind == kind {
                    self.raise(i);
                    return i;
                }
            }
        }
        for i in 0..MAX_WIN {
            if !self.windows[i].used {
                let mut title = [0u8; 24];
                let t = kind.title().as_bytes();
                let n = t.len().min(24);
                title[..n].copy_from_slice(&t[..n]);
                self.windows[i] = Window {
                    used: true,
                    kind,
                    x: x.min(W - 10),
                    y: y.min(H - 5),
                    w: w.min(W - x.min(W - 10)),
                    h: h.min(H - y.min(H - 5)),
                    z: self.next_z,
                    title,
                    title_len: n,
                    session: MAX_SESS,
                    minimized: false,
                };
                self.next_z = self.next_z.wrapping_add(1).max(1);
                self.focus = i;
                return i;
            }
        }
        MAX_WIN
    }

    fn close_window(&mut self, index: usize) {
        if index >= MAX_WIN || !self.windows[index].used {
            return;
        }
        let kind = self.windows[index].kind;
        if kind == Kind::Terminal {
            let s = self.windows[index].session;
            if s < MAX_SESS {
                self.close_session(s);
            }
        }
        if kind == Kind::Editor && self.editor.dirty && self.prompt == 0 {
            self.prompt = 1;
            self.prompt_win = index;
            return;
        }
        self.windows[index] = Window::empty();
        if self.focus == index {
            self.focus = MAX_WIN;
            self.focus_next();
        }
        self.screen.mark_all();
    }

    fn focus_next(&mut self) {
        let start = if self.focus < MAX_WIN { self.focus + 1 } else { 0 };
        for step in 0..MAX_WIN {
            let i = (start + step) % MAX_WIN;
            if self.windows[i].used {
                self.focus = i;
                return;
            }
        }
        self.focus = MAX_WIN;
    }

    // --- терминальные сессии -------------------------------------------------

    fn open_terminal(&mut self) -> Option<usize> {
        let slot = (0..MAX_SESS).find(|i| !self.sessions[*i].used)?;
        let (out_r, out_w) = pipe();
        if out_r < 0 || out_w < 0 {
            self.set_status("pipe failed");
            return None;
        }
        let (in_r, in_w) = pipe();
        if in_r < 0 || in_w < 0 {
            self.set_status("pipe failed");
            return None;
        }

        let pid = fork();
        if pid == 0 {
            // Дочерний процесс: stdin и stdout — каналы, затем запуск оболочки.
            dup2(in_r as u64, 0);
            dup2(out_w as u64, 1);
            dup2(out_w as u64, 2);
            close(in_w as u64);
            close(out_r as u64);
            close(in_r as u64);
            close(out_w as u64);
            execve("/bin/ush.elf", "");
            exit(1);
        }
        close(in_r as u64);
        close(out_w as u64);
        if pid < 0 {
            close(out_r as u64);
            close(in_w as u64);
            self.set_status("fork failed");
            return None;
        }

        self.sessions[slot] = Session::empty();
        self.sessions[slot].used = true;
        self.sessions[slot].pid = pid as u32;
        self.sessions[slot].read_fd = out_r;
        self.sessions[slot].write_fd = in_w;
        self.sessions[slot].alive = true;
        self.sessions[slot].clear();

        let index = self.open_window(Kind::Terminal, 4 + slot * 2, 2 + slot, 46, 18);
        if index < MAX_WIN {
            self.windows[index].session = slot;
            let mut title = [0u8; 24];
            let text = b"Terminal ";
            title[..text.len()].copy_from_slice(text);
            title[text.len()] = b'1' + slot as u8;
            self.windows[index].title = title;
            self.windows[index].title_len = text.len() + 1;
        }
        Some(slot)
    }

    fn close_session(&mut self, slot: usize) {
        if slot >= MAX_SESS || !self.sessions[slot].used {
            return;
        }
        let s = &mut self.sessions[slot];
        if s.write_fd >= 0 {
            close(s.write_fd as u64);
        }
        if s.read_fd >= 0 {
            close(s.read_fd as u64);
        }
        if s.alive && s.pid != 0 {
            kill(s.pid as u64, SIGTERM as u64);
        }
        *s = Session::empty();
    }

    fn drain(&mut self, slot: usize) {
        if slot >= MAX_SESS || !self.sessions[slot].used {
            return;
        }
        let mut buf = [0u8; 256];
        let mut rounds = 0;
        loop {
            let fd = self.sessions[slot].read_fd;
            if fd < 0 {
                break;
            }
            let entries = [(POLL_PIPE_READ, fd as u32)];
            let ready = poll(&entries, 0);
            if ready == 0 {
                break;
            }
            let n = read(fd as u64, &mut buf);
            if n < 0 {
                self.sessions[slot].alive = false;
                break;
            }
            if n == 0 {
                self.sessions[slot].alive = false;
                break;
            }
            self.metrics.bytes_out += n as u64;
            self.sessions[slot].feed(&buf[..n as usize]);
            rounds += 1;
            if rounds >= 32 {
                break;
            }
        }
        self.screen.mark_all();
    }

    fn send_to_session(&mut self, slot: usize, bytes: &[u8]) {
        if slot >= MAX_SESS || !self.sessions[slot].used {
            return;
        }
        let fd = self.sessions[slot].write_fd;
        if fd < 0 || !self.sessions[slot].alive {
            return;
        }
        let _ = write(fd as u64, bytes);
    }

    // --- отрисовка -----------------------------------------------------------

    fn draw(&mut self) {
        let bg = (self.theme_bg << 4) | self.theme_text;
        self.screen.clear(bg);
        self.screen.text(1, 0, "RUSTOS desktop", self.theme_bar);
        self.screen.fill(0, 0, W, 1, b' ', self.theme_bar);
        self.screen.text(1, 0, "RUSTOS", self.theme_accent);
        self.screen.text(9, 0, "F2 menu  F1 help", self.theme_bar);

        // Окна по возрастанию z.
        let mut order = [0usize; MAX_WIN];
        let mut count = 0;
        for i in 0..MAX_WIN {
            if self.windows[i].used && !self.windows[i].minimized {
                order[count] = i;
                count += 1;
            }
        }
        for a in 0..count {
            for b in a + 1..count {
                if self.windows[order[b]].z < self.windows[order[a]].z {
                    order.swap(a, b);
                }
            }
        }
        for k in 0..count {
            let index = order[k];
            let focused = self.focus == index;
            self.draw_window(index, focused);
        }

        self.draw_taskbar();
        if self.menu {
            self.draw_menu();
        }
        if self.prompt != 0 {
            self.draw_prompt();
        }
    }

    fn draw_window(&mut self, index: usize, focused: bool) {
        let win = self.windows[index];
        if !win.used || win.w < 4 || win.h < 3 {
            return;
        }
        let attr = (self.theme_bg << 4) | self.theme_text;
        self.screen.frame(win.x, win.y, win.w, win.h, attr, focused);
        // Заголовок.
        let title = win.title_str();
        let max = win.w.saturating_sub(4);
        let shown = &title[..title.len().min(max)];
        self.screen.put(win.x + 2, win.y, b'[', attr);
        self.screen.text(win.x + 3, win.y, shown, if focused { self.theme_accent } else { attr });
        self.screen.put(win.x + 3 + shown.len(), win.y, b']', attr);

        let (cx, cy, cw, ch) = (win.cx(), win.cy(), win.cw(), win.ch());
        if cw == 0 || ch == 0 {
            return;
        }
        // Клиентская область непрозрачна: иначе содержимое нижних окон
        // просвечивает через пустые знакоместа верхнего.
        self.screen.fill(cx, cy, cw, ch, b' ', attr);
        match win.kind {
            Kind::Terminal => {
                let slot = win.session;
                if slot < MAX_SESS && self.sessions[slot].used {
                    let cols = cw.min(SESS_COLS);
                    let rows = ch.min(SESS_ROWS);
                    for row in 0..rows {
                        for col in 0..cols {
                            let b = self.sessions[slot].grid[row * SESS_COLS + col];
                            self.screen.put(cx + col, cy + row, if b == 0 { b' ' } else { b }, attr);
                        }
                    }
                    if focused && self.sessions[slot].alive {
                        let cur_y = cy + self.sessions[slot].cy.min(rows.saturating_sub(1));
                        let cur_x = cx + self.sessions[slot].cx.min(cols.saturating_sub(1));
                        self.screen.put(cur_x, cur_y, b'_', self.theme_accent);
                    }
                } else {
                    self.screen.text(cx, cy, "(session closed)", attr);
                }
            }
            Kind::Files => {
                self.screen.text(cx, cy, self.files.cwd_str(), self.theme_accent);
                let rows = ch.saturating_sub(1);
                let first = if self.files.sel >= rows { self.files.sel + 1 - rows } else { 0 };
                for row in 0..rows {
                    let item = first + row;
                    if item >= self.files.count {
                        break;
                    }
                    let selected = item == self.files.sel;
                    let line = self.files.line(item);
                    if let Ok(text) = core::str::from_utf8(line) {
                        if selected {
                            self.screen.fill(cx, cy + 1 + row, cw, 1, b' ', self.theme_bar);
                            self.screen.text(cx, cy + 1 + row, text, self.theme_bar);
                        } else {
                            self.screen.text(cx, cy + 1 + row, text, attr);
                        }
                    }
                }
            }
            Kind::Editor => {
                let name = self.editor.name_str();
                let label = if self.editor.dirty { "*" } else { " " };
                self.screen.text(cx, cy, label, self.theme_accent);
                self.screen.text(cx + 1, cy, name, self.theme_accent);
                let (crow, ccol) = self.editor.row_col();
                let rows = ch.saturating_sub(1);
                let first = if crow >= rows { crow + 1 - rows } else { 0 };
                let mut line = 0usize;
                let mut col = 0usize;
                for i in 0..self.editor.len {
                    let b = self.editor.buf[i];
                    if line >= first && line - first < rows {
                        let y = cy + 1 + (line - first);
                        if b == b'\n' {
                            line += 1;
                            col = 0;
                            continue;
                        }
                        if col < cw {
                            self.screen.put(cx + col, y, b, attr);
                            col += 1;
                        }
                    } else if b == b'\n' {
                        line += 1;
                        col = 0;
                    } else {
                        col += 1;
                    }
                }
                if focused {
                    let y = cy + 1 + crow.saturating_sub(first);
                    let x = cx + ccol.min(cw.saturating_sub(1));
                    if y < cy + ch {
                        self.screen.put(x, y, b'_', self.theme_accent);
                    }
                }
            }
            Kind::Procs => {
                let rows = ch;
                let first = if self.procs.sel >= rows { self.procs.sel + 1 - rows } else { 0 };
                for row in 0..rows {
                    let item = first + row;
                    let line = self.procs.line(item);
                    if line.is_empty() {
                        break;
                    }
                    if let Ok(text) = core::str::from_utf8(line) {
                        if item == self.procs.sel {
                            self.screen.fill(cx, cy + row, cw, 1, b' ', self.theme_bar);
                            self.screen.text(cx, cy + row, text, self.theme_bar);
                        } else {
                            self.screen.text(cx, cy + row, text, attr);
                        }
                    }
                }
            }
            Kind::Settings => {
                let lines = [
                    "Theme comes from system.toml:",
                    "  desktop.theme_text",
                    "  desktop.theme_background",
                    "  desktop.theme_bar_text",
                    "  desktop.theme_bar_background",
                    "  desktop.theme_accent",
                    "  desktop.startup_terminals",
                    "",
                    "Session state is not persisted:",
                    "window positions and buffers",
                    "live only in this process.",
                ];
                for (row, text) in lines.iter().enumerate() {
                    if row >= ch {
                        break;
                    }
                    self.screen.text(cx, cy + row, text, attr);
                }
            }
            Kind::Help => {
                let lines = [
                    "F1  help        F2  menu",
                    "F3  files       F4  editor",
                    "F5  processes   F6  settings",
                    "Ctrl+N new terminal",
                    "Ctrl+W close window",
                    "F7 move  F8 resize  F9 minimize",
                    "Ctrl+S save (editor)",
                    "Tab  next window",
                    "Arrows navigate, Enter opens",
                    "Esc  close menu / cancel",
                    "",
                    "Terminal windows are real",
                    "processes over pipes.",
                ];
                for (row, text) in lines.iter().enumerate() {
                    if row >= ch {
                        break;
                    }
                    self.screen.text(cx, cy + row, text, attr);
                }
            }
        }
    }

    fn draw_taskbar(&mut self) {
        let y = H - 2;
        self.screen.fill(0, y, W, 1, b' ', self.theme_bar);
        let mut x = 1usize;
        for i in 0..MAX_WIN {
            if !self.windows[i].used {
                continue;
            }
            let focused = self.focus == i && !self.windows[i].minimized;
            let label = self.windows[i].title_str();
            let mut buf = [0u8; 20];
            let open = if self.windows[i].minimized { b'-' } else { b'[' };
            buf[0] = if focused { open } else { b' ' };
            let n = label.len().min(14);
            buf[1..1 + n].copy_from_slice(&label.as_bytes()[..n]);
            buf[1 + n] = if focused { b']' } else { b' ' };
            if let Ok(text) = core::str::from_utf8(&buf[..n + 2]) {
                self.screen.text(x, y, text, if focused { self.theme_accent } else { self.theme_bar });
                x += n + 3;
            }
            if x > W - 16 {
                break;
            }
        }
    }

    fn draw_status(&mut self) {
        let y = H - 1;
        self.screen.fill(0, y, W, 1, b' ', self.theme_bar);
        let mut text = [0u8; 64];
        let n = self.status_len.min(48);
        text[..n].copy_from_slice(&self.status[..n]);
        if let Ok(status) = core::str::from_utf8(&text[..n]) {
            self.screen.text(1, y, status, self.theme_bar);
        }
        if config::DESKTOP_CLOCK {
            let ms = time_ms();
            let secs = ms / 1000;
            let mut clock = [b'0'; 8];
            clock[2] = b':';
            clock[5] = b':';
            clock[0] = b'0' + ((secs / 36000) % 10) as u8;
            clock[1] = b'0' + ((secs / 3600) % 10) as u8;
            clock[3] = b'0' + ((secs / 600) % 6) as u8;
            clock[4] = b'0' + ((secs / 60) % 10) as u8;
            clock[6] = b'0' + ((secs / 10) % 6) as u8;
            clock[7] = b'0' + (secs % 10) as u8;
            if let Ok(text) = core::str::from_utf8(&clock) {
                self.screen.text(W - 10, y, text, self.theme_bar);
            }
        }
    }

    fn draw_menu(&mut self) {
        let items = [
            "Terminal",
            "Files",
            "Editor",
            "Processes",
            "Settings",
            "Help",
        ];
        let w = 22;
        let h = items.len() + 2;
        let x = 2;
        let y = 2;
        let attr = (self.theme_bg << 4) | self.theme_text;
        self.screen.fill(x, y, w, h, b' ', attr);
        self.screen.frame(x, y, w, h, attr, true);
        self.screen.text(x + 2, y, "[menu]", self.theme_accent);
        for (i, item) in items.iter().enumerate() {
            let selected = i == self.menu_sel;
            if selected {
                self.screen.fill(x + 1, y + 1 + i, w - 2, 1, b' ', self.theme_bar);
                self.screen.text(x + 2, y + 1 + i, item, self.theme_bar);
            } else {
                self.screen.text(x + 2, y + 1 + i, item, attr);
            }
        }
    }

    fn draw_prompt(&mut self) {
        let w = 46;
        let h = 5;
        let x = (W - w) / 2;
        let y = (H - h) / 2;
        let attr = (self.theme_bg << 4) | self.theme_text;
        self.screen.fill(x, y, w, h, b' ', attr);
        self.screen.frame(x, y, w, h, attr, true);
        self.screen.text(x + 2, y, "[unsaved]", self.theme_accent);
        self.screen.text(x + 2, y + 1, "Save changes before closing?", attr);
        self.screen.text(x + 2, y + 2, "y - save   n - discard   Esc - cancel", attr);
    }

    // --- ввод ----------------------------------------------------------------

    fn on_key(&mut self, key: u8) {
        self.metrics.keys += 1;

        if self.prompt != 0 {
            match key {
                b'y' | b'Y' => {
                    let n = self.editor.save();
                    if n >= 0 {
                        self.set_status("saved");
                        let win = self.prompt_win;
                        self.prompt = 0;
                        self.close_window(win);
                    } else {
                        self.set_status("save failed");
                    }
                }
                b'n' | b'N' => {
                    self.editor.dirty = false;
                    let win = self.prompt_win;
                    self.prompt = 0;
                    self.close_window(win);
                }
                0x1B => self.prompt = 0,
                _ => {}
            }
            self.screen.mark_all();
            return;
        }

        // Глобальные сочетания.
        match key {
            KEY_F2 => {
                self.menu = !self.menu;
                self.screen.mark_all();
                return;
            }
            KEY_F1 => {
                self.open_window(Kind::Help, 20, 4, 44, 16);
                self.screen.mark_all();
                return;
            }
            KEY_F3 => {
                self.files.refresh();
                self.open_window(Kind::Files, 2, 3, 34, 14);
                self.screen.mark_all();
                return;
            }
            KEY_F4 => {
                if self.editor.name_len == 0 {
                    self.editor.load("/mnt/note.txt");
                }
                self.open_window(Kind::Editor, 44, 5, 34, 16);
                self.screen.mark_all();
                return;
            }
            KEY_F5 => {
                self.procs.refresh();
                self.open_window(Kind::Procs, 30, 6, 44, 14);
                self.screen.mark_all();
                return;
            }
            KEY_F6 => {
                self.open_window(Kind::Settings, 24, 6, 40, 14);
                self.screen.mark_all();
                return;
            }
            KEY_F7 => {
                self.mode = if self.mode == 1 { 0 } else { 1 };
                self.set_status("move mode: arrows move, Esc/Enter done");
                self.screen.mark_all();
                return;
            }
            KEY_F8 => {
                self.mode = if self.mode == 2 { 0 } else { 2 };
                self.set_status("resize mode: arrows resize, Esc/Enter done");
                self.screen.mark_all();
                return;
            }
            KEY_F9 => {
                if let Some(i) = self.focused_index() {
                    self.windows[i].minimized = !self.windows[i].minimized;
                    if self.windows[i].minimized {
                        self.focus_next();
                    }
                }
                self.screen.mark_all();
                return;
            }
            0x0E | 0x14 => {
                // Ctrl+N (0x0E) — основная привязка; 0x14 оставлен как синоним,
                // но по последовательному каналу он может трактоваться как XOFF.
                self.open_terminal();
                self.screen.mark_all();
                return;
            }
            0x17 => {
                if let Some(i) = self.focused_index() {
                    self.close_window(i);
                }
                self.screen.mark_all();
                return;
            }
            0x11 => {
                // Выход в диагностическую оболочку: экран возвращаем консоли.
                screen_quiet(false);
                exit(0);
            }
            0x19 => {
                // Метрики в последовательный порт: измеряемые величины, а не ощущения.
                print("metrics: startup=");
                print_i64(self.metrics.startup_ms as i64);
                print("ms polls=");
                print_i64(self.metrics.polls as i64);
                print(" keys=");
                print_i64(self.metrics.keys as i64);
                print(" frames=");
                print_i64(self.metrics.frames as i64);
                print(" screen_calls=");
                print_i64(self.metrics.screen_calls as i64);
                print(" rows=");
                print_i64(self.metrics.rows_sent as i64);
                print(" bytes_out=");
                print_i64(self.metrics.bytes_out as i64);
                print("\n");
                return;
            }
            0x04 => {
                // Снимок экрана в текстовом виде: нужен для проверок по serial.
                let mut dump = [0u8; 2048];
                let n = screen_dump(&mut dump);
                if n > 0 {
                    write(1, &dump[..n as usize]);
                }
                print("[desktop-dump]\n");
                return;
            }
            b'\t' => {
                self.focus_next();
                self.screen.mark_all();
                return;
            }
            _ => {}
        }

        if self.mode != 0 {
            match key {
                KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT => {
                    if let Some(i) = self.focused_index() {
                        let win = &mut self.windows[i];
                        match (self.mode, key) {
                            (1, KEY_UP) => win.y = win.y.saturating_sub(1),
                            (1, KEY_DOWN) => win.y = (win.y + 1).min(H - 4),
                            (1, KEY_LEFT) => win.x = win.x.saturating_sub(1),
                            (1, KEY_RIGHT) => win.x = (win.x + 1).min(W - 12),
                            (2, KEY_UP) => win.h = win.h.saturating_sub(1).max(3),
                            (2, KEY_DOWN) => win.h = (win.h + 1).min(H - win.y - 1),
                            (2, KEY_LEFT) => win.w = win.w.saturating_sub(1).max(6),
                            (2, KEY_RIGHT) => win.w = (win.w + 1).min(W - win.x - 1),
                            _ => {}
                        }
                    }
                }
                0x1B | b'\n' => self.mode = 0,
                _ => {}
            }
            self.screen.mark_all();
            return;
        }

        if self.mode != 0 {
            match key {
                KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT => {
                    if let Some(i) = self.focused_index() {
                        let win = &mut self.windows[i];
                        match (self.mode, key) {
                            (1, KEY_UP) => win.y = win.y.saturating_sub(1),
                            (1, KEY_DOWN) => win.y = (win.y + 1).min(H - 4),
                            (1, KEY_LEFT) => win.x = win.x.saturating_sub(1),
                            (1, KEY_RIGHT) => win.x = (win.x + 1).min(W - 12),
                            (2, KEY_UP) => win.h = win.h.saturating_sub(1).max(3),
                            (2, KEY_DOWN) => win.h = (win.h + 1).min(H - win.y - 1),
                            (2, KEY_LEFT) => win.w = win.w.saturating_sub(1).max(6),
                            (2, KEY_RIGHT) => win.w = (win.w + 1).min(W - win.x - 1),
                            _ => {}
                        }
                    }
                }
                0x1B | b'\n' => self.mode = 0,
                _ => {}
            }
            self.screen.mark_all();
            return;
        }

        if self.menu {
            match key {
                KEY_UP => {
                    if self.menu_sel > 0 {
                        self.menu_sel -= 1;
                    }
                }
                KEY_DOWN => {
                    if self.menu_sel + 1 < 6 {
                        self.menu_sel += 1;
                    }
                }
                b'\n' => {
                    self.menu = false;
                    self.menu_action(self.menu_sel);
                }
                0x1B => self.menu = false,
                _ => {}
            }
            self.screen.mark_all();
            return;
        }

        let Some(index) = self.focused_index() else {
            return;
        };
        let kind = self.windows[index].kind;
        match kind {
            Kind::Terminal => {
                let slot = self.windows[index].session;
                let mut bytes = [0u8; 8];
                let mut n = 0;
                match key {
                    b'\n' => {
                        bytes[0] = b'\n';
                        n = 1;
                    }
                    0x08 | 0x7F => {
                        bytes[0] = 0x08;
                        n = 1;
                    }
                    KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT | KEY_PGUP | KEY_PGDN => {
                        bytes[0] = key;
                        n = 1;
                    }
                    k if k >= 0x20 => {
                        bytes[0] = k;
                        n = 1;
                    }
                    _ => {}
                }
                if n > 0 {
                    self.send_to_session(slot, &bytes[..n]);
                }
            }
            Kind::Files => match key {
                KEY_UP => {
                    if self.files.sel > 0 {
                        self.files.sel -= 1;
                    }
                }
                KEY_DOWN => {
                    if self.files.sel + 1 < self.files.count {
                        self.files.sel += 1;
                    }
                }
                b'\n' => self.files_enter(),
                b'r' => {
                    self.files.refresh();
                    self.set_status("reloaded");
                }
                _ => {}
            },
            Kind::Procs => match key {
                KEY_UP => {
                    if self.procs.sel > 0 {
                        self.procs.sel -= 1;
                    }
                }
                KEY_DOWN => {
                    if self.procs.sel + 1 < self.procs.count() {
                        self.procs.sel += 1;
                    }
                }
                b'r' => {
                    self.procs.refresh();
                    self.set_status("process list refreshed");
                }
                b'k' => {
                    if let Some(pid) = self.procs.selected_pid() {
                        let r = kill(pid as u64, SIGTERM as u64);
                        if r < 0 {
                            self.set_status("kill failed");
                        } else {
                            self.set_status("process terminated");
                            self.procs.refresh();
                        }
                    }
                }
                _ => {}
            },
            Kind::Editor => match key {
                0x13 => {
                    let n = self.editor.save();
                    if n >= 0 {
                        self.set_status("saved");
                    } else {
                        self.set_status("save failed");
                    }
                }
                b'\n' => self.editor.insert(b'\n'),
                0x08 | 0x7F => self.editor.backspace(),
                KEY_LEFT => self.editor.left(),
                KEY_RIGHT => self.editor.right(),
                KEY_UP => self.editor.up(),
                KEY_DOWN => self.editor.down(),
                k if k >= 0x20 && k < 0x7F => self.editor.insert(k),
                _ => {}
            },
            Kind::Settings | Kind::Help => {}
        }
        self.screen.mark_all();
    }

    fn menu_action(&mut self, sel: usize) {
        match sel {
            0 => {
                let _ = self.open_terminal();
            }
            1 => {
                self.files.refresh();
                let _ = self.open_window(Kind::Files, 2, 3, 34, 14);
            }
            2 => {
                if self.editor.name_len == 0 {
                    self.editor.load("/mnt/docs/readme");
                }
                let _ = self.open_window(Kind::Editor, 44, 5, 34, 16);
            }
            3 => {
                self.procs.refresh();
                let _ = self.open_window(Kind::Procs, 30, 6, 44, 14);
            }
            4 => {
                let _ = self.open_window(Kind::Settings, 24, 6, 40, 14);
            }
            5 => {
                let _ = self.open_window(Kind::Help, 20, 4, 44, 16);
            }
            _ => {}
        }
        self.screen.mark_all();
    }

    /// Один цикл обработки событий: ждём ввод или вывод сессий, затем рисуем.
    fn step(&mut self) {
        let mut entries = [(POLL_CONSOLE, 0u32); 1 + MAX_SESS];
        let mut ids = [usize::MAX; 1 + MAX_SESS];
        let mut n = 1usize;
        for i in 0..MAX_SESS {
            if self.sessions[i].used && self.sessions[i].alive && self.sessions[i].read_fd >= 0 {
                entries[n] = (POLL_PIPE_READ, self.sessions[i].read_fd as u32);
                ids[n] = i;
                n += 1;
            }
        }
        let mask = poll(&entries[..n], 250);
        self.metrics.polls += 1;

        if mask & 1 != 0 {
            let key = readkey();
            self.on_key(key);
        }
        for slot in 1..n {
            if mask & (1 << slot) != 0 {
                let idx = ids[slot];
                if idx != usize::MAX {
                    self.drain(idx);
                }
            }
        }
        // Часы и статус обновляются по таймауту или после событий.
        self.draw();
        self.draw_status();
        let calls = self.screen.flush();
        self.metrics.screen_calls += calls as u64;
        self.metrics.rows_sent += calls as u64;
        self.metrics.frames += 1;
    }
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let (rows, cols) = screen_info();
    if rows < H || cols < W {
        print("udesktop: needs an 80x25 text screen\n");
        exit(1);
    }

    let desktop = unsafe { &mut DESKTOP };
    let started = time_ms();
    desktop.init();
    desktop.draw();
    desktop.draw_status();
    desktop.screen.flush();
    desktop.metrics.startup_ms = time_ms().saturating_sub(started);
    desktop.set_status("desktop ready: F1 help, F2 menu, Ctrl+N terminal");
    // Маркер для автотестов: экран теперь принадлежит рабочему столу.
    print("[desktop ready]\n");

    loop {
        desktop.step();
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // Экран возвращаем консоли, чтобы паника была видна.
    screen_quiet(false);
    print("udesktop: panic\n");
    exit(-1);
}
