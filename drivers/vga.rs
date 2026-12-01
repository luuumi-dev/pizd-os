use crate::arch::x86_64::io::outb;
use crate::kernel::sync::IrqSpinLock;
use core::sync::atomic::{AtomicBool, Ordering};

const VGA_ADDR: usize = 0xB8000;
pub const ROWS: usize = 25;
pub const COLS: usize = 80;
const SCROLL_LINES: usize = 256;

struct VgaState {
    ring: [u16; SCROLL_LINES * COLS],
    cur_line: usize,
    col: usize,
    view_offset: usize,
    total_lines: usize,
    color: u8,
}

impl VgaState {
    const fn new() -> Self {
        Self {
            ring: [0x0F20; SCROLL_LINES * COLS],
            cur_line: 0,
            col: 0,
            view_offset: 0,
            total_lines: 1,
            color: 0x0F,
        }
    }

    fn clear(&mut self) {
        let blank = ((self.color as u16) << 8) | (b' ' as u16);
        self.ring.fill(blank);
        self.cur_line = 0;
        self.col = 0;
        self.view_offset = 0;
        self.total_lines = 1;
        unsafe { self.render(); }
    }

    fn newline(&mut self) {
        self.col = 0;
        self.cur_line = (self.cur_line + 1) % SCROLL_LINES;
        if self.total_lines < SCROLL_LINES {
            self.total_lines += 1;
        }
        let blank = ((self.color as u16) << 8) | (b' ' as u16);
        let base = self.cur_line * COLS;
        for c in 0..COLS {
            self.ring[base + c] = blank;
        }
        self.view_offset = 0;
    }

    unsafe fn render(&mut self) {
        let buf = VGA_ADDR as *mut u16;
        let visible_lines = self.total_lines.min(ROWS);
        let bottom = self.cur_line;
        let max_scroll = self.total_lines.saturating_sub(ROWS);
        if self.view_offset > max_scroll {
            self.view_offset = max_scroll;
        }

        let start_from_bottom = visible_lines - 1 + self.view_offset;
        for r in 0..ROWS {
            if r < visible_lines {
                let back = start_from_bottom - r;
                let line_idx = (bottom + SCROLL_LINES - back) % SCROLL_LINES;
                let src = line_idx * COLS;
                for c in 0..COLS {
                    buf.add(r * COLS + c).write_volatile(self.ring[src + c]);
                }
            } else {
                let blank = ((self.color as u16) << 8) | (b' ' as u16);
                for c in 0..COLS {
                    buf.add(r * COLS + c).write_volatile(blank);
                }
            }
        }

        let cursor_row = if self.view_offset == 0 {
            visible_lines - 1
        } else {
            ROWS - 1
        };
        update_hw_cursor(cursor_row, self.col);
    }

    fn write_byte_inner(&mut self, b: u8) {
        if self.view_offset != 0 {
            self.view_offset = 0;
        }
        match b {
            b'\n' => {
                self.newline();
                unsafe { self.render(); }
            }
            b'\r' => {
                self.col = 0;
                let visible_lines = self.total_lines.min(ROWS);
                unsafe { update_hw_cursor(visible_lines - 1, self.col); }
            }
            0x08 => {
                if self.col > 0 {
                    self.col -= 1;
                    let blank = ((self.color as u16) << 8) | (b' ' as u16);
                    self.ring[self.cur_line * COLS + self.col] = blank;
                    unsafe { self.render(); }
                }
            }
            c => {
                let entry = ((self.color as u16) << 8) | (c as u16);
                self.ring[self.cur_line * COLS + self.col] = entry;
                self.col += 1;
                if self.col >= COLS {
                    self.newline();
                }
                unsafe { self.render(); }
            }
        }
    }
}

static VGA: IrqSpinLock<VgaState> = IrqSpinLock::new(VgaState::new());

unsafe fn update_hw_cursor(row: usize, col: usize) {
    let pos = (row * COLS + col) as u16;
    outb(0x3D4, 0x0F);
    outb(0x3D5, (pos & 0xFF) as u8);
    outb(0x3D4, 0x0E);
    outb(0x3D5, ((pos >> 8) & 0xFF) as u8);
}

