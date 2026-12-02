use crate::arch::x86_64::io::inb;
use crate::kernel::sync::IrqSpinLock;

pub const KEY_UP: u8 = 0x80;
pub const KEY_DOWN: u8 = 0x81;
pub const KEY_LEFT: u8 = 0x82;
pub const KEY_RIGHT: u8 = 0x83;
pub const KEY_HOME: u8 = 0x84;
pub const KEY_END: u8 = 0x85;
pub const KEY_PGUP: u8 = 0x86;
pub const KEY_PGDN: u8 = 0x87;
pub const KEY_DEL: u8 = 0x88;

const KBD_CAP: usize = 256;

struct KbdState {
    buf: [u8; KBD_CAP],
    head: usize,
    tail: usize,
    shift: bool,
    ctrl: bool,
    extended: bool,
}

impl KbdState {
    const fn new() -> Self {
        Self {
            buf: [0; KBD_CAP],
            head: 0,
            tail: 0,
            shift: false,
            ctrl: false,
            extended: false,
        }
    }

    fn push(&mut self, k: u8) {
        let next = (self.head + 1) % KBD_CAP;
        if next != self.tail {
            self.buf[self.head] = k;
            self.head = next;
        }
    }

    fn pop(&mut self) -> Option<u8> {
        if self.head == self.tail {
            None
        } else {
            let c = self.buf[self.tail];
            self.tail = (self.tail + 1) % KBD_CAP;
            Some(c)
        }
    }
}

static KBD: IrqSpinLock<KbdState> = IrqSpinLock::new(KbdState::new());

static SCANCODE_MAP: [u8; 58] = [
    0, 27, b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'0', b'-', b'=', 0x08,
    b'\t', b'q', b'w', b'e', b'r', b't', b'y', b'u', b'i', b'o', b'p', b'[', b']', b'\n',
    0, b'a', b's', b'd', b'f', b'g', b'h', b'j', b'k', b'l', b';', b'\'', b'`',
    0, b'\\', b'z', b'x', b'c', b'v', b'b', b'n', b'm', b',', b'.', b'/', 0,
    b'*', 0, b' ',
];

static SCANCODE_SHIFT: [u8; 58] = [
    0, 27, b'!', b'@', b'#', b'$', b'%', b'^', b'&', b'*', b'(', b')', b'_', b'+', 0x08,
    b'\t', b'Q', b'W', b'E', b'R', b'T', b'Y', b'U', b'I', b'O', b'P', b'{', b'}', b'\n',
    0, b'A', b'S', b'D', b'F', b'G', b'H', b'J', b'K', b'L', b':', b'"', b'~',
    0, b'|', b'Z', b'X', b'C', b'V', b'B', b'N', b'M', b'<', b'>', b'?', 0,
    b'*', 0, b' ',
];

pub fn handle_irq() {
    let status = unsafe { inb(0x64) };
    if status & 1 == 0 || status & 0x20 != 0 { return; }
    let sc = unsafe { inb(0x60) };
    let mut kbd = KBD.lock();

    if sc == 0xE0 {
        kbd.extended = true;
        return;
    }
    if kbd.extended {
        kbd.extended = false;
        if (sc & 0x80) != 0 {
            return;
        }
        match sc {
            0x48 => kbd.push(KEY_UP),
            0x50 => kbd.push(KEY_DOWN),
            0x4B => kbd.push(KEY_LEFT),
            0x4D => kbd.push(KEY_RIGHT),
            0x47 => kbd.push(KEY_HOME),
            0x4F => kbd.push(KEY_END),
            0x49 => kbd.push(KEY_PGUP),
            0x51 => kbd.push(KEY_PGDN),
            0x53 => kbd.push(KEY_DEL),
            _ => {}
        }
        return;
    }

    match sc {
        0x2A | 0x36 => { kbd.shift = true; return; }
        0xAA | 0xB6 => { kbd.shift = false; return; }
        0x1D => { kbd.ctrl = true; return; }
        0x9D => { kbd.ctrl = false; return; }
        _ => {}
    }

    if (sc & 0x80) != 0 {
        return;
    }

    // F1..F10 (0x3B..0x44) отдаём отдельными кодами 0x90..0x99.
    if (0x3B..=0x44).contains(&sc) {
        kbd.push(0x90 + (sc - 0x3B));
        return;
    }

    if (sc as usize) < SCANCODE_MAP.len() {
        let mut ch = if kbd.shift {
            SCANCODE_SHIFT[sc as usize]
        } else {
            SCANCODE_MAP[sc as usize]
        };
        if kbd.ctrl && ch >= b'a' && ch <= b'z' {
            ch = ch - b'a' + 1;
        }
        if ch != 0 {
            if ch == 0x03 {
                // Ctrl+C: просим ядро прервать программу на переднем плане.
                crate::kernel::sched::request_interrupt();
            }
            kbd.push(ch);
        }
    }
}

pub fn has_pending() -> bool {
    let kbd = KBD.lock();
    kbd.head != kbd.tail
}

pub fn try_pop_char() -> Option<u8> {
    KBD.lock().pop()
}
