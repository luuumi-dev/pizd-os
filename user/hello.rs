//! hello — минимальная программа Ring 3. Проверяет загрузку ELF и базовые вызовы.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    print("[user/elf64] hello from Rust Ring 3! pid=");
    print_i64(getpid() as i64);
    print("\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