/// Пока TUI владеет экраном, обычный вывод консоли подавляется, чтобы
/// сообщения ядра не рвали кадр.
static QUIET: AtomicBool = AtomicBool::new(false);

pub fn set_quiet(on: bool) {
    QUIET.store(on, Ordering::Relaxed);
}

pub fn is_quiet() -> bool {
    QUIET.load(Ordering::Relaxed)
}

/// Копирует прямоугольник ячеек прямо в видеопамять.
///
/// Ячейка — u16: младший байт символ, старший атрибут. Для полной строки
/// используется одно копирование вместо посимвольных записей: TUI
/// перерисовывается целиком на каждое нажатие, и это должно быть дёшево.
pub fn blit(x: usize, y: usize, w: usize, h: usize, cells: &[u16]) {
    if w == 0 || h == 0 || x >= COLS || y >= ROWS {
        return;
    }
    let w = w.min(COLS - x);
    let h = h.min(ROWS - y);
    let _guard = VGA.lock();
    unsafe {
        let base = VGA_ADDR as *mut u16;
        if x == 0 && w == COLS {
            let n = w * h;
            if cells.len() >= n {
                core::ptr::copy_nonoverlapping(cells.as_ptr(), base.add(y * COLS), n);
            }
            return;
        }
        for row in 0..h {
            for col in 0..w {
                let cell = *cells.get(row * w + col).unwrap_or(&0x0F20);
                base.add((y + row) * COLS + x + col).write_volatile(cell);
            }
        }
    }
}

/// Выгружает видимый экран как текст (для диагностики и тестов).
pub fn dump_text(out: &mut [u8]) -> usize {
    let _guard = VGA.lock();
    let mut n = 0usize;
    unsafe {
        let base = VGA_ADDR as *const u16;
        for row in 0..ROWS {
            let mut line = [b' '; COLS];
            let mut len = 0usize;
            for col in 0..COLS {
                let cell = base.add(row * COLS + col).read_volatile();
                let ch = (cell & 0xFF) as u8;
                line[col] = if ch == 0 { b' ' } else { ch };
                if ch != b' ' {
                    len = col + 1;
                }
            }
            let take = len.min(out.len().saturating_sub(n));
            out[n..n + take].copy_from_slice(&line[..take]);
            n += take;
            if n < out.len() {
                out[n] = b'\n';
                n += 1;
            }
        }
    }
    n
}

pub fn init() {
    let mut v = VGA.lock();
    v.color = (crate::sysconf::VGA_BG << 4) | (crate::sysconf::VGA_FG & 0x0F);
    v.clear();
}

/// Перерисовывает сохранённый экран после возврата из графического режима.
pub fn redraw() {
    let mut v = VGA.lock();
    unsafe { v.render(); }
}

pub fn set_color(fg: u8, bg: u8) {
    VGA.lock().color = (bg << 4) | (fg & 0x0F);
}

pub fn clear() {
    VGA.lock().clear();
}

pub fn page_up() {
    let mut v = VGA.lock();
    let max_scroll = v.total_lines.saturating_sub(ROWS);
    v.view_offset = (v.view_offset + 10).min(max_scroll);
    unsafe { v.render(); }
}

pub fn page_down() {
    let mut v = VGA.lock();
    v.view_offset = v.view_offset.saturating_sub(10);
    unsafe { v.render(); }
}

pub fn move_cursor_left(n: usize) {
    let mut v = VGA.lock();
    v.col = v.col.saturating_sub(n);
    let visible_lines = v.total_lines.min(ROWS);
    unsafe { update_hw_cursor(visible_lines - 1, v.col); }
}

pub fn write_byte(b: u8) {
    if is_quiet() {
        return;
    }
    VGA.lock().write_byte_inner(b);
}

/// Lock-free emergency write for panic/fatal exception paths.
pub unsafe fn emergency_write_byte(b: u8) {
    VGA.force_get_unchecked().write_byte_inner(b);
}
