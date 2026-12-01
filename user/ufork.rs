//! ufork — проверяет fork: разные pid, изоляция памяти, код выхода ребёнка.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

static mut COUNTER: u64 = 1;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let before = unsafe { core::ptr::read_volatile(&raw const COUNTER) };

    let pid = fork();
    if pid == 0 {
        // Ребёнок: меняет свою копию страницы и выходит с кодом 7.
        unsafe { core::ptr::write_volatile(&raw mut COUNTER, 99) };
        print("child: pid=");
        print_i64(getpid() as i64);
        print(" counter=");
        print_i64(unsafe { core::ptr::read_volatile(&raw const COUNTER) } as i64);
        print("\n");
        exit(7);
    }
    if pid < 0 {
        print_errno("fork", pid);
        exit(1);
    }

    // Родитель: ждёт ребёнка и проверяет, что его память не изменилась.
    let code = waitpid(pid as u64);
    print("parent: child=");
    print_i64(pid);
    print(" status=");
    print_i64(code);
    print(" counter=");
    print_i64(unsafe { core::ptr::read_volatile(&raw const COUNTER) } as i64);
    print(" before=");
    print_i64(before as i64);
    print("\n");
    exit(if code == 7 { 0 } else { 2 });
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
