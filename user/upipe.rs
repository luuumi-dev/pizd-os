//! upipe — проверяет каналы: ребёнок пишет в stdout, перенаправленный в канал,
//! родитель читает оттуда до конца потока.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let (read_fd, write_fd) = pipe();
    if read_fd < 0 || write_fd < 0 {
        print_errno("pipe", read_fd);
        exit(1);
    }

    let pid = fork();
    if pid == 0 {
        // Ребёнок: stdout уходит в канал.
        close(read_fd as u64);
        if dup2(write_fd as u64, 1) < 0 {
            exit(2);
        }
        close(write_fd as u64);
        print("hello through the pipe\n");
        exit(0);
    }
    if pid < 0 {
        print_errno("fork", pid);
        exit(1);
    }

    // Родитель: закрывает свой конец записи, иначе EOF не наступит.
    close(write_fd as u64);
    let mut buf = [0u8; 128];
    let mut total = 0usize;
    loop {
        let n = read(read_fd as u64, &mut buf);
        if n < 0 {
            print_errno("read", n);
            break;
        }
        if n == 0 {
            break;
        }
        write(1, &buf[..n as usize]);
        total += n as usize;
    }
    close(read_fd as u64);
    let _ = waitpid(pid as u64);
    print("upipe: received ");
    print_i64(total as i64);
    print(" bytes\n");
    exit(if total == 23 { 0 } else { 3 });
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
