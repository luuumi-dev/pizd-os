//! utui — терминальный интерфейс: ASCII-графика прямо в текстовом экране.
//!
//! Экран перерисовывается в собственный буфер и отдаётся одним вызовом
//! `screen_blit`, поэтому на кадр приходится один системный вызов и одно
//! копирование в видеопамять. Никакой посимвольной работы через консоль.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

const W: usize = 80;
const H: usize = 25;

const ATTR_NORMAL: u16 = 0x07;
const ATTR_BAR: u16 = 0x70;
const ATTR_ACTIVE: u16 = 0x0F;
const ATTR_SEL: u16 = 0x70;
const ATTR_DIM: u16 = 0x08;
const ATTR_TITLE: u16 = 0x0B;

const TABS: [&str; 3] = ["Files", "Procs", "About"];

struct Ui {
    cells: [u16; W * H],
}

impl Ui {
    fn new() -> Self {
        Self {
            cells: [(ATTR_NORMAL << 8) | b' ' as u16; W * H],
        }
    }

    fn put(&mut self, x: usize, y: usize, ch: u8, attr: u16) {
        if x < W && y < H {
            self.cells[y * W + x] = (attr << 8) | ch as u16;
        }
    }

    fn text(&mut self, x: usize, y: usize, s: &str, attr: u16) {
        for (i, byte) in s.bytes().enumerate() {
            self.put(x + i, y, byte, attr);
        }
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, ch: u8, attr: u16) {
        for row in 0..h {
            for col in 0..w {
                self.put(x + col, y + row, ch, attr);
            }
        }
    }

    /// Рамка из ASCII: +, -, |.
    fn frame(&mut self, x: usize, y: usize, w: usize, h: usize, title: &str, attr: u16) {
        if w < 2 || h < 2 {
            return;
        }
        for col in 0..w {
            let ch = if col == 0 || col + 1 == w { b'+' } else { b'-' };
            self.put(x + col, y, ch, attr);
            self.put(x + col, y + h - 1, ch, attr);
        }
        for row in 1..h - 1 {
            self.put(x, y + row, b'|', attr);
            self.put(x + w - 1, y + row, b'|', attr);
        }
        if !title.is_empty() && w > title.len() + 4 {
            self.text(x + 2, y, " ", attr);
            self.text(x + 3, y, title, ATTR_TITLE);
        }
    }

    fn flush(&self) {
        screen_blit(0, 0, W, H, &self.cells);
    }
}

struct Files {
    text: [u8; 512],
    len: usize,
    /// Смещения начала строк в `text`.
    starts: [u16; 32],
    count: usize,
}

impl Files {
    fn new() -> Self {
        Self {
            text: [0; 512],
            len: 0,
            starts: [0; 32],
            count: 0,
        }
    }

