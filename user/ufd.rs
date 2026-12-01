//! ufd — проверяет, что режим открытого дескриптора соблюдается:
//! O_RDONLY не даёт писать, O_WRONLY не даёт читать.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let path = "/mnt/big.txt";

    let fd = open(path, O_RDONLY);
    if fd < 0 {
        print_errno("open O_RDONLY", fd);
        exit(1);
    }
    let w = write(fd as u64, b"x");
    print("write on O_RDONLY -> ");
    print_i64(w);
    print("\n");
    close(fd as u64);

    let fd = open(path, O_WRONLY);
    if fd < 0 {
        print_errno("open O_WRONLY", fd);
        exit(1);
    }
    let mut buf = [0u8; 4];
    let r = read(fd as u64, &mut buf);
    print("read on O_WRONLY -> ");
    print_i64(r);
    print("\n");
    close(fd as u64);

    let ok = w == -9 && r == -9;
    exit(if ok { 0 } else { 2 });
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
