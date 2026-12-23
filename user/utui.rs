//! utui — графический рабочий стол pizd OS.
//!
//! Экран принадлежит этому процессу: он пишет пиксели прямо в отображённый
//! framebuffer. Ядро даёт режим, ввод, процессы, каналы и реальные счётчики;
//! окна, композиция, акрил, приложения и точечные изображения живут здесь.
//!
//! Терминальные окна — настоящие процессы через два канала. Файлы и редактор
//! работают с настоящей файловой системой. Никаких нарисованных «кнопок» на
//! статичной картинке: каждая поверхность — живой элемент.

#![no_std]
#![no_main]

mod gfx;
mod desktop_geom;
mod uobj;
mod usys;

mod config {
    include!("../build/sysconf_gen.rs");
}

use core::panic::PanicInfo;
use gfx::*;
use usys::*;

const W: i32 = 1280;
const H: i32 = 800;
const TOPBAR: i32 = 44;

const MAX_WIN: usize = 8;
const MAX_SESS: usize = 4;
const TERM_COLS: usize = 120;
const TERM_ROWS: usize = 40;
const EDIT_CAP: usize = 4096;
const LIST_CAP: usize = 2048;
const PS_CAP: usize = 2048;

// Клавиши, которые ядро отдаёт отдельными кодами.
const KEY_UP: u8 = 0x80;
const KEY_DOWN: u8 = 0x81;
const KEY_LEFT: u8 = 0x82;
const KEY_RIGHT: u8 = 0x83;
const KEY_F1: u8 = 0x90;
const KEY_F2: u8 = 0x91;
const KEY_F3: u8 = 0x92;
const KEY_F4: u8 = 0x93;
const KEY_F5: u8 = 0x94;
const KEY_F6: u8 = 0x95;
const KEY_F7: u8 = 0x96;
const KEY_F8: u8 = 0x97;
const KEY_F9: u8 = 0x98;

// Шрифтовые буферы. Данные лежат в RamFS, копируются один раз при старте.
static mut MONO_BUF: [u8; 32768] = [0; 32768];
static mut MONO16_BUF: [u8; 46000] = [0; 46000];
static mut SANS_BUF: [u8; 80000] = [0; 80000];
static mut SANS22_BUF: [u8; 115000] = [0; 115000];
static mut SANS30_BUF: [u8; 210000] = [0; 210000];
static mut DISPLAY_BUF: [u8; 700000] = [0; 700000];
static mut OBJ_BUF: [u8; uobj::BYTES] = [0; uobj::BYTES];

struct Fonts {
    mono: Option<Font<'static>>,
    sans: Option<Font<'static>>,
    sans30: Option<Font<'static>>,
    display: Option<Font<'static>>,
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
            Kind::Terminal => "Терминал",
            Kind::Files => "Файлы",
            Kind::Editor => "Редактор",
            Kind::Procs => "Процессы",
            Kind::Settings => "Настройки",
            Kind::Help => "Справка",
        }
    }
}

#[derive(Copy, Clone)]
struct Window {
    used: bool,
    kind: Kind,
    r: Rect,
    z: u8,
    session: usize,
    minimized: bool,
    restore: Option<Rect>,
    title: [u8; 32],
    title_len: usize,
}

impl Window {
    const fn empty() -> Self {
        Self {
            used: false,
            kind: Kind::Help,
            r: Rect::new(0, 0, 0, 0),
            z: 0,
            session: 0,
            minimized: false,
            restore: None,
            title: [0; 32],
            title_len: 0,
        }
    }
    fn title_str(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len]).unwrap_or("")
    }
    fn set_title(&mut self, s: &str) {
        let n = s.len().min(self.title.len());
        self.title[..n].copy_from_slice(&s.as_bytes()[..n]);
        self.title_len = n;
    }
}

struct Session {
    used: bool,
    pid: u32,
    read_fd: i64,
    write_fd: i64,
    alive: bool,
    grid: [u8; TERM_COLS * TERM_ROWS],
    cx: usize,
    cy: usize,
}