    fn refresh(&mut self) {
        let n = list("/mnt", &mut self.text);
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

struct Procs {
    text: [u8; 512],
    len: usize,
}

impl Procs {
    fn new() -> Self {
        Self {
            text: [0; 512],
            len: 0,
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
}

fn draw(ui: &mut Ui, tab: usize, sel: usize, files: &Files, procs: &Procs) {
    ui.fill(0, 0, W, H, b' ', ATTR_NORMAL);

    // Строка меню.
    ui.fill(0, 0, W, 1, b' ', ATTR_BAR);
    ui.text(1, 0, "RUSTOS", ATTR_ACTIVE);
    let mut x = 12;
    for (i, name) in TABS.iter().enumerate() {
        let attr = if i == tab { ATTR_ACTIVE } else { ATTR_BAR };
        ui.text(x, 0, name, attr);
        x += name.len() + 3;
    }

    // Основная панель.
    ui.frame(0, 1, W, 22, TABS[tab], ATTR_NORMAL);

    match tab {
        0 => {
            if files.count == 0 {
                ui.text(2, 3, "(empty or /mnt not mounted)", ATTR_DIM);
            }
            let visible = 19usize;
            let first = if sel >= visible { sel + 1 - visible } else { 0 };
            for row in 0..visible {
                let index = first + row;
                if index >= files.count {
                    break;
                }
                let y = 3 + row;
                let attr = if index == sel { ATTR_SEL } else { ATTR_NORMAL };
                if index == sel {
                    ui.fill(1, y, W - 2, 1, b' ', attr);
                }
                let line = files.line(index);
                if let Ok(text) = core::str::from_utf8(line) {
                    ui.text(3, y, text, attr);
                }
            }
        }
        1 => {
            let visible = 20usize;
            let first = if sel >= visible { sel + 1 - visible } else { 0 };
            for row in 0..visible {
                let y = 2 + row;
                let attr = if first + row == sel { ATTR_SEL } else { ATTR_NORMAL };
                if first + row == sel {
                    ui.fill(1, y, W - 2, 1, b' ', attr);
                }
                let line = procs.line(first + row);
                if let Ok(text) = core::str::from_utf8(line) {
                    ui.text(3, y, text, attr);
                }
            }
        }
        _ => {
            ui.text(3, 3, "RUSTOS: own kernel, own ABI, own shell.", ATTR_NORMAL);
            ui.text(3, 4, "Ring 3 processes, fork/exec, signals, permissions.", ATTR_NORMAL);
            ui.text(3, 5, "RUSTFS on VirtIO disk, TCP/IP and DNS.", ATTR_NORMAL);
            ui.text(3, 7, "This interface is ASCII graphics drawn into", ATTR_DIM);
            ui.text(3, 8, "the text screen; one blit per frame.", ATTR_DIM);
        }
    }

    // Строка состояния.
    ui.fill(0, 23, W, 1, b' ', ATTR_BAR);
    let mut status = [0u8; 64];
    let mut n = 0usize;
    for part in ["tab: ", TABS[tab], "   sel: "] {
        for b in part.bytes() {
            if n < status.len() {
                status[n] = b;
                n += 1;
            }
        }
    }
    let digits = if sel >= 10 { 2 } else { 1 };
    for i in (0..digits).rev() {
        if n < status.len() {
            status[n] = b'0' + ((sel / pow10(i)) % 10) as u8;
            n += 1;
        }
    }
    if let Ok(text) = core::str::from_utf8(&status[..n]) {
        ui.text(1, 23, text, ATTR_BAR);
    }

    ui.text(1, 24, "Tab/left/right switch  up/down move  r refresh  s dump  Esc exit", ATTR_DIM);
}

fn pow10(n: usize) -> usize {
    match n {
        0 => 1,
        1 => 10,
        2 => 100,
        _ => 1000,
    }
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let (rows, cols) = screen_info();
    if rows < 25 || cols < 80 {
        print("utui: needs an 80x25 text screen\n");
        exit(1);
    }

    screen_quiet(true);

    let mut ui = Ui::new();
    let mut files = Files::new();
    let mut procs = Procs::new();
    files.refresh();
    procs.refresh();

    let mut tab = 0usize;
    let mut sel = 0usize;
    draw(&mut ui, tab, sel, &files, &procs);
    ui.flush();

    loop {
        let key = readkey();
        match key {
            0x1B => break,
            0x09 | 0x83 => {
                tab = (tab + 1) % TABS.len();
                sel = 0;
            }
            0x82 => {
                tab = (tab + TABS.len() - 1) % TABS.len();
                sel = 0;
            }
            0x80 => {
                if sel > 0 {
                    sel -= 1;
                }
            }
            0x81 => {
                let limit = match tab {
                    0 => files.count,
                    1 => 24,
                    _ => 0,
                };
                if sel + 1 < limit {
                    sel += 1;
                }
            }
            b'r' => {
                files.refresh();
                procs.refresh();
            }
            b's' => {
                // Снимок кадра в текстовом виде: полезно и по serial.
                let mut dump = [0u8; 2048];
                let n = screen_dump(&mut dump);
                if n > 0 {
                    write(1, &dump[..n as usize]);
                }
                continue;
            }
            _ => continue,
        }
        draw(&mut ui, tab, sel, &files, &procs);
        ui.flush();
    }

    screen_quiet(false);
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
