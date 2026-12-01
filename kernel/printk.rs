use core::fmt;
use crate::drivers::{serial, vga};
use crate::kernel::sync::IrqSpinLock;

const DMESG_CAP: usize = 8192;

struct DmesgState {
    buf: [u8; DMESG_CAP],
    len: usize,
}

impl DmesgState {
    const fn new() -> Self {
        Self {
            buf: [0; DMESG_CAP],
            len: 0,
        }
    }
}

static DMESG: IrqSpinLock<DmesgState> = IrqSpinLock::new(DmesgState::new());

pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut d = DMESG.lock();
        for &b in s.as_bytes() {
            if b == b'\n' {
                serial::write_byte(b'\r');
            }
            serial::write_byte(b);
            vga::write_byte(b);
            if d.len < DMESG_CAP {
                let idx = d.len;
                d.buf[idx] = b;
                d.len += 1;
            }
        }
        Ok(())
    }
}

struct EmergencyConsole;

impl fmt::Write for EmergencyConsole {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if b == b'\n' {
                serial::write_byte(b'\r');
            }
            serial::write_byte(b);
            unsafe { vga::emergency_write_byte(b); }
        }
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments) {
    use fmt::Write;
    let _ = Console.write_fmt(args);
}

pub fn _emergency_print(args: fmt::Arguments) {
    use fmt::Write;
    let _ = EmergencyConsole.write_fmt(args);
}

pub fn dmesg_dump() {
    let d = DMESG.lock();
    if let Ok(s) = core::str::from_utf8(&d.buf[..d.len]) {
        for &b in s.as_bytes() {
            if b == b'\n' {
                serial::write_byte(b'\r');
            }
            serial::write_byte(b);
            vga::write_byte(b);
        }
    }
}

#[macro_export]
macro_rules! printk {
    ($($arg:tt)*) => ($crate::kernel::printk::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! eprintk {
    ($($arg:tt)*) => ($crate::kernel::printk::_emergency_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! pr_info {
    ($($arg:tt)*) => ({
        if $crate::sysconf::LOG_TIMESTAMPS {
            let j = $crate::arch::x86_64::pit::jiffies();
            let hz = $crate::arch::x86_64::pit::HZ;
            $crate::printk!("[{:4}.{:02}0000] ", j / hz, (j % hz) * 100 / hz);
        }
        $crate::printk!($($arg)*);
        $crate::printk!("\n");
    });
}
