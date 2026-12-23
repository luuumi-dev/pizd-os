//! usectest — опасные вызовы из чужого процесса должны отклоняться.
//!
//! Запускается из терминала рабочего стола (владелец дисплея — рабочий стол).
//! Печатает одну строку, чтобы она целиком попадала в снимок состояния.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

fn kv(label: &str, v: i64) {
    print(label);
    print_i64(v);
    print(" ");
}

fn argument_validation() -> ! {
    // A missing executable keeps execve in this image even on a broken kernel.
    let missing = "/bin/args-missing.elf";
    let invalid_utf8 = [0xffu8];
    for (number, label) in [(SYS_SPAWN, "spawn"), (SYS_EXECVE, "exec")] {
        print(label);
        kv("ptr=", syscall4(number, missing.as_ptr() as u64, missing.len() as u64, 0, 1));
        print(label);
        kv("utf8=", syscall4(number, missing.as_ptr() as u64, missing.len() as u64,
                            invalid_utf8.as_ptr() as u64, 1));
        print(label);
        kv("empty=", syscall4(number, missing.as_ptr() as u64, missing.len() as u64, 0, 0));
    }
    let hello = "/bin/hello.elf";
    let pid = syscall4(SYS_SPAWN, hello.as_ptr() as u64, hello.len() as u64, 0, 0);
    kv("spawn_empty_status=", if pid >= 0 { waitpid(pid as u64) } else { pid });
    print("\n");
    exit(0);
}

#[no_mangle]
pub extern "C" fn _start(argc: u64, argv: *const *const u8) -> ! {
    let mut mode = [0u8; 8];
    if unsafe { arg(argc, argv, 1, &mut mode) } == Some(4) && &mode[..4] == b"args" {
        argument_validation();
    }
    print("sec ");

    // count = 2^63: раньше count*2 переполнялся и ядро читало произвольную
    // физическую память как массив ячеек VGA.
    let r1 = syscall4(SYS_SCREEN, SCREEN_BLIT, 0, 0x100000, 1u64 << 63);
    kv("screen=", r1);

    // LFB можно отображать только по FB_VA и только владельцу дисплея.
    let r2 = syscall3(SYS_FB, FB_MAP, 0x5000_0000, 0);
    kv("fbmap=", r2);

    // Чужой процесс не должен уметь вернуть текстовый режим.
    let r3 = syscall3(SYS_FB, FB_RESTORE, 0, 0);
    kv("fbrestore=", r3);

    // kill(pid, 0) — проверка существования, а не SIGTERM.
    let r4 = syscall3(SYS_KILL, 1, 0, 0);
    kv("kill0=", r4);
    // Убить init из чужого процесса нельзя.
    let r4b = kill(1, SIGTERM as u64);
    kv("killinit=", r4b);

    // Короткий буфер в sysinfo/fb_info должен отвергаться, а не переполняться.
    let mut tmp = [0u8; 64];
    let r5 = syscall3(SYS_SYSINFO, tmp.as_mut_ptr() as u64, 8, 0);
    kv("sysinfo_len=", r5);
    let r6 = syscall3(SYS_FB, FB_INFO, tmp.as_mut_ptr() as u64, 8);
    kv("fb_info_len=", r6);

    // Ждать init нельзя: иначе wait_for выбрал бы его целью Ctrl+C.
    kv("wait1=", waitpid(1));

    // Статический ресурс нельзя перезаписать через open+write.
    let fd = open("/bin/mono13.fnt", O_WRONLY);
    if fd >= 0 {
        let r = write(fd as u64, b"x");
        kv("static=", r);
        close(fd as u64);
    } else {
        kv("static_open=", fd);
    }

    // dup2(fd, fd) не должен убивать дескриптор.
    let fd2 = open("/bin/readme.txt", O_RDONLY);
    if fd2 >= 0 {
        let d = dup2(fd2 as u64, fd2 as u64);
        let mut b = [0u8; 8];
        let n = read(fd2 as u64, &mut b);
        kv("dup2=", d);
        kv("read=", n);
        close(fd2 as u64);
    } else {
        kv("readme_open=", fd2);
    }

    // Pointer input belongs to the desktop, including event readiness.
    let mut mouse = MouseEvent::default();
    kv("mouse=", mouse_read(&mut mouse));
    kv("mousepoll=", poll(&[(POLL_MOUSE, 0)], 0) as i64);

    print("\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