impl Session {
    const fn empty() -> Self {
        Self {
            used: false,
            pid: 0,
            read_fd: -1,
            write_fd: -1,
            alive: false,
            grid: [b' '; TERM_COLS * TERM_ROWS],
            cx: 0,
            cy: 0,
        }
    }
    fn clear(&mut self) {
        self.grid = [b' '; TERM_COLS * TERM_ROWS];
        self.cx = 0;
        self.cy = 0;
    }
    fn scroll(&mut self) {
        self.grid.copy_within(TERM_COLS.., 0);
        let last = (TERM_ROWS - 1) * TERM_COLS;
        self.grid[last..last + TERM_COLS].fill(b' ');
        self.cy = TERM_ROWS - 1;
    }
    fn put(&mut self, ch: u8) {
        if self.cy >= TERM_ROWS {
            self.scroll();
        }
        self.grid[self.cy * TERM_COLS + self.cx] = ch;
        self.cx += 1;
        if self.cx >= TERM_COLS {
            self.newline();
        }
    }
    fn newline(&mut self) {
        self.cx = 0;
        self.cy += 1;
        if self.cy >= TERM_ROWS {
            self.scroll();
        }
    }
    fn backspace(&mut self) {
        if self.cx > 0 {
            self.cx -= 1;
            self.grid[self.cy * TERM_COLS + self.cx] = b' ';
        }
    }
    fn feed(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            match b {
                b'\n' => self.newline(),
                b'\r' => self.cx = 0,
                0x08 => self.backspace(),
                0x1B => {
                    i += 1;
                    if i < bytes.len() && bytes[i] == b'[' {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                            i += 1;
                        }
                    }
                }
                0x07 => {}
                b if b >= 0x20 && b < 0x7F => self.put(b),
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
    name: [u8; 48],
    name_len: usize,
    dirty: bool,
}

impl Editor {
    const fn empty() -> Self {
        Self {
            buf: [0; EDIT_CAP],
            len: 0,
            cursor: 0,
            name: [0; 48],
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
        let b = path.as_bytes();
        let take = b.len().min(self.name.len());
        self.name[..take].copy_from_slice(&b[..take]);
        self.name_len = take;
        self.dirty = false;
        true
    }
    fn save(&mut self) -> i64 {
        let path = self.name_str();
        if path.is_empty() {
            return -1;
        }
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
    fn line_bounds(&self, at: usize) -> (usize, usize) {
        let mut s = at;
        while s > 0 && self.buf[s - 1] != b'\n' {
            s -= 1;
        }
        let mut e = at;
        while e < self.len && self.buf[e] != b'\n' {
            e += 1;
        }
        (s, e)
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
    fn up(&mut self) {
        let (s, _) = self.line_bounds(self.cursor);
        if s == 0 {
            return;
        }
        let col = self.cursor - s;
        let (ps, pe) = self.line_bounds(s - 1);
        self.cursor = (ps + col).min(pe);
    }
    fn down(&mut self) {
        let (s, e) = self.line_bounds(self.cursor);
        if e >= self.len {
            return;
        }
        let col = self.cursor - s;
        let (ns, ne) = self.line_bounds(e + 1);
        self.cursor = (ns + col).min(ne);
    }
    fn row_col(&self) -> (usize, usize) {
        let (s, _) = self.line_bounds(self.cursor);
        let row = self.buf[..s].iter().filter(|b| **b == b'\n').count();
        (row, self.cursor - s)
    }
}

struct Files {
    text: [u8; LIST_CAP],
    len: usize,
    starts: [u16; 64],
    count: usize,
    sel: usize,
    cwd: [u8; 64],
    cwd_len: usize,
    error: i64,
}

impl Files {
    const fn empty() -> Self {
        Self {
            text: [0; LIST_CAP],
            len: 0,
            starts: [0; 64],
            count: 0,
            sel: 0,
            cwd: [0; 64],
            cwd_len: 0,
            error: 0,
        }
    }
    fn cwd_str(&self) -> &str {
        if self.cwd_len == 0 {
            "/"
        } else {
            core::str::from_utf8(&self.cwd[..self.cwd_len]).unwrap_or("/")
        }
    }
    fn set_cwd(&mut self, p: &str) {
        let b = p.as_bytes();
        let n = b.len().min(self.cwd.len());
        self.cwd[..n].copy_from_slice(&b[..n]);
        self.cwd_len = n;
        self.sel = 0;
    }
    fn refresh(&mut self) {
        let mut path = [0u8; 64];
        let n = self.cwd_len;
        path[..n].copy_from_slice(&self.cwd[..n]);
        let cwd = if n == 0 {
            "/"
        } else {
            core::str::from_utf8(&path[..n]).unwrap_or("/")
        };
        let r = list(cwd, &mut self.text);
        self.error = if r < 0 { r } else { 0 };
        self.len = if r > 0 { r as usize } else { 0 };
        self.count = 0;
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
    fn line(&self, i: usize) -> &[u8] {
        if i >= self.count {
            return b"";
        }
        let s = self.starts[i] as usize;
        let mut e = if i + 1 < self.count {
            self.starts[i + 1] as usize - 1
        } else {
            self.len
        };
        e = e.min(self.len);
        // Последняя строка листинга тоже заканчивается '\n'; без среза имя
        // каталога получало перевод строки и не открывалось.
        if e > s && self.text[e - 1] == b'\n' {
            e -= 1;
        }
        if e > s && self.text[e - 1] == b'\r' {
            e -= 1;
        }
        &self.text[s..e]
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
    fn line(&self, i: usize) -> &[u8] {
        let mut seen = 0;
        let mut start = 0;
        for k in 0..self.len {
            if self.text[k] == b'\n' {
                if seen == i {
                    return &self.text[start..k];
                }
                seen += 1;
                start = k + 1;
            }
        }
        if seen == i && start < self.len {
            return &self.text[start..self.len];
        }
        b""
    }
    fn count(&self) -> usize {
        self.text[..self.len].iter().filter(|b| **b == b'\n').count() + 1
    }
    fn selected_pid(&self) -> Option<u32> {
        let line = self.line(self.sel);
        let s = core::str::from_utf8(line).ok()?;
        let pid: u32 = s.split_whitespace().next()?.parse().ok()?;
        if pid == 0 {
            None
        } else {
            Some(pid)
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum View {
    Hub,
    Desktop,
}

struct Metrics {
    startup_ms: u64,
    frames: u64,
    full: u64,
    partial: u64,
    keys: u64,
    last_latency_ms: u64,
    pixels: u64,
    draw_ms: u64,
    t_bg: u64,
    t_win: u64,
    t_bar: u64,
    t_term: u64,
    t_files: u64,
    t_editor: u64,
    t_procs: u64,
}

impl Metrics {
    const fn new() -> Self {
        Self {
            startup_ms: 0,
            frames: 0,
            full: 0,
            partial: 0,
            keys: 0,
            last_latency_ms: 0,
            pixels: 0,
            draw_ms: 0,
            t_bg: 0,
            t_win: 0,
            t_bar: 0,
            t_term: 0,
            t_files: 0,
            t_editor: 0,
            t_procs: 0,
        }
    }
}

struct Desktop {
    windows: [Window; MAX_WIN],
    sessions: [Session; MAX_SESS],
    focus: usize,
    next_z: u8,
    pointer_x: i32,
    pointer_y: i32,
    pointer_buttons: u32,
    pointer_saved: [u32; 18 * 26],
    pointer_drawn: bool,
    drag_win: usize,
    drag_edges: u8,
    drag_x: i32,
    drag_y: i32,
    drag_rect: Rect,
    last_click: u64,
    last_click_win: usize,
    view: View,
    launcher: bool,
    launcher_sel: usize,
    launcher_query: [u8; 24],
    launcher_len: usize,
    files: Files,
    editor: Editor,
    procs: Procs,
    prompt: u8,
    prompt_win: usize,
    mode: u8,
    status: [u8; 96],
    status_len: usize,
    metrics: Metrics,
    prev_idle: u64,
    prev_total: u64,
    cpu_permille: i64,
    last_clock: u32,
    show_metrics: bool,
    object_loaded: bool,
    toast: [u8; 80],
    toast_len: usize,
    toast_until: u64,
    /// PID детей, которых нужно собрать не блокируя UI.
    reap: [u32; MAX_SESS * 2],
    reap_len: usize,
}

static mut DESKTOP: Desktop = Desktop {
    windows: [Window::empty(); MAX_WIN],
    sessions: [
        Session::empty(),
        Session::empty(),
        Session::empty(),
        Session::empty(),
    ],
    focus: MAX_WIN,
    next_z: 1,
    pointer_x: 640,
    pointer_y: 400,
    pointer_buttons: 0,
    pointer_saved: [0; 18 * 26],
    pointer_drawn: false,
    drag_win: MAX_WIN,
    drag_edges: 0,
    drag_x: 0,
    drag_y: 0,
    drag_rect: Rect::new(0,0,0,0),
    last_click: 0,
    last_click_win: MAX_WIN,
    view: View::Desktop,
    launcher: false,
    launcher_sel: 0,
    launcher_query: [0; 24],
    launcher_len: 0,
    files: Files::empty(),
    editor: Editor::empty(),
    procs: Procs::empty(),
    prompt: 0,
    prompt_win: MAX_WIN,
    mode: 0,
    status: [0; 96],
    status_len: 0,
    metrics: Metrics::new(),
    prev_idle: 0,
    prev_total: 0,
    cpu_permille: 0,
    last_clock: 0xFFFF_FFFF,
    show_metrics: false,
    object_loaded: false,
    toast: [0; 80],
    toast_len: 0,
    toast_until: 0,
    reap: [0; MAX_SESS * 2],
    reap_len: 0,
};

static mut CANVAS: Canvas = Canvas::new(core::ptr::null_mut(), 0, 0, 0);

struct Ui<'a> {
    cv: &'a mut Canvas,
    fonts: &'a Fonts,
    d: &'a mut Desktop,
}

impl<'a> Ui<'a> {
    fn pointer_hide(&mut self) {
        if !self.d.pointer_drawn { return; }
        for y in 0..26 { for x in 0..18 {
            self.cv.put(self.d.pointer_x + x, self.d.pointer_y + y, self.d.pointer_saved[(y*18+x) as usize]);
        } }
        self.d.pointer_drawn = false;
    }

    fn pointer_show(&mut self) {
        if self.d.pointer_drawn { return; }
        for y in 0..26 { for x in 0..18 {
            self.d.pointer_saved[(y*18+x) as usize] = self.cv.get(self.d.pointer_x+x, self.d.pointer_y+y);
        } }
        // Black outline remains visible against both the moon and dark windows.
        for y in 0..23 { for x in 0..16 {
            let shape = if y < 17 { x <= y*3/4 } else { (5..=9).contains(&x) && y < 23 };
            if shape {
                let border = x == 0 || (y < 17 && x >= y*3/4-1) || y == 22 || (y>=17 && (x==5 || x==9));
                self.cv.put(self.d.pointer_x+x, self.d.pointer_y+y, if border { 0 } else { C_STRONG });
            }
        } }
        self.d.pointer_drawn = true;
    }

    fn draw_taskbar(&mut self) {
        self.cv.fill(Rect::new(0, H-42, W, 42), C_BASE);
        self.cv.hline(0, W, H-42, C_QUIET);
        let mut slot = 0;
        for i in 0..MAX_WIN {
            let win = self.d.windows[i];
            if !win.used { continue; }
            let r = Rect::new(12+slot*154, H-36, 148, 30);
            let is_focus = self.d.focus==i && !win.minimized && self.d.view==View::Desktop;
            self.cv.fill(r, if is_focus { C_HOVER } else { C_SURFACE });
            self.cv.rect(r, if is_focus { C_CONTROL } else { C_QUIET });
            self.mono_text(r.x+10, r.y+9, win.kind.title(), if win.minimized { C_MUTED } else { C_TEXT });
            if !win.minimized {
                let seam = if is_focus { C_BRAND } else { C_GOLD };
                self.cv.fill(Rect::new(r.x+1, r.y+r.h-3, r.w-2, 2), seam);
            }
            slot += 1;
        }
    }

    fn maximize(&mut self, i: usize) {
        let w = &mut self.d.windows[i];
        if let Some(r) = w.restore.take() { w.r = clamp_rect(r); }
        else { w.restore = Some(w.r); w.r = desktop_geom::WORK; }
    }

    fn on_mouse(&mut self, dx: i32, dy: i32, buttons: u32) -> bool {
        self.d.pointer_x = self.d.pointer_x.saturating_add(dx).clamp(0,W-1);
        self.d.pointer_y = self.d.pointer_y.saturating_add(dy).clamp(0,H-1);
        let x = self.d.pointer_x;
        let y = self.d.pointer_y;
        let press = buttons & 1 != 0 && self.d.pointer_buttons & 1 == 0;
        self.d.pointer_buttons = buttons;
        if buttons & 1 == 0 { self.d.drag_win = MAX_WIN; }
        if self.d.drag_win < MAX_WIN && buttons & 1 != 0 {
            let i = self.d.drag_win;
            let r = self.d.drag_rect;
            let dx = x - self.d.drag_x;
            let dy = y - self.d.drag_y;
            self.d.windows[i].r = if self.d.drag_edges == 0 {
                clamp_rect(Rect::new(r.x+dx,r.y+dy,r.w,r.h))
            } else { desktop_geom::resize(r,self.d.drag_edges,dx,dy) };
            return dx != 0 || dy != 0;
        }
        if !press { return false; }
        if self.d.prompt != 0 {
            let px = (W-460)/2;
            let py = (H-190)/2;
            if (py+112..py+146).contains(&y) {
                if (px+16..px+148).contains(&x) { self.on_key(b'y'); }
                else if (px+160..px+300).contains(&x) { self.on_key(b'n'); }
                else if (px+312..px+444).contains(&x) { self.on_key(0x1b); }
            }
            return true;
        }
        if self.d.launcher {
            let filter = self.launcher_filter();
            let mut row = 0;
            for k in 0..LAUNCH_ITEMS.len() {
                if !filter[k] { continue; }
                if Rect::new(394,213+row*34,492,30).contains(x,y) {
                    self.d.launcher = false;
                    self.launcher_action(k);
                    return true;
                }
                row += 1;
            }
            if !Rect::new(380,120,520,380).contains(x,y) { self.d.launcher=false; }
            return true;
        }
        if y < TOPBAR {
            if x < 152 { self.d.launcher=true; self.d.launcher_len=0; }
            else if x < 238 { self.d.view=View::Hub; }
            else if x < 334 { self.launcher_action(2); }
            else if x < 458 { self.launcher_action(1); }
            return true;
        }
        if y >= H-42 {
            let mut slot = 0;
            for i in 0..MAX_WIN {
                if !self.d.windows[i].used { continue; }
                if Rect::new(12+slot*154,H-36,148,30).contains(x,y) {
                    if self.d.focus==i && !self.d.windows[i].minimized && self.d.view==View::Desktop {
                        self.d.windows[i].minimized=true; self.focus_next();
                    } else { self.d.windows[i].minimized=false; self.d.view=View::Desktop; self.raise(i); }
                    return true;
                }
                slot += 1;
            }
            return false;
        }
        if self.d.view==View::Hub {
            if Rect::new(W-360,64,150,34).contains(x,y) { self.launcher_action(2); }
            else if Rect::new(W-196,64,160,34).contains(x,y) { self.launcher_action(5); }
            return true;
        }
        let hit = (0..MAX_WIN).filter(|i| self.d.windows[*i].used && !self.d.windows[*i].minimized && self.d.windows[*i].r.contains(x,y)).max_by_key(|i| self.d.windows[*i].z);
        let Some(i) = hit else { self.d.focus=MAX_WIN; return true; };
        self.raise(i);
        let r = self.d.windows[i].r;
        let now = time_ms();
        let double = self.d.last_click_win==i && now.saturating_sub(self.d.last_click)<400 && (x-self.d.drag_x).abs()<5 && (y-self.d.drag_y).abs()<5;
        self.d.last_click = now;
        self.d.last_click_win = i;
        self.d.drag_x = x;
        self.d.drag_y = y;
        if y < r.y+34 && x >= r.x+r.w-96 {
            if x >= r.x+r.w-32 { self.close_window(i); }
            else if x >= r.x+r.w-64 { self.maximize(i); }
            else { self.d.windows[i].minimized=true; self.focus_next(); }
            return true;
        }
        let edges = if self.d.windows[i].restore.is_none() {
            (if x<r.x+6 {1} else {0}) | (if x>=r.x+r.w-8 {2} else {0}) |
            (if y<r.y+5 {4} else {0}) | (if y>=r.y+r.h-8 {8} else {0})
        } else { 0 };
        if edges!=0 || y < r.y+34 {
            if double && y<r.y+34 { self.maximize(i); }
            else if self.d.windows[i].restore.is_none() {
                self.d.drag_win=i; self.d.drag_edges=edges; self.d.drag_rect=r;
            }
            return true;
        }
        let c = Rect::new(r.x+1,r.y+35,r.w-2,r.h-36);
        let (cw,lh) = self.cell_metrics();
        match self.d.windows[i].kind {
            Kind::Files => {
                if y>=c.y+c.h-28 { if x<c.x+180 { self.files_enter(); } else { self.d.files.refresh(); } }
                else if y >= c.y+40 && y < c.y+c.h-28 {
                    let rows = ((c.h-68)/lh).max(1) as usize;
                    let first = self.d.files.sel.saturating_add(1).saturating_sub(rows);
                    let idx = first+((y-c.y-40)/lh) as usize;
                    if idx<self.d.files.count {
                        let selected = self.d.files.sel==idx;
                        self.d.files.sel=idx;
                        if double && selected { self.files_enter(); }
                    }
                }
            }
            Kind::Editor => {
                if y >= c.y+38 && y < c.y+c.h-28 {
                    let rows = ((c.h-66)/lh).max(1) as usize;
                    let (crow,_) = self.d.editor.row_col();
                    let first = crow.saturating_add(1).saturating_sub(rows);
                    let row = first+((y-c.y-38)/lh) as usize;
                    let gutter = self.mono().map(|f| f.width("0000")+12).unwrap_or(44);
                    let col = ((x-c.x-12-gutter).max(0)/cw) as usize;
                    let mut pos=0;
                    for _ in 0..row {
                        while pos<self.d.editor.len && self.d.editor.buf[pos]!=b'\n' { pos+=1; }
                        if pos<self.d.editor.len { pos+=1; }
                    }
                    let (_,end)=self.d.editor.line_bounds(pos);
                    self.d.editor.cursor=(pos+col).min(end);
                } else if y>=c.y+c.h-28 { self.on_key(0x13); }
            }
            Kind::Procs => {
                if y >= c.y+14 && y<c.y+c.h-28 {
                    let rows=((c.h-42)/lh).max(1) as usize;
                    let first=self.d.procs.sel.saturating_add(1).saturating_sub(rows);
                    self.d.procs.sel=(first+((y-c.y-14)/lh) as usize).min(self.d.procs.count().saturating_sub(1));
                }
            }
            _ => {}
        }
        true
    }

    // --- мелкие помощники -------------------------------------------------
    fn mono(&self) -> Option<&Font<'static>> {
        self.fonts.mono.as_ref()
    }
    fn sans(&self) -> Option<&Font<'static>> {
        self.fonts.sans.as_ref()
    }
    fn sans30(&self) -> Option<&Font<'static>> {
        self.fonts.sans30.as_ref()
    }
    fn display(&self) -> Option<&Font<'static>> {
        self.fonts.display.as_ref()
    }
    fn text(&self, x: i32, y: i32, s: &str, c: u32) {
        if let Some(f) = self.sans() {
            f.draw(self.cv, x, y, s, c);
        }
    }
    fn mono_text(&self, x: i32, y: i32, s: &str, c: u32) {
        if let Some(f) = self.mono() {
            f.draw(self.cv, x, y, s, c);
        }
    }
    fn mono_right(&self, right: i32, y: i32, s: &str, c: u32) {
        if let Some(f) = self.mono() {
            f.draw_right(self.cv, right, y, s, c);
        }
    }
    fn small(&self, x: i32, y: i32, s: &str, c: u32) {
        if let Some(f) = self.mono() {
            f.draw(self.cv, x, y, s, c);
        }
    }

    fn schedule_reap(&mut self, pid: u32) {
        if pid == 0 || self.d.reap_len >= self.d.reap.len() {
            return;
        }
        if !self.d.reap[..self.d.reap_len].contains(&pid) {
            self.d.reap[self.d.reap_len] = pid;
            self.d.reap_len += 1;
        }
    }

    /// Собирает только уже мёртвых детей: kill(pid, 0) — проверка
    /// существования, поэтому waitpid не блокирует цикл событий.
    fn reap_children(&mut self) {
        let mut i = 0;
        while i < self.d.reap_len {
            let pid = self.d.reap[i];
            if kill(pid as u64, 0) != 0 {
                let _ = waitpid(pid as u64);
                self.d.reap[i] = self.d.reap[self.d.reap_len - 1];
                self.d.reap_len -= 1;
            } else {
                i += 1;
            }
        }
    }

    fn toast(&mut self, text: &str) {
        let mut n = text.len().min(self.d.toast.len());
        while n > 0 && !text.is_char_boundary(n) {
            n -= 1;
        }
        self.d.toast[..n].copy_from_slice(&text.as_bytes()[..n]);
        self.d.toast_len = n;
        self.d.toast_until = time_ms() + 3500;
    }

    fn draw_toast(&mut self) {
        let n = self.d.toast_len;
        if n == 0 {
            return;
        }
        let mut b = [0u8; 80];
        b[..n].copy_from_slice(&self.d.toast[..n]);
        let text = core::str::from_utf8(&b[..n]).unwrap_or("");
        let tw = self.mono().map(|f| f.width(text)).unwrap_or(120);
        let w = (tw + 32).min(460);
        let h = 40;
        let r = Rect::new(W - w - 24, H - h - 56, w, h);
        self.cv.fill(Rect::new(r.x + 3, r.y + 3, r.w, r.h), C_SHADOW);
        self.cv.fill(r, C_BASE);
        self.cv.rect(r, C_GOLD);
        self.cv.fill(Rect::new(r.x + 1, r.y + 1, 3, r.h - 2), C_BRAND);
        self.mono_text(r.x + 16, r.y + 12, text, C_TEXT);
    }

    // --- фон и верхняя панель --------------------------------------------
    fn draw_background(&mut self) {
        self.cv.clear(C_DEEP);
        // Спокойное точечное поле: статичная сетка, не случайный шум.
        let mut y = TOPBAR + 24;
        while y < H {
            let mut x = 24;
            while x < W {
                self.cv.put(x, y, C_GHOST);
                x += 24;
            }
            y += 24;
        }
        if self.d.object_loaded {
            let data = unsafe { core::slice::from_raw_parts(core::ptr::addr_of!(OBJ_BUF) as *const u8, uobj::BYTES) };
            uobj::draw(self.cv, 630, 100, data);
        } else { dithered_object(self.cv, 930, 400, 300); }
        if let Some(f) = self.display() { f.draw(self.cv, 50, 100, "pizd", C_GHOST); }
    }

    fn draw_topbar(&mut self) {
        self.cv.fill(Rect::new(0, 0, W, TOPBAR), C_BASE);
        self.cv.fill(Rect::new(0, 0, 3, TOPBAR), C_BRAND);
        self.cv.hline(0, W, TOPBAR - 1, C_QUIET);
        self.action_button(8, 5, 144, "ПРИЛОЖЕНИЯ");
        self.mono_text(174, 15, "ХАБ", C_SECONDARY);
        self.mono_text(248, 15, "ФАЙЛЫ", C_SECONDARY);
        self.mono_text(344, 15, "ТЕРМИНАЛ", C_SECONDARY);
        // Правые индикаторы: реальные значения.
        let info = sysinfo();
        let mut buf = [0u8; 96];
        let mut n = 0usize;
        push_str(&mut buf, &mut n, "ПАМЯТЬ ");
        push_num(&mut buf, &mut n, (info[SI_MEM_FREE_KB] / 1024) as i64);
        push_str(&mut buf, &mut n, " МБ  ПРОЦ ");
        push_num(&mut buf, &mut n, info[SI_PROCS] as i64);
        self.mono_right(W - 120, 15, core::str::from_utf8(&buf[..n]).unwrap_or(""), C_SECONDARY);

        let ms = time_ms();
        let secs = ms / 1000;
        let mut clk = [b'0'; 8];
        clk[2] = b':';
        clk[5] = b':';
        clk[0] = b'0' + ((secs / 36000) % 10) as u8;
        clk[1] = b'0' + ((secs / 3600) % 10) as u8;
        clk[3] = b'0' + ((secs / 600) % 6) as u8;
        clk[4] = b'0' + ((secs / 60) % 10) as u8;
        clk[6] = b'0' + ((secs / 10) % 6) as u8;
        clk[7] = b'0' + (secs % 10) as u8;
        if let Ok(s) = core::str::from_utf8(&clk) {
            self.mono_text(W - 96, 15, s, C_TEXT);
        }
    }

    // --- главная сцена (Hub) ---------------------------------------------
    fn draw_hub(&mut self) {
        self.cv.clear(C_DEEP);
        let info = sysinfo();

        // Призрачное слово за сценой.
        if let Some(f) = self.display() {
            f.draw(self.cv, 32, 54, "СИСТЕМА", C_GHOST);
        }
        // Крупное имя.
        if let Some(f) = self.display() {
            f.draw(self.cv, 52, 128, "pizd", C_STRONG);
        }
        if let Some(f) = self.sans30() {
            f.draw(self.cv, 56, 236, "рабочая станция", C_SECONDARY);
        }
        self.text(58, 288, "Точечный рабочий стол.", C_MUTED);
        self.text(58, 312, "Реальные процессы, файлы и измерения.", C_MUTED);

        // Метка системы.
        self.mono_text(58, 360, "@pizd-pc   ", C_SECONDARY);
        let secs = info[SI_UPTIME_MS] / 1000;
        let mut up = [0u8; 16];
        let mut n = 0usize;
        push_num(&mut up, &mut n, (secs / 60) as i64);
        push_str(&mut up, &mut n, " мин ");
        push_num(&mut up, &mut n, (secs % 60) as i64);
        push_str(&mut up, &mut n, " с");
        self.mono_text(150, 360, core::str::from_utf8(&up[..n]).unwrap_or(""), C_MUTED);

        // Колонки телеметрии: только реальные значения.
        let mut y = 404;
        self.telemetry_line(58, y, "ПАМЯТЬ", (info[SI_MEM_FREE_KB] / 1024) as i64, "МБ свободно");
        y += 90;
        self.telemetry_line(58, y, "ПРОЦЕССЫ", info[SI_PROCS] as i64, "живых задач");
        y += 90;
        self.telemetry_line(58, y, "ПРОСТОЙ CPU", self.d.cpu_permille, "% процессора");

        // Соединительные линии с точками на концах.
        self.cv.line(360, 430, 760, 400, C_QUIET);
        self.cv.dot(760, 400, 5, C_BRAND);
        self.cv.line(360, 560, 720, 520, C_QUIET);
        self.cv.dot(720, 520, 5, C_BRAND);

        // Точечный объект: предварительно посчитанный ассет, не генерация
        // шума на каждый кадр. Если файла нет — процедурный запасной путь.
        if self.d.object_loaded {
            let data = unsafe {
                core::slice::from_raw_parts(
                    core::ptr::addr_of!(OBJ_BUF) as *const u8,
                    uobj::BYTES,
                )
            };
            uobj::draw(self.cv, 930 - 300, 420 - 300, data);
        } else {
            dithered_object(self.cv, 930, 420, 300);
        }

        // Нижние технические данные.
        self.mono_text(58, H - 96, "РАЗРЕШЕНИЕ", C_MUTED);
        self.mono_right(430, H - 96, "1280×800 @ 32 бит", C_SECONDARY);
        self.mono_text(58, H - 74, "КОМПОЗИТОР", C_MUTED);
        self.mono_right(430, H - 74, "pizd software raster", C_SECONDARY);
        self.mono_text(58, H - 52, "РЕЖИМ", C_MUTED);
        self.mono_right(430, H - 52, "framebuffer, событийный", C_SECONDARY);

        // Действия справа сверху.
        self.action_button(W - 360, 64, 150, "ФАЙЛЫ");
        self.action_button(W - 196, 64, 160, "НАСТРОЙКИ");

        // Подсказка.
        self.mono_text(58, H - 28, "Esc — рабочий стол   F2 — меню   Ctrl+Q — выход", C_MUTED);
    }

    fn telemetry_line(&mut self, x: i32, y: i32, label: &str, value: i64, unit: &str) {
        self.mono_text(x, y, label, C_MUTED);
        if let Some(f) = self.sans30() {
            let mut b = [0u8; 24];
            let mut n = 0usize;
            push_num(&mut b, &mut n, value);
            f.draw(self.cv, x, y + 14, core::str::from_utf8(&b[..n]).unwrap_or(""), C_TEXT);
        }
        self.mono_text(x, y + 54, unit, C_MUTED);
    }

    fn action_button(&mut self, x: i32, y: i32, w: i32, label: &str) {
        let r = Rect::new(x, y, w, 34);
        self.cv.fill(Rect::new(r.x + 2, r.y + 2, r.w, r.h), C_SHADOW);
        self.cv.fill(r, C_SURFACE);
        self.cv.rect(r, C_CONTROL);
        if let Some(f) = self.mono() {
            f.draw_center(self.cv, x + w / 2, y + 10, label, C_TEXT);
        }
    }

    // --- окна -------------------------------------------------------------
    fn focused_index(&self) -> Option<usize> {
        if self.d.focus < MAX_WIN && self.d.windows[self.d.focus].used {
            Some(self.d.focus)
        } else {
            None
        }
    }

    fn raise(&mut self, i: usize) {
        if i >= MAX_WIN || !self.d.windows[i].used {
            return;
        }
        let order = desktop_geom::raised_order(self.d.windows.map(|w| w.z),self.d.windows.map(|w| w.used),i);
        for j in 0..MAX_WIN { self.d.windows[j].z=order[j]; }
        self.d.next_z = 1 + self.d.windows.iter().filter(|w| w.used).count() as u8;
        self.d.focus = i;
    }

    fn open_window(&mut self, kind: Kind, r: Rect) -> usize {
        if matches!(
            kind,
            Kind::Files | Kind::Procs | Kind::Settings | Kind::Help | Kind::Editor
        ) {
            for i in 0..MAX_WIN {
                if self.d.windows[i].used && self.d.windows[i].kind == kind {
                    self.d.windows[i].minimized = false;
                    self.raise(i);
                    return i;
                }
            }
        }
        for i in 0..MAX_WIN {
            if !self.d.windows[i].used {
                let mut w = Window::empty();
                w.used = true;
                w.kind = kind;
                w.r = clamp_rect(r);
                w.z = self.d.next_z;
                w.session = MAX_SESS;
                w.set_title(kind.title());
                self.d.windows[i] = w;
                self.raise(i);
                return i;
            }
        }
        MAX_WIN
    }

    fn close_window(&mut self, i: usize) {
        if i >= MAX_WIN || !self.d.windows[i].used {
            return;
        }
        let kind = self.d.windows[i].kind;
        if kind == Kind::Editor && self.d.editor.dirty && self.d.prompt == 0 {
            self.d.prompt = 1;
            self.d.prompt_win = i;
            return;
        }
        if kind == Kind::Terminal {
            let s = self.d.windows[i].session;
            if s < MAX_SESS {
                self.close_session(s);
            }
        }
        self.d.windows[i] = Window::empty();
        if self.d.focus == i {
            self.d.focus = MAX_WIN;
            self.focus_next();
        }
    }

    fn focus_next(&mut self) {
        let start = if self.d.focus < MAX_WIN {
            self.d.focus + 1
        } else {
            0
        };
        for step in 0..MAX_WIN {
            let i = (start + step) % MAX_WIN;
            if self.d.windows[i].used && !self.d.windows[i].minimized {
                self.raise(i);
                return;
            }
        }
        self.d.focus = MAX_WIN;
    }

    fn draw_windows(&mut self) {
        let mut order = [0usize; MAX_WIN];
        let mut count = 0;
        for i in 0..MAX_WIN {
            if self.d.windows[i].used && !self.d.windows[i].minimized {
                order[count] = i;
                count += 1;
            }
        }
        for a in 0..count {
            for b in a + 1..count {
                if self.d.windows[order[b]].z < self.d.windows[order[a]].z {
                    order.swap(a, b);
                }
            }
        }
        for k in 0..count {
            let i = order[k];
            let focused = self.d.focus == i;
            self.draw_window(i, focused);
        }
    }

    fn draw_window(&mut self, i: usize, focused: bool) {
        let win = self.d.windows[i];
        if !win.used || win.r.w < 120 || win.r.h < 80 {
            return;
        }
        let tw = time_ms();
        let r = win.r;
        let border = if focused { C_CONTROL } else { C_QUIET };
        // Постерный брутализм (Greek-noir yakuza): острые углы (radius: 0),
        // тонкая рамка 1px, жёсткая смещённая тень без блюра и градиентов.
        self.cv.fill(Rect::new(r.x + 6, r.y + 6, r.w, r.h), C_SHADOW);
        self.cv.fill(r, C_BASE);
        self.cv.rect(r, border);
        self.cv.fill(Rect::new(r.x + 1, r.y + 1, r.w - 2, 34), C_RAISED);
        if focused {
            self.cv.fill(Rect::new(r.x + 1, r.y + 1, r.w - 2, 2), C_BRAND);
        }
        self.cv.hline(r.x + 1, r.x + r.w - 2, r.y + 34, C_QUIET);
        let t = win.title_str();
        if let Some(f) = self.mono() {
            f.draw(self.cv, r.x + 20, r.y + 11, t, if focused { C_STRONG } else { C_SECONDARY });
        }
        self.cv.dot(r.x + 11, r.y + 17, 3, if focused { C_BRAND } else { C_QUIET });
        // Crisp pixel icons for minimize, maximize/restore, and close (0-radius hairline buttons).
        let bx0 = r.x + r.w - 96;
        let by = r.y + 3;
        for off in [96, 64, 32] {
            let br = Rect::new(r.x + r.w - off, by, 30, 30);
            self.cv.fill(br, C_SURFACE);
            self.cv.rect(br, C_QUIET);
        }
        // Minimize: horizontal bar
        self.cv.hline(bx0 + 10, bx0 + 21, by + 20, C_TEXT);
        self.cv.hline(bx0 + 10, bx0 + 21, by + 21, C_TEXT);
        // Maximize / Restore: box (or double box)
        let bx1 = r.x + r.w - 64;
        if win.restore.is_some() {
            self.cv.rect(Rect::new(bx1 + 11, by + 9, 10, 10), C_SECONDARY);
            self.cv.fill(Rect::new(bx1 + 8, by + 12, 10, 10), C_SURFACE);
            self.cv.rect(Rect::new(bx1 + 8, by + 12, 10, 10), C_TEXT);
        } else {
            self.cv.rect(Rect::new(bx1 + 9, by + 10, 12, 11), C_TEXT);
            self.cv.hline(bx1 + 9, bx1 + 21, by + 11, C_TEXT);
        }
        // Close: vermilion X
        let bx2 = r.x + r.w - 32;
        self.cv.line(bx2 + 10, by + 10, bx2 + 20, by + 20, C_BRAND);
        self.cv.line(bx2 + 20, by + 10, bx2 + 10, by + 20, C_BRAND);
        self.cv.line(r.x+r.w-14, r.y+r.h-5, r.x+r.w-5, r.y+r.h-14, if focused { C_GOLD } else { C_MUTED });

        let content = Rect::new(r.x + 1, r.y + 35, r.w - 2, r.h - 36);
        if content.w <= 0 || content.h <= 0 {
            return;
        }
        self.cv.clip = content;
        match win.kind {
            Kind::Terminal => self.draw_terminal(win.session, content, focused),
            Kind::Files => self.draw_files(content, focused),
            Kind::Editor => self.draw_editor(content, focused),
            Kind::Procs => self.draw_procs(content, focused),
            Kind::Settings => self.draw_settings(content),
            Kind::Help => self.draw_help(content),
        }
        self.cv.clip = Rect::new(0,0,W,H);
        let dt = time_ms().saturating_sub(tw);
        match win.kind {
            Kind::Terminal => self.d.metrics.t_term += dt,
            Kind::Files => self.d.metrics.t_files += dt,
            Kind::Editor => self.d.metrics.t_editor += dt,
            Kind::Procs => self.d.metrics.t_procs += dt,
            _ => {}
        }
    }

    fn draw_terminal(&mut self, slot: usize, c: Rect, focused: bool) {
        if slot >= MAX_SESS || !self.d.sessions[slot].used {
            self.text(c.x + 16, c.y + 16, "(сессия закрыта)", C_MUTED);
            return;
        }
        let (cw, lh) = self.cell_metrics();
        if cw <= 0 || lh <= 0 {
            return;
        }
        let cols = ((c.w - 20).max(0) / cw) as usize;
        let rows = (c.h.max(0) / lh) as usize;
        let cols = cols.min(TERM_COLS);
        let rows = rows.min(TERM_ROWS);
        let Some(f) = self.mono() else { return };
        let s = &self.d.sessions[slot];
        let first = s.cy.saturating_add(1).saturating_sub(rows);
        for row in 0..rows {
            let y = c.y + row as i32 * lh;
            for col in 0..cols {
                let b = s.grid[(first + row).min(TERM_ROWS-1) * TERM_COLS + col];
                if b > b' ' && b < 0x7F {
                    f.draw(self.cv, c.x + 10 + col as i32 * cw, y, unsafe {
                        core::str::from_utf8_unchecked(core::slice::from_ref(&b))
                    }, C_TEXT);
                }
            }
        }
        if focused && s.alive {
            let cy = c.y + (s.cy.saturating_sub(first).min(rows.saturating_sub(1))) as i32 * lh;
            let cx = c.x + 10 + (s.cx.min(cols.saturating_sub(1))) as i32 * cw;
            self.cv.fill(Rect::new(cx, cy + 2, cw, lh - 4), C_TEXT);
        }
    }

    fn cell_metrics(&self) -> (i32, i32) {
        let Some(f) = self.mono() else { return (8, 16) };
        let cw = f.glyph(b'M' as u32).map(|g| g.advance).unwrap_or(8).max(1);
        (cw, (f.cell_h + 2).max(1))
    }

    fn draw_files(&mut self, c: Rect, _focused: bool) {
        let cwd = self.d.files.cwd_str();
        // Копируем путь, чтобы не держать заимствование.
        let mut path = [0u8; 64];
        let pl = cwd.len().min(64);
        path[..pl].copy_from_slice(&cwd.as_bytes()[..pl]);
        let cwd = core::str::from_utf8(&path[..pl]).unwrap_or("/");
        self.mono_text(c.x + 12, c.y + 10, cwd, C_STRONG);
        self.cv.hline(c.x + 12, c.x + c.w - 12, c.y + 30, C_QUIET);
        let (_, lh) = self.cell_metrics();
        if self.d.files.error != 0 {
            self.text(c.x + 16, c.y + 48, "Не удалось прочитать каталог", C_TEXT);
            let reason = match self.d.files.error {
                -5 => "Диск недоступен или не смонтирован.",
                -13 => "Нет доступа к этому каталогу.",
                -2 => "Каталог не найден.",
                -20 => "Этот путь не является каталогом.",
                _ => "Ошибка чтения файловой системы.",
            };
            self.text(c.x + 16, c.y + 78, reason, C_SECONDARY);
            self.mono_text(c.x + 16, c.y + 112, "r — повторить   / — корень", C_MUTED);
        } else if self.d.files.count == 0 {
            self.text(c.x + 16, c.y + 48, "Каталог пуст.", C_MUTED);
        }
        let rows = ((c.h - 68) / lh).max(1) as usize;
        let first = if self.d.files.sel >= rows {
            self.d.files.sel + 1 - rows
        } else {
            0
        };
        for k in 0..rows {
            let idx = first + k;
            if idx >= self.d.files.count {
                break;
            }
            let y = c.y + 40 + k as i32 * lh;
            let selected = idx == self.d.files.sel;
            if selected {
                self.cv.fill_alpha(Rect::new(c.x + 6, y - 2, c.w - 12, lh), C_HOVER, 220);
            }
            let line = self.d.files.line(idx);
            let mut buf = [0u8; 64];
            let n = line.len().min(64);
            buf[..n].copy_from_slice(&line[..n]);
            let s = core::str::from_utf8(&buf[..n]).unwrap_or("");
            let col = if selected { C_STRONG } else { C_SECONDARY };
            self.mono_text(c.x + 16, y, s, col);
        }
        self.mono_text(
            c.x + 12,
            c.y + c.h - 22,
            "Открыть (Enter)   Обновить (r)   / Корень",
            C_MUTED,
        );
    }

    fn draw_editor(&mut self, c: Rect, focused: bool) {
        let name = {
            let mut b = [0u8; 48];
            let n = self.d.editor.name_len;
            b[..n].copy_from_slice(&self.d.editor.name[..n]);
            b
        };
        let nlen = self.d.editor.name_len;
        let nm = core::str::from_utf8(&name[..nlen]).unwrap_or("(без имени)");
        let marker = if self.d.editor.dirty { "* " } else { "  " };
        self.mono_text(c.x + 12, c.y + 8, marker, C_STRONG);
        self.mono_text(c.x + 28, c.y + 8, nm, C_SECONDARY);
        self.cv.hline(c.x + 12, c.x + c.w - 12, c.y + 28, C_QUIET);
        let (cw, lh) = self.cell_metrics();
        let gutter = self.mono().map(|f| f.width("0000") + 12).unwrap_or(44);
        let text_x = c.x + 12 + gutter;
        let rows = ((c.h - 66) / lh).max(1) as usize;
        let (crow, ccol) = self.d.editor.row_col();
        let first = if crow >= rows { crow + 1 - rows } else { 0 };
        let total_lines = self.d.editor.buf[..self.d.editor.len]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
            + 1;
        // Номера строк: моноширинная колонка слева, как в техническом редакторе.
        if let Some(f) = self.mono() {
            for r in 0..rows {
                let ln = first + r + 1;
                if ln > total_lines {
                    break;
                }
                let mut b = [0u8; 8];
                let mut n = 0usize;
                push_num(&mut b, &mut n, ln as i64);
                let s = core::str::from_utf8(&b[..n]).unwrap_or("");
                f.draw_right(self.cv, c.x + gutter, c.y + 38 + r as i32 * lh, s, C_MUTED);
            }
        }
        if self.d.editor.len == 0 {
            self.text(text_x + 4, c.y + 50, "Пусто. Откройте файл (F3) или начните печатать.", C_MUTED);
        }
        let mut line = 0usize;
        let mut col = 0usize;
        for k in 0..self.d.editor.len {
            let b = self.d.editor.buf[k];
            if line >= first && line - first < rows {
                let y = c.y + 38 + (line - first) as i32 * lh;
                if b == b'\n' {
                    line += 1;
                    col = 0;
                    continue;
                }
                if col < (c.w - gutter) as usize / cw as usize {
                    // Только печатный ASCII: не собираем &str из одиночного
                    // байта UTF-8 (это было бы UB и роняло редактор).
                    if (0x20..0x7F).contains(&b) {
                        if let Some(f) = self.mono() {
                            f.draw(self.cv, text_x + col as i32 * cw, y, unsafe {
                                core::str::from_utf8_unchecked(core::slice::from_ref(&b))
                            }, C_TEXT);
                        }
                    }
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
            let y = c.y + 38 + crow.saturating_sub(first) as i32 * lh;
            let maxcol = ((c.w - gutter) as usize / cw as usize).saturating_sub(1);
            let x = text_x + ccol.min(maxcol) as i32 * cw;
            self.cv.fill(Rect::new(x, y + 2, cw, lh - 4), C_TEXT);
        }
        self.mono_text(c.x + 12, c.y + c.h - 22, "Ctrl+S сохранить", C_MUTED);
    }

    fn draw_procs(&mut self, c: Rect, _focused: bool) {
        let (_, lh) = self.cell_metrics();
        let rows = ((c.h - 42) / lh).max(1) as usize;
        let first = if self.d.procs.sel >= rows {
            self.d.procs.sel + 1 - rows
        } else {
            0
        };
        for k in 0..rows {
            let idx = first + k;
            let line = self.d.procs.line(idx);
            if line.is_empty() {
                break;
            }
            let y = c.y + 14 + k as i32 * lh;
            if idx == self.d.procs.sel {
                self.cv.fill_alpha(Rect::new(c.x + 6, y - 2, c.w - 12, lh), C_HOVER, 220);
            }
            let mut b = [0u8; 80];
            let n = line.len().min(80);
            b[..n].copy_from_slice(&line[..n]);
            let s = core::str::from_utf8(&b[..n]).unwrap_or("");
            self.mono_text(c.x + 14, y, s, if idx == 0 { C_MUTED } else { C_SECONDARY });
        }
        self.mono_text(c.x + 12, c.y + c.h - 22, "k завершить  r обновить", C_MUTED);
    }

    fn draw_settings(&mut self, c: Rect) {
        self.text(c.x+16,c.y+12,"Оформление",C_TEXT);
        self.text(c.x+16,c.y+48,"Непрозрачные окна",C_SECONDARY);
        self.mono_text(c.x+16,c.y+82,"Без размытия и анимаций",C_MUTED);
        self.mono_text(c.x+16,c.y+126,"Настройки сборки: system.toml",C_MUTED);
    }

    fn draw_help(&mut self, c: Rect) {
        let rows = [
            ("F1", "хаб / главная сцена"),
            ("F2", "меню приложений"),
            ("F3", "файлы"),
            ("F4", "редактор"),
            ("F5", "процессы"),
            ("F6", "настройки"),
            ("F7 / F8", "перемещение / размер"),
            ("F9", "свернуть"),
            ("Ctrl+N", "новый терминал"),
            ("Ctrl+W", "закрыть окно"),
            ("Ctrl+S", "сохранить файл"),
            ("Ctrl+Y", "метрики"),
            ("Tab", "следующее окно"),
            ("Ctrl+Q", "выход в оболочку"),
        ];
        let mut y = c.y + 12;
        for (k, v) in rows.iter() {
            self.mono_text(c.x + 16, y, k, C_STRONG);
            self.text(c.x + 120, y, v, C_SECONDARY);
            y += 22;
        }
    }

    // --- launcher, prompt, metrics ---------------------------------------
    fn draw_launcher(&mut self) {
        let w = 520;
        let h = 380;
        let x = (W - w) / 2;
        let y = 120;
        let r = Rect::new(x, y, w, h);
        self.cv.fill(Rect::new(r.x + 6, r.y + 6, r.w, r.h), C_SHADOW);
        self.cv.fill(r, C_BASE);
        self.cv.rect(r, C_CONTROL);
        self.cv.fill(Rect::new(x + 1, y + 1, w - 2, 2), C_BRAND);
        self.mono_text(x + 20, y + 16, "МЕНЮ", C_MUTED);
        // Поиск.
        let q = {
            let mut b = [0u8; 24];
            let n = self.d.launcher_len;
            b[..n].copy_from_slice(&self.d.launcher_query[..n]);
            b
        };
        let qn = self.d.launcher_len;
        let qs = core::str::from_utf8(&q[..qn]).unwrap_or("");
        let search_r = Rect::new(x + 20, y + 44, w - 40, 32);
        self.cv.fill(search_r, C_DEEP);
        self.cv.rect(search_r, C_QUIET);
        let shown = if qn == 0 { "поиск…" } else { qs };
        self.mono_text(x + 30, y + 52, shown, if qn == 0 { C_MUTED } else { C_TEXT });
        let filtered = self.launcher_filter();
        let mut yy = y + 96;
        for (k, (item, _)) in LAUNCH_ITEMS.iter().enumerate() {
            if !filtered[k] {
                continue;
            }
            let sel = k == self.d.launcher_sel;
            if sel {
                let row_r = Rect::new(x + 14, yy - 3, w - 28, 30);
                self.cv.fill(row_r, C_HOVER);
                self.cv.fill(Rect::new(row_r.x, row_r.y, 3, row_r.h), C_BRAND);
            }
            self.mono_text(x + 28, yy + 4, item, if sel { C_STRONG } else { C_SECONDARY });
            yy += 34;
        }
        if !filtered.iter().any(|visible| *visible) {
            self.text(x + 28, y + 112, "Ничего не найдено", C_TEXT);
            self.mono_text(x + 28, y + 144, "Измените запрос или нажмите Esc", C_MUTED);
        }
        self.mono_text(x + 20, y + h - 28, "Enter открыть   Esc закрыть", C_MUTED);
    }

    fn launcher_filter(&self) -> [bool; 7] {
        let mut out = [true; 7];
        let qn = self.d.launcher_len;
        if qn == 0 {
            return out;
        }
        let q = &self.d.launcher_query[..qn];
        for (i, (label, ascii)) in LAUNCH_ITEMS.iter().enumerate() {
            out[i] = contains_ci(label, q) || contains_ci(ascii, q);
        }
        out
    }

    fn draw_prompt(&mut self) {
        let w = 460;
        let h = 190;
        let x = (W - w) / 2;
        let y = (H - h) / 2;
        let r = Rect::new(x, y, w, h);
        self.cv.fill(Rect::new(r.x + 6, r.y + 6, r.w, r.h), C_SHADOW);
        self.cv.fill(r, C_BASE);
        self.cv.rect(r, C_GOLD);
        self.cv.fill(Rect::new(x + 1, y + 1, w - 2, 2), C_GOLD);
        self.text(x + 24, y + 22, "Несохранённый документ", C_STRONG);
        self.text(x + 24, y + 56, "Сохранить изменения перед закрытием?", C_SECONDARY);
        self.action_button(x + 16, y + 112, 132, "СОХРАНИТЬ");
        self.action_button(x + 160, y + 112, 140, "НЕ СОХРАНЯТЬ");
        self.action_button(x + 312, y + 112, 132, "НАЗАД");
    }

    fn draw_metrics(&mut self) {
        let info = sysinfo();
        let w = 460;
        let h = 290;
        let x = W - w - 24;
        let y = TOPBAR + 16;
        let r = Rect::new(x, y, w, h);
        self.cv.fill(Rect::new(r.x + 6, r.y + 6, r.w, r.h), C_SHADOW);
        self.cv.fill(r, C_BASE);
        self.cv.rect(r, C_CONTROL);
        self.cv.fill(Rect::new(x + 1, y + 1, w - 2, 2), C_BRAND);
        let mut lines = [([0u8; 64], 0usize); 8];
        let mut k = 0usize;
        add_line(&mut lines, &mut k, "старт ", self.d.metrics.startup_ms as i64, " мс");
        add_line(&mut lines, &mut k, "кадров ", self.d.metrics.frames as i64, "");
        add_line(&mut lines, &mut k, "полных ", self.d.metrics.full as i64, "");
        add_line(&mut lines, &mut k, "частичных ", self.d.metrics.partial as i64, "");
        add_line(&mut lines, &mut k, "ввод ", self.d.metrics.last_latency_ms as i64, " мс");
        add_line(&mut lines, &mut k, "кадр ", self.d.metrics.draw_ms as i64, " мс");
        add_line(&mut lines, &mut k, "простой CPU ", self.d.cpu_permille, " %");
        add_line(&mut lines, &mut k, "куча ", info[SI_HEAP_USED] as i64, " Б");
        self.mono_text(x + 18, y + 14, "МЕТРИКИ", C_STRONG);
        for i in 0..k {
            let (b, n) = lines[i];
            self.mono_text(
                x + 18,
                y + 42 + i as i32 * 22,
                core::str::from_utf8(&b[..n]).unwrap_or(""),
                C_SECONDARY,
            );
        }
        self.mono_text(x + 18, y + h - 24, "Ctrl+Y закрыть", C_MUTED);
    }

    // --- общий кадр -------------------------------------------------------
    fn draw(&mut self, full: bool) {
        self.pointer_hide();
        self.d.metrics.t_term = 0;
        self.d.metrics.t_files = 0;
        self.d.metrics.t_editor = 0;
        self.d.metrics.t_procs = 0;
        let t0 = time_ms();
        match self.d.view {
            View::Hub => self.draw_hub(),
            View::Desktop => {
                self.draw_background();
            }
        }
        let t1 = time_ms();
        if self.d.view == View::Desktop {
            self.draw_windows();
        }
        let t2 = time_ms();
        if self.d.view == View::Desktop {
            if let Some(i) = self.focused_index() {
                self.status_from_window(i);
            } else {
                self.d.status_len = 0;
            }
        } else {
            self.d.status_len = 0;
        }
        self.draw_topbar();
        self.draw_taskbar();
        self.d.metrics.t_bg = t1.saturating_sub(t0);
        self.d.metrics.t_win = t2.saturating_sub(t1);
        self.d.metrics.t_bar = time_ms().saturating_sub(t2);
        if self.d.launcher {
            self.draw_launcher();
        }
        if self.d.prompt != 0 {
            self.draw_prompt();
        }
        if self.d.show_metrics {
            self.draw_metrics();
        }
        if self.d.toast_len > 0 && time_ms() < self.d.toast_until {
            self.draw_toast();
        }
        self.pointer_show();
        self.d.metrics.frames += 1;
        if full {
            self.d.metrics.full += 1;
        } else {
            self.d.metrics.partial += 1;
        }
    }

    /// Текстовый снимок состояния в последовательный порт. Нужен автотестам:
    /// экран теперь пиксельный, и читать его как VGA-текст нельзя.
    fn dump(&self) {
        let mut b = [0u8; 3000];
        let mut n = 0usize;
        push_str(&mut b, &mut n, "view=");
        push_str(&mut b, &mut n, if self.d.view == View::Hub { "hub" } else { "desktop" });
        push_str(&mut b, &mut n, "\n");
        push_str(&mut b, &mut n, "focus=");
        push_num(&mut b, &mut n, if self.d.focus < MAX_WIN { self.d.focus as i64 } else { -1 });
        push_str(&mut b, &mut n, "\npointer_x=");
        push_num(&mut b, &mut n, self.d.pointer_x as i64);
        push_str(&mut b, &mut n, "\npointer_y=");
        push_num(&mut b, &mut n, self.d.pointer_y as i64);
        push_str(&mut b, &mut n, "\npointer_buttons=");
        push_num(&mut b, &mut n, self.d.pointer_buttons as i64);
        push_str(&mut b, &mut n, "\nlauncher=");
        push_num(&mut b, &mut n, if self.d.launcher { 1 } else { 0 });
        push_str(&mut b, &mut n, "\nlauncher_matches=");
        push_num(&mut b, &mut n, self.launcher_filter().iter().filter(|visible| **visible).count() as i64);
        push_str(&mut b, &mut n, "\nfiles_path=");
        push_str(&mut b, &mut n, self.d.files.cwd_str());
        push_str(&mut b, &mut n, "\nfiles_error=");
        push_num(&mut b, &mut n, self.d.files.error);
        push_str(&mut b, &mut n, "\nfiles_count=");
        push_num(&mut b, &mut n, self.d.files.count as i64);
        push_str(&mut b, &mut n, "\nmetrics_shown=");
        push_num(&mut b, &mut n, if self.d.show_metrics { 1 } else { 0 });
        push_str(&mut b, &mut n, "\n");
        for i in 0..MAX_WIN {
            let w = self.d.windows[i];
            if !w.used {
                continue;
            }
            push_str(&mut b, &mut n, "win=");
            push_str(
                &mut b,
                &mut n,
                match w.kind {
                    Kind::Terminal => "terminal",
                    Kind::Files => "files",
                    Kind::Editor => "editor",
                    Kind::Procs => "procs",
                    Kind::Settings => "settings",
                    Kind::Help => "help",
                },
            );
            if w.kind == Kind::Terminal {
                push_str(&mut b, &mut n, ":sess=");
                push_num(&mut b, &mut n, w.session as i64 + 1);
            }
            for (name,value) in [(":id=",i as i64),(":x=",w.r.x as i64),(":y=",w.r.y as i64),(":w=",w.r.w as i64),(":h=",w.r.h as i64),(":max=",w.restore.is_some() as i64),(":z=",w.z as i64)] {
                push_str(&mut b,&mut n,name); push_num(&mut b,&mut n,value);
            }
            push_str(&mut b, &mut n, ":min=");
            push_num(&mut b, &mut n, if w.minimized { 1 } else { 0 });
            push_str(&mut b, &mut n, "\n");
        }
        for i in 0..MAX_SESS {
            let s = &self.d.sessions[i];
            if !s.used {
                continue;
            }
            push_str(&mut b, &mut n, "sess=");
            push_num(&mut b, &mut n, i as i64 + 1);
            push_str(&mut b, &mut n, ":alive=");
            push_num(&mut b, &mut n, if s.alive { 1 } else { 0 });
            push_str(&mut b, &mut n, ":text=");
            // Последние несколько непустых строк сетки: по ним тест видит
            // реальный вывод дочернего процесса, а не только факт жизни.
            let mut rows = [0usize; 6];
            let mut rc = 0usize;
            let mut r = TERM_ROWS;
            while r > 0 && rc < 6 {
                r -= 1;
                let start = r * TERM_COLS;
                if s.grid[start..start + TERM_COLS].iter().any(|c| *c != b' ') {
                    rows[rc] = r;
                    rc += 1;
                }
            }
            for k in (0..rc).rev() {
                let row = rows[k];
                let mut line = [b' '; TERM_COLS];
                let mut end = 0usize;
                for col in 0..TERM_COLS {
                    let c = s.grid[row * TERM_COLS + col];
                    line[col] = if (0x20..0x7F).contains(&c) { c } else { b' ' };
                    if c != b' ' {
                        end = col + 1;
                    }
                }
                if k != rc - 1 {
                    push_str(&mut b, &mut n, " | ");
                }
                for col in 0..end {
                    if n < b.len() {
                        b[n] = line[col];
                        n += 1;
                    }
                }
            }
            push_str(&mut b, &mut n, "\n");
        }
        push_str(&mut b, &mut n, "editor=");
        let en = self.d.editor.name_len.min(48);
        for k in 0..en {
            if n < b.len() {
                b[n] = self.d.editor.name[k];
                n += 1;
            }
        }
        push_str(&mut b, &mut n, " dirty=");
        push_num(&mut b, &mut n, if self.d.editor.dirty { 1 } else { 0 });
        push_str(&mut b, &mut n, "\nmetrics frames=");
        push_num(&mut b, &mut n, self.d.metrics.frames as i64);
        push_str(&mut b, &mut n, " full=");
        push_num(&mut b, &mut n, self.d.metrics.full as i64);
        push_str(&mut b, &mut n, " draw_ms=");
        push_num(&mut b, &mut n, self.d.metrics.draw_ms as i64);
        push_str(&mut b, &mut n, " bg=");
        push_num(&mut b, &mut n, self.d.metrics.t_bg as i64);
        push_str(&mut b, &mut n, " win=");
        push_num(&mut b, &mut n, self.d.metrics.t_win as i64);
        push_str(&mut b, &mut n, " bar=");
        push_num(&mut b, &mut n, self.d.metrics.t_bar as i64);
        push_str(&mut b, &mut n, " term=");
        push_num(&mut b, &mut n, self.d.metrics.t_term as i64);
        push_str(&mut b, &mut n, " files=");
        push_num(&mut b, &mut n, self.d.metrics.t_files as i64);
        push_str(&mut b, &mut n, " editor=");
        push_num(&mut b, &mut n, self.d.metrics.t_editor as i64);
        push_str(&mut b, &mut n, " procs=");
        push_num(&mut b, &mut n, self.d.metrics.t_procs as i64);
        push_str(&mut b, &mut n, "\n[desktop-dump]\n");
        write(1, &b[..n]);
    }

    fn status_from_window(&mut self, i: usize) {
        let win = self.d.windows[i];
        let mut b = [0u8; 96];
        let mut n = 0usize;
        match win.kind {
            Kind::Terminal => {
                push_str(&mut b, &mut n, "Терминал ");
                push_num(&mut b, &mut n, win.session as i64 + 1);
                push_str(&mut b, &mut n, ": ввод идёт в процесс");
            }
            Kind::Files => push_str(&mut b, &mut n, "Файлы: Enter открыть, r обновить"),
            Kind::Editor => push_str(&mut b, &mut n, "Редактор: Ctrl+S сохранить"),
            Kind::Procs => push_str(&mut b, &mut n, "Процессы: k завершить"),
            Kind::Settings => push_str(&mut b, &mut n, "Оформление рабочего стола"),
            Kind::Help => push_str(&mut b, &mut n, "Справка"),
        }
        self.d.status_len = n.min(b.len());
        self.d.status[..self.d.status_len].copy_from_slice(&b[..self.d.status_len]);
    }
}

fn clamp_rect(r: Rect) -> Rect { desktop_geom::clamp(r) }

// --- утилиты строк --------------------------------------------------------

const LAUNCH_ITEMS: [(&str, &str); 7] = [
    ("Хаб", "hub"),
    ("Терминал", "terminal"),
    ("Файлы", "files"),
    ("Редактор", "editor"),
    ("Процессы", "procs"),
    ("Настройки", "settings"),
    ("Справка", "help"),
];

fn lower_ascii(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b + 32
    } else {
        b
    }
}

fn contains_ci(hay: &str, q: &[u8]) -> bool {
    let h = hay.as_bytes();
    if q.is_empty() {
        return true;
    }
    if q.len() > h.len() {
        return false;
    }
    for i in 0..=(h.len() - q.len()) {
        let mut ok = true;
        for j in 0..q.len() {
            if lower_ascii(h[i + j]) != lower_ascii(q[j]) {
                ok = false;
                break;
            }
        }
        if ok {
            return true;
        }
    }
    false
}

fn add_line(
    lines: &mut [([u8; 64], usize); 8],
    k: &mut usize,
    label: &str,
    v: i64,
    units: &str,
) {
    let mut b = [0u8; 64];
    let mut n = 0usize;
    push_str(&mut b, &mut n, label);
    push_num(&mut b, &mut n, v);
    push_str(&mut b, &mut n, units);
    if *k < lines.len() {
        lines[*k] = (b, n);
        *k += 1;
    }
}

fn push_str(buf: &mut [u8], n: &mut usize, s: &str) {
    for b in s.bytes() {
        if *n < buf.len() {
            buf[*n] = b;
            *n += 1;
        }
    }
}

fn push_num(buf: &mut [u8], n: &mut usize, v: i64) {
    let mut tmp = [0u8; 24];
    let mut i = tmp.len();
    let neg = v < 0;
    let mut uv = v.unsigned_abs();
    if uv == 0 {
        i -= 1;
        tmp[i] = b'0';
    }
    while uv > 0 && i > 0 {
        i -= 1;
        tmp[i] = b'0' + (uv % 10) as u8;
        uv /= 10;
    }
    if neg && i > 0 {
        i -= 1;
        tmp[i] = b'-';
    }
    for b in &tmp[i..] {
        if *n < buf.len() {
            buf[*n] = *b;
            *n += 1;
        }
    }
}

// --- точечный объект ------------------------------------------------------

fn dithered_object(cv: &Canvas, cx: i32, cy: i32, r: i32) {
    const BAYER: [[u32; 4]; 4] = [
        [0, 8, 2, 10],
        [12, 4, 14, 6],
        [3, 11, 1, 9],
        [15, 7, 13, 5],
    ];
    let x0 = (cx - r).max(0);
    let x1 = (cx + r).min(cv.w - 1);
    let y0 = (cy - r).max(0);
    let y1 = (cy + r).min(cv.h - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = x - cx;
            let dy = y - cy;
            let d2 = dx * dx + dy * dy;
            if d2 > r * r {
                continue;
            }
            let d = isqrt(d2 as u32) as i32;
            let nx = dx as f32 / r as f32;
            let ny = dy as f32 / r as f32;
            let mut light = 0.70 - 0.40 * nx + 0.22 * (-ny);
            let radial = d as f32 / r as f32;
            light *= 1.0 - radial * radial * radial * 0.6;
            if radial > 0.93 {
                light *= (1.0 - radial) / 0.07;
            }
            let v = (light.clamp(0.0, 1.0) * 255.0) as u32;
            let b = BAYER[(y & 3) as usize][(x & 3) as usize] * 16;
            if v > b {
                let c = if v > 175 {
                    C_STRONG
                } else if v > 90 {
                    C_SECONDARY
                } else {
                    C_MUTED
                };
                cv.put(x, y, c);
                if v > 215 {
                    cv.put(x + 1, y, c);
                    cv.put(x, y + 1, c);
                }
            }
        }
    }
}

fn isqrt(v: u32) -> u32 {
    if v == 0 {
        return 0;
    }
    let mut x = v;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + v / x) / 2;
    }
    x
}

// --- сессии ---------------------------------------------------------------

impl<'a> Ui<'a> {
    fn open_terminal(&mut self) -> Option<usize> {
        let slot = (0..MAX_SESS).find(|i| !self.d.sessions[*i].used)?;
        let (out_r, out_w) = pipe();
        if out_r < 0 || out_w < 0 {
            self.toast("Не удалось создать канал для терминала");
            return None;
        }
        let (in_r, in_w) = pipe();
        if in_r < 0 || in_w < 0 {
            // Не оставляем открытые концы первого канала.
            close(out_r as u64);
            close(out_w as u64);
            self.toast("Не удалось создать канал для терминала");
            return None;
        }
        // Запуск без fork: ядро копирует только stdin/stdout, а не всё
        // адресное пространство рабочего стола и не все его дескрипторы.
        let pid = spawn_stdio("/bin/ush.elf", in_r as u32, out_w as u32);
        close(in_r as u64);
        close(out_w as u64);
        if pid < 0 {
            close(out_r as u64);
            close(in_w as u64);
            self.toast("Не удалось запустить процесс терминала");
            return None;
        }
        self.d.sessions[slot] = Session::empty();
        self.d.sessions[slot].used = true;
        self.d.sessions[slot].pid = pid as u32;
        self.d.sessions[slot].read_fd = out_r;
        self.d.sessions[slot].write_fd = in_w;
        self.d.sessions[slot].alive = true;
        self.d.sessions[slot].clear();

        let x = 90 + slot as i32 * 40;
        let y = TOPBAR + 40 + slot as i32 * 30;
        let i = self.open_window(Kind::Terminal, Rect::new(x, y, 760, 470));
        if i >= MAX_WIN {
            // Окна нет — закрываем сессию, иначе она навсегда занимает слот.
            self.close_session(slot);
            self.toast("Нет свободного окна для терминала");
            return None;
        }
        {
            self.d.windows[i].session = slot;
            let mut t = [0u8; 32];
            let mut n = 0usize;
            push_str(&mut t, &mut n, "Терминал ");
            push_num(&mut t, &mut n, slot as i64 + 1);
            let s = core::str::from_utf8(&t[..n]).unwrap_or("Терминал");
            self.d.windows[i].set_title(s);
        }
        Some(slot)
    }

