//! upoll — проверяет ожидание событий консоли через SYS_POLL.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    print("upoll: waiting for a key (5 s)\n");
    let entries = [(POLL_CONSOLE, 0u32)];
    let start = time_ms();
    loop {
        let mask = poll(&entries, 500);
        if mask != 0 {
            let key = readkey();
            print("upoll: event mask=");
            print_i64(mask as i64);
            print(" key=");
            print_i64(key as i64);
            print("\n");
            exit(0);
        }
        if time_ms().saturating_sub(start) > 5000 {
            print("upoll: timeout, no events\n");
            exit(1);
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
