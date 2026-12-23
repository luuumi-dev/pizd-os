use crate::arch::x86_64::io::{inb, outb};
use crate::kernel::sync::IrqSpinLock;

const COM1: u16 = 0x3F8;

pub fn init() {
    unsafe {
        outb(COM1 + 1, 0x00); // Disable interrupts
        outb(COM1 + 3, 0x80); // Enable DLAB
        let divisor = 115200 / crate::sysconf::SERIAL_BAUD;
        outb(COM1, divisor as u8);
        outb(COM1 + 1, (divisor >> 8) as u8);
        outb(COM1 + 3, 0x03); // 8N1
        outb(COM1 + 2, 0xC7); // Enable FIFO
        outb(COM1 + 4, 0x0B); // IRQs enabled, RTS/DSR set
    }
}

pub fn write_byte(b: u8) {
    unsafe {
        while (inb(COM1 + 5) & 0x20) == 0 {}
        outb(COM1, b);
    }
}

// Таймер забирает UART в этот буфер, поэтому он должен вмещать пакетную
// вставку целиком: иначе ввод теряется при быстрой отправке.
const PENDING_CAP: usize = 1024;

struct Pending {
    buf: [u8; PENDING_CAP],
    len: usize,
}

impl Pending {
    const fn new() -> Self {
        Self { buf: [0; PENDING_CAP], len: 0 }
    }
}

static PENDING: IrqSpinLock<Pending> = IrqSpinLock::new(Pending::new());

/// Возвращает байт из UART и учитывает Ctrl+C до передачи байта потребителю:
/// консоль может прочитать UART раньше таймера, минуя буфер ожидания.
pub fn read_raw() -> Option<u8> {
    unsafe {
        if (inb(COM1 + 5) & 0x01) != 0 {
            let byte = inb(COM1);
            if byte == 0x03 {
                crate::kernel::sched::request_console_interrupt();
            }
            Some(byte)
        } else {
            None
        }
    }
}

/// Откладывает байт, уже вынутый из UART.
pub fn push_pending(b: u8) {
    let mut p = PENDING.lock();
    if p.len < PENDING_CAP {
        let i = p.len;
        p.buf[i] = b;
        p.len += 1;
    }
}

fn pop_pending() -> Option<u8> {
    let mut p = PENDING.lock();
    if p.len == 0 {
        return None;
    }
    let b = p.buf[0];
    for i in 1..p.len {
        p.buf[i - 1] = p.buf[i];
    }
    p.len -= 1;
    Some(b)
}

pub fn has_pending() -> bool {
    if PENDING.lock().len > 0 {
        return true;
    }
    unsafe { (inb(COM1 + 5) & 0x01) != 0 }
}

pub fn try_read_byte() -> Option<u8> {
    if let Some(b) = pop_pending() {
        return Some(b);
    }
    read_raw()
}
