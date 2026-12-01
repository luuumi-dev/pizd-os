//! ucat — выводит содержимое файла. Путь запрашивается с консоли (argv пока нет).

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let mut path_buf = [0u8; 64];
    print("file: ");
    let n = read_line(&mut path_buf);
    if n < 0 {
        print_errno("read", n);
        exit(1);
    }
    let path = match core::str::from_utf8(&path_buf[..n as usize]) {
        Ok(p) => p.trim(),
        Err(_) => {
            print("ucat: path is not valid UTF-8\n");
            exit(1);
        }
    };
    if path.is_empty() {
        print("ucat: empty path\n");
        exit(1);
    }

    let mut buf = [0u8; 4096];
    let r = fread(path, &mut buf);
    if r < 0 {
        print_errno(path, r);
        exit(1);
    }
    let n = r as usize;
    write(1, &buf[..n]);
    if n == 0 || buf[n - 1] != b'\n' {
        print("\n");
    }
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