    fn close_session(&mut self, slot: usize) {
        if slot >= MAX_SESS || !self.d.sessions[slot].used {
            return;
        }
        let pid = {
            let s = &mut self.d.sessions[slot];
            if s.write_fd >= 0 {
                close(s.write_fd as u64);
            }
            if s.read_fd >= 0 {
                close(s.read_fd as u64);
            }
            s.pid
        };
        if pid != 0 {
            // SIGKILL разбудит ребёнка, даже если он в hlt внутри syscall
            // (pipe/readline проверяют signal_pending). UI не ждёт waitpid.
            let _ = kill(pid as u64, SIGKILL as u64);
            self.schedule_reap(pid);
        }
        self.d.sessions[slot] = Session::empty();
    }

    fn drain(&mut self, slot: usize) {
        if slot >= MAX_SESS || !self.d.sessions[slot].used {
            return;
        }
        let mut buf = [0u8; 256];
        let mut rounds = 0;
        loop {
            let fd = self.d.sessions[slot].read_fd;
            if fd < 0 {
                break;
            }
            let entries = [(POLL_PIPE_READ, fd as u32)];
            if poll(&entries, 0) == 0 {
                break;
            }
            let n = read(fd as u64, &mut buf);
            if n <= 0 {
                // EOF: ребёнок закрыл вывод. Закрываем fd, но не блокируем
                // цикл на waitpid: живого ребёнка соберёт reap_children.
                self.d.sessions[slot].alive = false;
                let pid = {
                    let s = &mut self.d.sessions[slot];
                    if s.read_fd >= 0 {
                        close(s.read_fd as u64);
                        s.read_fd = -1;
                    }
                    s.pid
                };
                if pid != 0 {
                    if kill(pid as u64, 0) != 0 {
                        let _ = waitpid(pid as u64);
                        self.d.sessions[slot].pid = 0;
                    } else {
                        self.schedule_reap(pid);
                    }
                }
                break;
            }
            self.d.sessions[slot].feed(&buf[..n as usize]);
            rounds += 1;
            if rounds >= 64 {
                break;
            }
        }
    }

