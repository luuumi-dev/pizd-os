//! uexec — проверяет execve: печатает строку и заменяет свой образ другой
//! программой. Если замена удалась, строка печатается ровно один раз.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    print("uexec: before exec\n");
    let r = execve("/bin/hello.elf", "");
    // Сюда попадаем только если замена образа не удалась.
    print_errno("execve", r);
    exit(1);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
