#![no_std]
#![no_main]

use core::arch::asm;
use core::panic::PanicInfo;

fn sys_write(s: &str) {
    unsafe {
        asm!(
            "int 0x80",
            in("rax") 1u64,
            in("rdi") 1u64,
            in("rsi") s.as_ptr() as u64,
            in("rdx") s.len() as u64,
            lateout("rax") _,
        );
    }
}

fn sys_getpid() -> u64 {
    let pid: u64;
    unsafe {
        asm!("int 0x80", in("rax") 39u64, lateout("rax") pid);
    }
    pid
}

fn sys_exit(code: i64) -> ! {
    unsafe {
        asm!("int 0x80", in("rax") 60u64, in("rdi") code as u64, options(noreturn));
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let pid = sys_getpid();
    sys_write("[user/elf64] hello from Rust Ring 3! pid=");
    let mut buf = [0u8; 20];
    let mut n = pid;
    let mut i = 0;
    if n == 0 {
        buf[0] = b'0';
        i = 1;
    } else {
        while n > 0 {
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
            i += 1;
        }
        buf[..i].reverse();
    }
    if let Ok(s) = core::str::from_utf8(&buf[..i]) {
        sys_write(s);
    }
    sys_write("\n");
    sys_exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    sys_exit(-1);
}