    fn send_session(&mut self, slot: usize, bytes: &[u8]) {
        if slot >= MAX_SESS || !self.d.sessions[slot].used {
            return;
        }
        let fd = self.d.sessions[slot].write_fd;
        if fd < 0 || !self.d.sessions[slot].alive {
            return;
        }
        let _ = write(fd as u64, bytes);
    }
}

// --- файлы ----------------------------------------------------------------

impl<'a> Ui<'a> {
    fn files_enter(&mut self) {
        if self.d.editor.dirty { self.toast("Сохраните или закройте изменённый документ"); return; }
        if self.d.files.count == 0 {
            return;
        }
        let mut name = [0u8; 64];
        let line = self.d.files.line(self.d.files.sel);
        let n = line.len().min(64);
        name[..n].copy_from_slice(&line[..n]);
        if n == 0 {
            return;
        }
        let is_dir = name[n - 1] == b'/';
        let mut path = [0u8; 64];
        let mut pl = self.d.files.cwd_len;
        path[..pl].copy_from_slice(&self.d.files.cwd[..pl]);
        if is_dir {
            // Убираем завершающий слэш имени.
            let comp = &name[..n - 1];
            if comp == b".." {
                if pl > 1 {
                    pl -= 1;
                    while pl > 1 && path[pl - 1] != b'/' {
                        pl -= 1;
                    }
                }
                self.d.files.cwd_len = pl;
                self.d.files.sel = 0;
                self.d.files.refresh();
                return;
            }
            if pl + comp.len() <= path.len() {
                if pl > 1 || path[0] != b'/' {
                    path[pl] = b'/';
                    pl += 1;
                }
                path[pl..pl + comp.len()].copy_from_slice(comp);
                pl += comp.len();
                if let Ok(p) = core::str::from_utf8(&path[..pl]) {
                    self.d.files.set_cwd(p);
                    self.d.files.refresh();
                }
            }
        } else {
            if pl + 1 + n <= path.len() {
                if pl > 1 || path[0] != b'/' {
                    path[pl] = b'/';
                    pl += 1;
                }
                path[pl..pl + n].copy_from_slice(&name[..n]);
                pl += n;
                if let Ok(p) = core::str::from_utf8(&path[..pl]) {
                    if self.d.editor.load(p) {
                        self.open_window(Kind::Editor, Rect::new(520, 120, 620, 520));
                        self.toast("Файл открыт в редакторе");
                    } else {
                        self.toast("Не удалось прочитать файл");
                    }
                }
            }
        }
    }
}

// --- ввод -----------------------------------------------------------------

impl<'a> Ui<'a> {
    fn on_key(&mut self, key: u8) {
        self.d.metrics.keys += 1;

        // Служебные клавиши работают всегда: снимок состояния и выход не
        // должны зависеть от того, открыто ли меню или модальное окно.
        if key == 0x04 {
            self.dump();
            return;
        }
        if key == 0x11 {
            if self.d.editor.dirty {
                self.d.view=View::Desktop;
                self.open_window(Kind::Editor,Rect::new(520,120,620,520));
                self.toast("Сохраните или закройте документ перед выходом");
                return;
            }
            fb_restore();
            exit(0);
        }

        if self.d.prompt != 0 {
            match key {
                b'y' | b'Y' => {
                    if self.d.editor.save() >= 0 {
                        let w = self.d.prompt_win;
                        self.d.prompt = 0;
                        self.d.editor.dirty = false;
                        self.close_window(w);
                        self.toast("Файл сохранён");
                    } else {
                        self.toast("Не удалось сохранить файл");
                    }
                }
                b'n' | b'N' => {
                    self.d.editor.dirty = false;
                    let w = self.d.prompt_win;
                    self.d.prompt = 0;
                    self.close_window(w);
                }
                0x1B => self.d.prompt = 0,
                _ => {}
            }
            return;
        }

        if self.d.launcher {
            let filtered = self.launcher_filter();
            match key {
                KEY_UP => {
                    if let Some(i) = (0..self.d.launcher_sel).rev().find(|i| filtered[*i]) {
                        self.d.launcher_sel=i;
                    }
                }
                KEY_DOWN => {
                    if let Some(i) = (self.d.launcher_sel+1..LAUNCH_ITEMS.len()).find(|i| filtered[*i]) {
                        self.d.launcher_sel=i;
                    }
                }
                0x08 | 0x7F => {
                    if self.d.launcher_len > 0 { self.d.launcher_len -= 1; }
                }
                b'\n' => {
                    if filtered[self.d.launcher_sel] {
                        self.d.launcher = false;
                        self.launcher_action(self.d.launcher_sel);
                    }
                }
                0x1B => self.d.launcher = false,
                k if (k as char).is_ascii_alphanumeric() || k == b' ' => {
                    if self.d.launcher_len < self.d.launcher_query.len() {
                        self.d.launcher_query[self.d.launcher_len] = k;
                        self.d.launcher_len += 1;
                    }
                }
                _ => {}
            }
            let filtered = self.launcher_filter();
            if !filtered[self.d.launcher_sel] {
                if let Some(i) = filtered.iter().position(|v| *v) { self.d.launcher_sel=i; }
            }
            return;
        }

        if self.d.mode != 0 {
            self.move_resize(key);
            return;
        }

        // Глобальные клавиши.
        match key {
            KEY_F1 => {
                self.d.view = if self.d.view == View::Hub {
                    View::Desktop
                } else {
                    View::Hub
                };
                return;
            }
            KEY_F2 => {
                self.d.launcher = !self.d.launcher;
                self.d.launcher_len = 0;
                return;
            }
            KEY_F3 => {
                self.d.view = View::Desktop;
                self.d.files.refresh();
                self.open_window(Kind::Files, Rect::new(70, TOPBAR + 40, 520, 460));
                return;
            }
            KEY_F4 => {
                self.d.view = View::Desktop;
                if self.d.editor.name_len == 0 {
                    if !self.d.editor.load("/mnt/note.txt") {
                        self.d.editor.name[..13].copy_from_slice(b"/mnt/note.txt");
                        self.d.editor.name_len = 13;
                    }
                }
                self.open_window(Kind::Editor, Rect::new(520, 120, 620, 520));
                return;
            }
            KEY_F5 => {
                self.d.view = View::Desktop;
                self.d.procs.refresh();
                self.open_window(Kind::Procs, Rect::new(300, TOPBAR + 60, 620, 460));
                return;
            }
            KEY_F6 => {
                self.d.view = View::Desktop;
                self.open_window(Kind::Settings, Rect::new(360, TOPBAR + 80, 520, 420));
                return;
            }
            KEY_F7 => {
                self.d.mode = if self.d.mode == 1 { 0 } else { 1 };
                return;
            }
            KEY_F8 => {
                self.d.mode = if self.d.mode == 2 { 0 } else { 2 };
                return;
            }
            KEY_F9 => {
                if let Some(i) = self.focused_index() {
                    self.d.windows[i].minimized = true;
                    self.focus_next();
                }
                return;
            }
            0x0E => {
                self.d.view = View::Desktop;
                self.open_terminal();
                return;
            }
            0x17 => {
                if let Some(i) = self.focused_index() {
                    self.close_window(i);
                }
                return;
            }
            0x19 => {
                self.d.show_metrics = !self.d.show_metrics;
                return;
            }
            0x1B => {
                // Esc выходит из режимов и хаба, но не закрывает окна:
                // закрытие — осознанное действие (Ctrl+W).
                if self.d.view == View::Hub {
                    self.d.view = View::Desktop;
                } else {
                    self.d.mode = 0;
                }
                return;
            }
            b'\t' => {
                self.focus_next();
                return;
            }
            _ => {}
        }

        if self.d.view == View::Hub {
            return;
        }

        let Some(i) = self.focused_index() else {
            return;
        };
        let kind = self.d.windows[i].kind;
        match kind {
            Kind::Terminal => {
                let slot = self.d.windows[i].session;
                let mut b = [0u8; 4];
                let n = match key {
                    b'\n' => {
                        b[0] = b'\n';
                        1
                    }
                    0x08 | 0x7F => {
                        b[0] = 0x08;
                        1
                    }
                    0x03 => {
                        b[0] = 0x03;
                        1
                    }
                    KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT => {
                        b[0] = key;
                        1
                    }
                    k if k >= 0x20 && k < 0x7F => {
                        b[0] = k;
                        1
                    }
                    _ => 0,
                };
                if n > 0 {
                    self.send_session(slot, &b[..n]);
                }
            }
            Kind::Files => match key {
                KEY_UP => {
                    if self.d.files.sel > 0 {
                        self.d.files.sel -= 1;
                    }
                }
                KEY_DOWN => {
                    if self.d.files.sel + 1 < self.d.files.count {
                        self.d.files.sel += 1;
                    }
                }
                b'\n' => self.files_enter(),
                b'r' => self.d.files.refresh(),
                b'/' => {
                    self.d.files.set_cwd("/");
                    self.d.files.refresh();
                },
                _ => {}
            },
            Kind::Procs => match key {
                KEY_UP => {
                    if self.d.procs.sel > 0 {
                        self.d.procs.sel -= 1;
                    }
                }
                KEY_DOWN => {
                    if self.d.procs.sel + 1 < self.d.procs.count() {
                        self.d.procs.sel += 1;
                    }
                }
                b'r' => self.d.procs.refresh(),
                b'k' => {
                    if let Some(pid) = self.d.procs.selected_pid() {
                        if kill(pid as u64, SIGTERM as u64) == 0 {
                            self.toast("Процесс завершён");
                        } else {
                            self.toast("Не удалось завершить процесс");
                        }
                        self.d.procs.refresh();
                    }
                }
                _ => {}
            },
            Kind::Editor => match key {
                0x13 => {
                    if self.d.editor.save() >= 0 {
                        self.toast("Файл сохранён");
                    } else {
                        self.toast("Не удалось сохранить файл");
                    }
                }
                b'\n' => self.d.editor.insert(b'\n'),
                0x08 | 0x7F => self.d.editor.backspace(),
                KEY_LEFT => self.d.editor.left(),
                KEY_RIGHT => self.d.editor.right(),
                KEY_UP => self.d.editor.up(),
                KEY_DOWN => self.d.editor.down(),
                k if k >= 0x20 && k < 0x7F => self.d.editor.insert(k),
                _ => {}
            },
            Kind::Settings => {},
            Kind::Help => {}
        }
    }

