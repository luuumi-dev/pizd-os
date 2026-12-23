#![allow(dead_code)]
use std::collections::VecDeque;
use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};

static UART: Mutex<VecDeque<u8>> = Mutex::new(VecDeque::new());
static INTERRUPTS: AtomicUsize = AtomicUsize::new(0);

mod sysconf { pub const SERIAL_BAUD: u32 = 115200; }
mod arch {
    pub mod x86_64 {
        pub mod io {
            pub unsafe fn inb(port: u16) -> u8 {
                let mut uart = crate::UART.lock().unwrap();
                match port {
                    0x3fd => 0x20 | u8::from(!uart.is_empty()),
                    0x3f8 => uart.pop_front().unwrap(),
                    _ => panic!("unexpected UART port"),
                }
            }
            pub unsafe fn outb(_: u16, _: u8) {}
        }
    }
}
mod kernel {
    pub mod sync {
        pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
        impl<T> IrqSpinLock<T> {
            pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
            pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
        }
    }
    pub mod sched {
        pub fn request_console_interrupt() {
            crate::INTERRUPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}
#[path = "../drivers/serial.rs"] mod serial;

#[test]
fn control_c_is_notified_once_whether_consumer_or_timer_reads_uart_first() {
    UART.lock().unwrap().extend([b'a', 3]);
    assert_eq!(serial::try_read_byte(), Some(b'a'));
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 0);
    assert_eq!(serial::try_read_byte(), Some(3));
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 1);

    UART.lock().unwrap().push_back(3);
    let byte = serial::read_raw().unwrap();
    serial::push_pending(byte);
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 2);
    assert_eq!(serial::try_read_byte(), Some(3));
    assert_eq!(serial::try_read_byte(), None);
    assert_eq!(INTERRUPTS.load(Ordering::SeqCst), 2);
}
