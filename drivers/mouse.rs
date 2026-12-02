//! PS/2 auxiliary-port mouse. Events retain button transitions for the desktop.
use crate::abi::MouseEvent;
use crate::arch::x86_64::io::{inb, outb};
use crate::kernel::sync::IrqSpinLock;

const CAP: usize = 128;

struct Mouse {
    packet: [u8; 3],
    index: usize,
    events: [MouseEvent; CAP],
    head: usize,
    tail: usize,
}

impl Mouse {
    const fn new() -> Self {
        Self {
            packet: [0; 3], index: 0,
            events: [MouseEvent { dx: 0, dy: 0, buttons: 0 }; CAP],
            head: 0, tail: 0,
        }
    }

    fn byte(&mut self, byte: u8) {
        if self.index == 0 && byte & 8 == 0 { return; }
        self.packet[self.index] = byte;
        self.index += 1;
        if self.index != 3 { return; }
        self.index = 0;
        let flags = self.packet[0];
        let delta = |value: u8, sign: u8| value as i32 - if flags & sign != 0 { 256 } else { 0 };
        let event = MouseEvent {
            dx: if flags & 0x40 == 0 { delta(self.packet[1], 0x10) } else { 0 },
            dy: if flags & 0x80 == 0 { -delta(self.packet[2], 0x20) } else { 0 },
            buttons: (flags & 7) as u32,
        };
        // Keep the newest state on overload, including the final button release.
        let next = (self.head + 1) % CAP;
        if next == self.tail { self.tail = (self.tail + 1) % CAP; }
        self.events[self.head] = event;
        self.head = next;
    }

    fn pop(&mut self) -> Option<MouseEvent> {
        if self.head == self.tail { return None; }
        let event = self.events[self.tail];
        self.tail = (self.tail + 1) % CAP;
        Some(event)
    }
}

static MOUSE: IrqSpinLock<Mouse> = IrqSpinLock::new(Mouse::new());

fn writable() -> bool {
    for _ in 0..100_000 {
        if unsafe { inb(0x64) } & 2 == 0 { return true; }
        core::hint::spin_loop();
    }
    false
}

fn command(value: u8) -> bool {
    if !writable() { return false; }
    unsafe { outb(0x64, value); }
    true
}

fn data(value: u8) -> bool {
    if !writable() { return false; }
    unsafe { outb(0x60, value); }
    true
}

fn response(aux: bool) -> Option<u8> {
    for _ in 0..100_000 {
        let status = unsafe { inb(0x64) };
        if status & 1 != 0 && (status & 0x20 != 0) == aux {
            return Some(unsafe { inb(0x60) });
        }
        core::hint::spin_loop();
    }
    None
}

/// Called before STI; every controller wait is bounded on machines without PS/2.
pub fn init() -> bool {
    if !command(0xAD) { return false; }
    // Remove stale keyboard bytes before requesting the controller configuration.
    for _ in 0..256 {
        if unsafe { inb(0x64) } & 1 == 0 { break; }
        unsafe { inb(0x60); }
    }
    let ready = (|| {
        if !command(0xA8) || !command(0x20) { return false; }
        let Some(config) = response(false) else { return false; };
        if !command(0x60) || !data((config | 2) & !0x20) { return false; }
        for value in [0xF6, 0xF4] {
            if !command(0xD4) || !data(value) || response(true) != Some(0xFA) {
                return false;
            }
        }
        true
    })();
    let keyboard_restored = command(0xAE);
    if ready && keyboard_restored {
        crate::arch::x86_64::pic::enable_mouse();
        true
    } else { false }
}

pub fn handle_irq() {
    // Keyboard and mouse share 0x60; drain all pending aux bytes without touching keyboard bytes.
    for _ in 0..16 {
        let status = unsafe { inb(0x64) };
        if status & 0x21 != 0x21 {
            break;
        }
        let byte = unsafe { inb(0x60) };
        let mut mouse = MOUSE.lock();
        if status & 0xC0 != 0 { mouse.index = 0; } else { mouse.byte(byte); }
    }
}

pub fn has_pending() -> bool {
    let mouse = MOUSE.lock();
    mouse.head != mouse.tail
}

pub fn try_pop() -> Option<MouseEvent> { MOUSE.lock().pop() }

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(mouse: &mut Mouse, bytes: [u8; 3]) -> MouseEvent {
        for byte in bytes { mouse.byte(byte); }
        mouse.pop().unwrap()
    }

    #[test]
    fn ignores_unsynchronized_bytes_and_decodes_signed_nine_bit_deltas() {
        let mut mouse = Mouse::new();
        mouse.byte(0); mouse.byte(7);
        assert!(mouse.pop().is_none());
        let event = packet(&mut mouse, [0x29, 200, 255]);
        assert_eq!((event.dx, event.dy, event.buttons), (200, 1, 1));
        let event = packet(&mut mouse, [0x1A, 0, 200]);
        assert_eq!((event.dx, event.dy, event.buttons), (-256, -200, 2));
    }

    #[test]
    fn overflow_keeps_buttons_and_queue_retains_latest_release() {
        let mut mouse = Mouse::new();
        let event = packet(&mut mouse, [0xCB, 250, 250]);
        assert_eq!((event.dx, event.dy, event.buttons), (0, 0, 3));
        for _ in 0..CAP + 20 { for byte in [9, 1, 0] { mouse.byte(byte); } }
        for byte in [8, 0, 0] { mouse.byte(byte); }
        let mut last = None;
        while let Some(event) = mouse.pop() { last = Some(event); }
        assert_eq!(last.unwrap().buttons, 0);
    }
}
