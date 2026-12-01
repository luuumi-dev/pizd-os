use core::sync::atomic::{AtomicU64, Ordering};
use crate::arch::x86_64::io::outb;

pub const HZ: u64 = crate::sysconf::TICK_HZ as u64;
static JIFFIES: AtomicU64 = AtomicU64::new(0);

pub fn init() {
    let divisor: u32 = 1_193_182 / (HZ as u32);
    unsafe {
        outb(0x43, 0x36); // Channel 0, lobyte/hibyte, rate generator
        outb(0x40, (divisor & 0xFF) as u8);
        outb(0x40, ((divisor >> 8) & 0xFF) as u8);
    }
}

pub fn tick() -> u64 {
    JIFFIES.fetch_add(1, Ordering::Relaxed) + 1
}

pub fn jiffies() -> u64 {
    JIFFIES.load(Ordering::Relaxed)
}