    fn move_resize(&mut self, key: u8) {
        match key {
            KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT => {
                if let Some(i) = self.focused_index() {
                    self.d.windows[i].restore = None;
                    let r = self.d.windows[i].r;
                    let (dx,dy) = match key { KEY_UP=>(0,-8),KEY_DOWN=>(0,8),KEY_LEFT=>(-8,0),_=>(8,0) };
                    self.d.windows[i].r = if self.d.mode==1 {
                        clamp_rect(Rect::new(r.x+dx,r.y+dy,r.w,r.h))
                    } else { desktop_geom::resize(r,2|8,dx,dy) };
                }
            }
            0x1B | b'\n' => self.d.mode = 0,
            _ => {}
        }
    }

    fn launcher_action(&mut self, sel: usize) {
        match sel {
            0 => self.d.view = View::Hub,
            1 => {
                self.d.view = View::Desktop;
                self.open_terminal();
            }
            2 => {
                self.d.view = View::Desktop;
                self.d.files.refresh();
                self.open_window(Kind::Files, Rect::new(70, TOPBAR + 40, 520, 460));
            }
            3 => {
                self.d.view = View::Desktop;
                if self.d.editor.name_len == 0 {
                    if !self.d.editor.load("/mnt/note.txt") {
                        self.d.editor.name[..13].copy_from_slice(b"/mnt/note.txt");
                        self.d.editor.name_len = 13;
                    }
                }
                self.open_window(Kind::Editor, Rect::new(520, 120, 620, 520));
            }
            4 => {
                self.d.view = View::Desktop;
                self.d.procs.refresh();
                self.open_window(Kind::Procs, Rect::new(300, TOPBAR + 60, 620, 460));
            }
            5 => {
                self.d.view = View::Desktop;
                self.open_window(Kind::Settings, Rect::new(360, TOPBAR + 80, 520, 420));
            }
            _ => {
                self.d.view = View::Desktop;
                self.open_window(Kind::Help, Rect::new(420, TOPBAR + 80, 520, 440));
            }
        }
    }
}

// --- главный цикл ---------------------------------------------------------

fn load_font(buf: *mut u8, cap: usize, path: &str) -> Option<Font<'static>> {
    let dst = unsafe { core::slice::from_raw_parts_mut(buf, cap) };
    let n = fread(path, dst);
    if n <= 0 {
        return None;
    }
    let data = unsafe { core::slice::from_raw_parts(buf as *const u8, n as usize) };
    Font::load(data)
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let started = time_ms();
    if !fb_init(W as u32, H as u32) {
        print("utui: fb_init failed\n");
        exit(1);
    }
    let Some((fw, fh, pitch, _bpp)) = fb_info() else {
        print("utui: no fb info\n");
        exit(1);
    };
    let Some(fb) = fb_map() else {
        print("utui: fb_map failed\n");
        exit(1);
    };
    unsafe {
        CANVAS = Canvas::new(fb, fw as i32, fh as i32, (pitch / 4) as i32);
    }

