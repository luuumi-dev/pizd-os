use crate::arch::x86_64::io::{inb, outb};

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

pub fn try_read_byte() -> Option<u8> {
    unsafe {
        if (inb(COM1 + 5) & 0x01) != 0 {
            Some(inb(COM1))
        } else {
            None
        }
    }
}
