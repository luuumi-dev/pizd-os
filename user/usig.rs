//! usig — игнорирует SIGINT и висит. Проверяет, что Ctrl+C не убивает такую
//! программу, а второй Ctrl+C (SIGKILL) — убивает.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    signal(SIGINT as u64, SIG_IGN);
    print("usig: ignoring SIGINT, pid=");
    print_i64(getpid() as i64);
    print("\n");
    let mut n: u64 = 0;
    loop {
        n = n.wrapping_add(1);
        if n == u64::MAX {
            n = 0;
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
