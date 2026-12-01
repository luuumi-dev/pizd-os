//! ucrash — намеренно обращается к ядерному адресу из Ring 3.
//! Нужен, чтобы проверить: падение программы не разрушает рабочий стол.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    print("ucrash: about to fault\n");
    let p = 0x100000 as *const u64;
    let value = unsafe { core::ptr::read_volatile(p) };
    print("ucrash: unexpectedly survived\n");
    exit(value as i32 as i64);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