    let mono13 = load_font(
        unsafe { core::ptr::addr_of_mut!(MONO_BUF) as *mut u8 },
        32768,
        "/bin/mono13.fnt",
    );
    let mono16 = load_font(
        unsafe { core::ptr::addr_of_mut!(MONO16_BUF) as *mut u8 },
        46000,
        "/bin/mono16.fnt",
    );
    let sans18 = load_font(
        unsafe { core::ptr::addr_of_mut!(SANS_BUF) as *mut u8 },
        80000,
        "/bin/sans18.fnt",
    );
    let sans22 = load_font(
        unsafe { core::ptr::addr_of_mut!(SANS22_BUF) as *mut u8 },
        115000,
        "/bin/sans22.fnt",
    );
    let scale = config::DESKTOP_TEXT_SCALE;
    let fonts = Fonts {
        mono: if scale >= 125 { mono16.or(mono13) } else { mono13.or(mono16) },
        sans: if scale >= 125 { sans22.or(sans18) } else { sans18.or(sans22) },
        sans30: load_font(
            unsafe { core::ptr::addr_of_mut!(SANS30_BUF) as *mut u8 },
            210000,
            "/bin/sans30.fnt",
        ),
        display: load_font(
            unsafe { core::ptr::addr_of_mut!(DISPLAY_BUF) as *mut u8 },
            700000,
            "/bin/display64.fnt",
        ),
    };

