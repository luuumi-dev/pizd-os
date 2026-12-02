use crate::arch::x86_64::io::hlt;
use crate::drivers::{keyboard, serial, vga};
use crate::kernel::sync::IrqSpinLock;

pub const LINE_MAX: usize = 64;
const HIST_MAX: usize = 32;

struct HistoryState {
    lines: [[u8; LINE_MAX]; HIST_MAX],
    lens: [usize; HIST_MAX],
    count: usize,
}

impl HistoryState {
    const fn new() -> Self {
        Self {
            lines: [[0; LINE_MAX]; HIST_MAX],
            lens: [0; HIST_MAX],
            count: 0,
        }
    }

    fn push(&mut self, line: &[u8]) {
        if line.is_empty() {
            return;
        }
        if self.count > 0 {
            let last_idx = (self.count - 1) % HIST_MAX;
            if self.lens[last_idx] == line.len() && &self.lines[last_idx][..line.len()] == line {
                return;
            }
        }
        let idx = self.count % HIST_MAX;
        let len = line.len().min(LINE_MAX);
        self.lines[idx][..len].copy_from_slice(&line[..len]);
        self.lens[idx] = len;
        self.count += 1;
    }
}

static HISTORY: IrqSpinLock<HistoryState> = IrqSpinLock::new(HistoryState::new());

/// Сырое чтение одного нажатия: без разбора escape-последовательностей и без
/// редактирования строки. Нужно терминальному интерфейсу, которому важен сам
/// факт нажатия Esc.
pub fn input_pending() -> bool {
    keyboard::has_pending() || serial::has_pending()
}

pub fn read_key_raw() -> u8 {
    loop {
        if let Some(c) = keyboard::try_pop_char() {
            return c;
        }
        if let Some(c) = serial::try_read_byte() {
            return if c == b'\r' { b'\n' } else { c };
        }
        unsafe { hlt(); }
    }
}

pub fn read_key() -> u8 {
    loop {
        if let Some(c) = keyboard::try_pop_char() {
            return c;
        }
        if let Some(c) = serial::try_read_byte() {
            if c == 0x1B {
                if let Some(b'[') = wait_serial_short() {
                    if let Some(code) = wait_serial_short() {
                        match code {
                            b'A' => return keyboard::KEY_UP,
                            b'B' => return keyboard::KEY_DOWN,
                            b'C' => return keyboard::KEY_RIGHT,
                            b'D' => return keyboard::KEY_LEFT,
                            b'H' => return keyboard::KEY_HOME,
                            b'F' => return keyboard::KEY_END,
                            b'3' => {
                                let _ = wait_serial_short();
                                return keyboard::KEY_DEL;
                            }
                            b'5' => {
                                let _ = wait_serial_short();
                                return keyboard::KEY_PGUP;
                            }
                            b'6' => {
                                let _ = wait_serial_short();
                                return keyboard::KEY_PGDN;
                            }
                            _ => {}
                        }
                    }
                }
                continue;
            }
            return if c == b'\r' { b'\n' } else { c };
        }
        unsafe { hlt(); }
    }
}

fn wait_serial_short() -> Option<u8> {
    for _ in 0..10_000 {
        if let Some(b) = serial::try_read_byte() {
            return Some(b);
        }
    }
    None
}

fn redraw_line(prompt: &str, buf: &[u8], len: usize, cursor: usize) {
    crate::printk!("\r{}", prompt);
    for &b in &buf[..len] {
        crate::printk!("{}", b as char);
    }
    crate::printk!(" \x08");
    let back = len.saturating_sub(cursor);
    for _ in 0..back {
        serial::write_byte(0x08);
    }
    vga::move_cursor_left(back);
}

