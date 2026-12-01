//! spin — вечный цикл без системных вызовов. Нужен, чтобы проверить, что
//! вытеснение по таймеру работает, а Ctrl+C действительно прерывает программу.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    print("spin: busy loop, Ctrl+C to stop\n");
    let mut n: u64 = 0;
    loop {
        n = n.wrapping_add(1);
        if n == u64::MAX {
            print(".");
            n = 0;
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