    let d = unsafe { &mut *core::ptr::addr_of_mut!(DESKTOP) };
    let cv = unsafe { &mut *core::ptr::addr_of_mut!(CANVAS) };
    let mut ui = Ui { cv, fonts: &fonts, d };
    ui.d.object_loaded = unsafe {
        uobj::load(
            "/bin/object600.bin",
            core::slice::from_raw_parts_mut(
                core::ptr::addr_of_mut!(OBJ_BUF) as *mut u8,
                uobj::BYTES,
            ),
        )
    };
    ui.d.files.refresh();
    ui.d.procs.refresh();

    // Стартовый терминал, чтобы рабочий стол был живым сразу.
    ui.open_terminal();
    let dt0 = time_ms();
    ui.draw(true);
    ui.d.metrics.draw_ms = time_ms().saturating_sub(dt0);
    ui.d.metrics.startup_ms = time_ms().saturating_sub(started);
    print("[desktop ready]\n");

    loop {
        let t0 = time_ms();
        let mut entries = [(POLL_CONSOLE, 0u32); 2 + MAX_SESS];
        entries[1] = (POLL_MOUSE, 0);
        let mut ids = [usize::MAX; 2 + MAX_SESS];
        let mut n = 2usize;
        for i in 0..MAX_SESS {
            let s = &ui.d.sessions[i];
            if s.used && s.alive && s.read_fd >= 0 {
                entries[n] = (POLL_PIPE_READ, s.read_fd as u32);
                ids[n] = i;
                n += 1;
            }
        }
        let mask = poll(&entries[..n], 200);
        let mut dirty = false;
        let mut key_at = 0u64;
        if mask & 1 != 0 {
            let key = readkey();
            key_at = time_ms();
            ui.on_key(key);
            dirty = true;
        }
        if mask & 2 != 0 {
            ui.pointer_hide();
            let mut event = MouseEvent::default();
            for _ in 0..64 {
                if mouse_read(&mut event) != 1 { break; }
                dirty |= ui.on_mouse(event.dx, event.dy, event.buttons);
            }
            if !dirty { ui.pointer_show(); }
        }
        for s in 2..n {
            if mask & (1 << s) != 0 {
                let idx = ids[s];
                if idx != usize::MAX {
                    ui.drain(idx);
                    dirty = true;
                }
            }
        }
        if ui.d.toast_len > 0 && time_ms() >= ui.d.toast_until {
            ui.d.toast_len=0;
            dirty=true;
        }
        // Собираем уже завершённых детей, не блокируя цикл событий.
        ui.reap_children();

        // Часы обновляются раз в секунду; при простое — только верхняя панель.
        let secs = (time_ms() / 1000) as u32;
        if secs != ui.d.last_clock {
            ui.d.last_clock = secs;
            let info = sysinfo();
            let idle = info[SI_IDLE_TICKS];
            let total = info[SI_TOTAL_TICKS];
            let di = idle.saturating_sub(ui.d.prev_idle);
            let dt = total.saturating_sub(ui.d.prev_total);
            if dt > 0 {
                ui.d.cpu_permille = ((dt.saturating_sub(di.min(dt))) * 100 / dt) as i64;
            }
            ui.d.prev_idle = idle;
            ui.d.prev_total = total;
            if !dirty {
                // Частичная перерисовка: только верхняя панель.
                ui.pointer_hide();
                ui.draw_topbar();
                ui.pointer_show();
                ui.d.metrics.frames += 1;
                ui.d.metrics.partial += 1;
            }
        }

        if dirty {
            let dt0 = time_ms();
            ui.draw(true);
            let done = time_ms();
            ui.d.metrics.draw_ms = done.saturating_sub(dt0);
            if key_at != 0 {
                ui.d.metrics.last_latency_ms = done.saturating_sub(key_at);
            }
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    fb_restore();
    print("utui: panic\n");
    exit(-1);
}