pub fn read_line<'a>(prompt: &str, out: &'a mut [u8; LINE_MAX]) -> Option<&'a str> {
    crate::printk!("{}", prompt);
    let mut len = 0usize;
    let mut cursor = 0usize;
    let mut hist_pos = HISTORY.lock().count;

    loop {
        let k = read_key();
        match k {
            b'\n' => {
                crate::printk!("\n");
                HISTORY.lock().push(&out[..len]);
                return core::str::from_utf8(&out[..len]).ok();
            }
            0x03 => {
                crate::printk!("^C\n");
                return None;
            }
            0x0C => {
                vga::clear();
                redraw_line(prompt, out, len, cursor);
            }
            keyboard::KEY_PGUP => vga::page_up(),
            keyboard::KEY_PGDN => vga::page_down(),
            keyboard::KEY_LEFT => {
                if cursor > 0 {
                    cursor -= 1;
                    serial::write_byte(0x08);
                    vga::move_cursor_left(1);
                }
            }
            keyboard::KEY_RIGHT => {
                if cursor < len {
                    crate::printk!("{}", out[cursor] as char);
                    cursor += 1;
                }
            }
            keyboard::KEY_HOME => {
                if cursor > 0 {
                    redraw_line(prompt, out, len, 0);
                    cursor = 0;
                }
            }
            keyboard::KEY_END => {
                if cursor < len {
                    redraw_line(prompt, out, len, len);
                    cursor = len;
                }
            }
            keyboard::KEY_UP => {
                let entry = {
                    let h = HISTORY.lock();
                    let min_pos = h.count.saturating_sub(HIST_MAX);
                    if hist_pos > min_pos {
                        hist_pos -= 1;
                        let idx = hist_pos % HIST_MAX;
                        let hlen = h.lens[idx];
                        let mut tmp = [0u8; LINE_MAX];
                        tmp[..hlen].copy_from_slice(&h.lines[idx][..hlen]);
                        Some((tmp, hlen))
                    } else {
                        None
                    }
                };
                if let Some((tmp, hlen)) = entry {
                    crate::printk!("\r{}", prompt);
                    for _ in 0..len {
                        crate::printk!(" ");
                    }
                    out[..hlen].copy_from_slice(&tmp[..hlen]);
                    len = hlen;
                    cursor = hlen;
                    redraw_line(prompt, out, len, cursor);
                }
            }
            keyboard::KEY_DOWN => {
                let next_entry = {
                    let h = HISTORY.lock();
                    if hist_pos < h.count {
                        hist_pos += 1;
                        if hist_pos == h.count {
                            Some(([0u8; LINE_MAX], 0))
                        } else {
                            let idx = hist_pos % HIST_MAX;
                            let hlen = h.lens[idx];
                            let mut tmp = [0u8; LINE_MAX];
                            tmp[..hlen].copy_from_slice(&h.lines[idx][..hlen]);
                            Some((tmp, hlen))
                        }
                    } else {
                        None
                    }
                };
                if let Some((tmp, hlen)) = next_entry {
                    crate::printk!("\r{}", prompt);
                    for _ in 0..len {
                        crate::printk!(" ");
                    }
                    out[..hlen].copy_from_slice(&tmp[..hlen]);
                    len = hlen;
                    cursor = hlen;
                    redraw_line(prompt, out, len, cursor);
                }
            }
            0x15 => {
                // Ctrl+U: очистить строку.
                len = 0;
                cursor = 0;
                redraw_line(prompt, out, len, cursor);
            }
            0x17 => {
                // Ctrl+W: удалить слово перед курсором.
                if cursor > 0 {
                    let mut start = cursor;
                    while start > 0 && out[start - 1] == b' ' {
                        start -= 1;
                    }
                    while start > 0 && out[start - 1] != b' ' {
                        start -= 1;
                    }
                    let removed = cursor - start;
                    for i in cursor..len {
                        out[i - removed] = out[i];
                    }
                    len -= removed;
                    cursor = start;
                    redraw_line(prompt, out, len, cursor);
                }
            }
            0x08 | 0x7F => {
                if cursor > 0 {
                    for i in cursor..len {
                        out[i - 1] = out[i];
                    }
                    len -= 1;
                    cursor -= 1;
                    redraw_line(prompt, out, len, cursor);
                }
            }
            keyboard::KEY_DEL => {
                if cursor < len {
                    for i in (cursor + 1)..len {
                        out[i - 1] = out[i];
                    }
                    len -= 1;
                    redraw_line(prompt, out, len, cursor);
                }
            }
            c if c >= 0x20 && c < 0x7F => {
                if len < LINE_MAX - 1 {
                    for i in (cursor..len).rev() {
                        out[i + 1] = out[i];
                    }
                    out[cursor] = c;
                    len += 1;
                    cursor += 1;
                    if cursor == len {
                        crate::printk!("{}", c as char);
                    } else {
                        redraw_line(prompt, out, len, cursor);
                    }
                }
            }
            _ => {}
        }
    }
}
