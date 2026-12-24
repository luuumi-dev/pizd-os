//! Пользовательская библиотека системных вызовов (общая для всех программ Ring 3).
//!
//! ABI: `int 0x80`, номер в RAX, аргументы в RDI/RSI/RDX/R10.
//! Все функции возвращают i64: неотрицательное значение или -errno.

#![allow(dead_code)]

use core::arch::asm;

include!("../abi.rs");

pub fn syscall4(num: u64, a: u64, b: u64, c: u64, d: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "int 0x80",
            in("rax") num,
            in("rdi") a,
            in("rsi") b,
            in("rdx") c,
            in("r10") d,
            lateout("rax") ret,
        );
    }
    ret
}

pub fn syscall3(num: u64, a: u64, b: u64, c: u64) -> i64 {
    syscall4(num, a, b, c, 0)
}

pub fn write(fd: u64, bytes: &[u8]) -> i64 {
    syscall3(SYS_WRITE, fd, bytes.as_ptr() as u64, bytes.len() as u64)
}

pub fn print(s: &str) -> i64 {
    write(1, s.as_bytes())
}

/// Читает строку с консоли (fd 0) без завершающего перевода строки.
pub fn read_line(buf: &mut [u8]) -> i64 {
    syscall3(SYS_READ, 0, buf.as_mut_ptr() as u64, buf.len() as u64)
}

/// Читает строку с fd 0 до '\n' (без него). В отличие от `read_line`, не
/// считает частичное чтение из канала концом строки.
/// Запуск с заданными stdin/stdout без fork: дескрипторы копируются ядром.
pub fn spawn_stdio(path: &str, in_fd: u32, out_fd: u32) -> i64 {
    syscall4(
        SYS_SPAWN_STDIO,
        path.as_ptr() as u64,
        path.len() as u64,
        in_fd as u64,
        out_fd as u64,
    )
}

pub fn readline(buf: &mut [u8]) -> i64 {
    syscall3(SYS_READLINE, 0, buf.as_mut_ptr() as u64, buf.len() as u64)
}

pub fn fread(path: &str, buf: &mut [u8]) -> i64 {
    syscall4(
        SYS_FREAD,
        path.as_ptr() as u64,
        path.len() as u64,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
    )
}

pub fn fwrite(path: &str, data: &[u8]) -> i64 {
    syscall4(
        SYS_FWRITE,
        path.as_ptr() as u64,
        path.len() as u64,
        data.as_ptr() as u64,
        data.len() as u64,
    )
}

/// Копирует i-й аргумент командной строки в `out`. Возвращает длину без NUL.
/// `None` означает, что аргумент не передан или не помещается в буфер.
pub unsafe fn arg(argc: u64, argv: *const *const u8, i: u64, out: &mut [u8]) -> Option<usize> {
    if i >= argc || argv.is_null() {
        return None;
    }
    let ptr = *argv.add(i as usize);
    if ptr.is_null() {
        return None;
    }
    let bytes = core::ffi::CStr::from_ptr(ptr as *const core::ffi::c_char).to_bytes();
    if bytes.len() >= out.len() {
        return None;
    }
    out[..bytes.len()].copy_from_slice(bytes);
    Some(bytes.len())
}

pub fn fork() -> i64 {
    syscall3(SYS_FORK, 0, 0, 0)
}

pub fn execve(path: &str, args: &str) -> i64 {
    syscall4(
        SYS_EXECVE,
        path.as_ptr() as u64,
        path.len() as u64,
        args.as_ptr() as u64,
        args.len() as u64,
    )
}

pub fn spawn(path: &str, args: &str) -> i64 {
    syscall4(
        SYS_SPAWN,
        path.as_ptr() as u64,
        path.len() as u64,
        args.as_ptr() as u64,
        args.len() as u64,
    )
}

pub fn waitpid(pid: u64) -> i64 {
    syscall3(SYS_WAITPID, pid, 0, 0)
}

pub fn list(path: &str, buf: &mut [u8]) -> i64 {
    syscall4(
        SYS_LIST,
        path.as_ptr() as u64,
        path.len() as u64,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
    )
}

pub fn ps(buf: &mut [u8]) -> i64 {
    syscall3(SYS_PS, buf.as_mut_ptr() as u64, buf.len() as u64, 0)
}

pub fn kill(pid: u64, sig: u64) -> i64 {
    syscall3(SYS_KILL, pid, sig, 0)
}

pub fn signal(sig: u64, disposition: u64) -> i64 {
    syscall3(SYS_SIGNAL, sig, disposition, 0)
}

pub fn unlink(path: &str) -> i64 {
    syscall3(SYS_UNLINK, path.as_ptr() as u64, path.len() as u64, 0)
}

pub fn mkdir(path: &str) -> i64 {
    syscall3(SYS_MKDIR, path.as_ptr() as u64, path.len() as u64, 0)
}

pub fn open(path: &str, flags: u32) -> i64 {
    syscall3(
        SYS_OPEN,
        path.as_ptr() as u64,
        path.len() as u64,
        flags as u64,
    )
}

pub fn close(fd: u64) -> i64 {
    syscall3(SYS_CLOSE, fd, 0, 0)
}

pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    syscall3(SYS_READ, fd, buf.as_mut_ptr() as u64, buf.len() as u64)
}

pub fn lseek(fd: u64, offset: i64, whence: u64) -> i64 {
    syscall3(SYS_LSEEK, fd, offset as u64, whence)
}

pub fn fstat(fd: u64, buf: &mut [u8]) -> i64 {
    syscall3(SYS_FSTAT, fd, buf.as_mut_ptr() as u64, buf.len() as u64)
}

/// Создаёт канал. Возвращает (fd чтения, fd записи).
pub fn pipe() -> (i64, i64) {
    let mut fds = [0u32; 2];
    let r = syscall3(SYS_PIPE, fds.as_mut_ptr() as u64, 8, 0);
    if r < 0 {
        return (r, r);
    }
    (fds[0] as i64, fds[1] as i64)
}

pub fn dup2(old: u64, new: u64) -> i64 {
    syscall3(SYS_DUP2, old, new, 0)
}

/// Ждёт события. `entries` — пары (kind, id), возвращает маску готовых.
pub fn poll(entries: &[(u32, u32)], timeout_ms: u64) -> u64 {
    syscall3(
        SYS_POLL,
        entries.as_ptr() as u64,
        entries.len() as u64,
        timeout_ms,
    ) as u64
}

pub fn time_ms() -> u64 {
    syscall3(SYS_TIME, 0, 0, 0) as u64
}

pub fn screen_info() -> (usize, usize) {
    let packed = syscall3(SYS_SCREEN, SCREEN_INFO, 0, 0) as u64;
    (((packed >> 16) & 0xFFFF) as usize, (packed & 0xFFFF) as usize)
}

pub fn screen_blit(x: usize, y: usize, w: usize, h: usize, cells: &[u16]) {
    let packed = (x as u64) | ((y as u64) << 8) | ((w as u64) << 16) | ((h as u64) << 24);
    let _ = syscall4(
        SYS_SCREEN,
        SCREEN_BLIT,
        packed,
        cells.as_ptr() as u64,
        cells.len() as u64,
    );
}

pub fn screen_quiet(on: bool) {
    let _ = syscall3(SYS_SCREEN, SCREEN_QUIET, on as u64, 0);
}

pub fn screen_dump(buf: &mut [u8]) -> i64 {
    syscall3(SYS_SCREEN, SCREEN_DUMP, buf.as_mut_ptr() as u64, buf.len() as u64)
}

/// Параметры framebuffer: (width, height, pitch, bpp) или None.
pub fn fb_info() -> Option<(u32, u32, u32, u32)> {
    let mut fields = [0u32; 4];
    // Длина буфера передаётся в rdx: ядро проверяет её до записи.
    let r = syscall3(SYS_FB, FB_INFO, fields.as_mut_ptr() as u64, 16);
    if r < 0 {
        return None;
    }
    Some((fields[0], fields[1], fields[2], fields[3]))
}

/// Переключает экран в линейный режим width×height (32 бита).
pub fn fb_init(width: u32, height: u32) -> bool {
    syscall3(SYS_FB, FB_INIT, width as u64, height as u64) == 0
}

/// Отображает framebuffer по адресу `FB_VA`. Возвращает указатель или None.
pub fn fb_map() -> Option<*mut u32> {
    let r = syscall3(SYS_FB, FB_MAP, FB_VA, 0);
    if r < 0 {
        return None;
    }
    Some(FB_VA as *mut u32)
}

pub fn fb_restore() {
    let _ = syscall3(SYS_FB, FB_RESTORE, 0, 0);
}

/// Реальные счётчики ядра: [uptime_ms, mem_total_kb, mem_free_kb, heap_used,
/// heap_free, procs, idle_ticks, total_ticks].
pub fn sysinfo() -> [u64; SI_WORDS] {
    let mut words = [0u64; SI_WORDS];
    let _ = syscall3(SYS_SYSINFO, words.as_mut_ptr() as u64, (SI_WORDS * 8) as u64, 0);
    words
}

pub fn readkey() -> u8 {
    syscall3(SYS_READKEY, 0, 0, 0) as u8
}

pub fn socket_tcp() -> i64 {
    syscall3(SYS_SOCKET, AF_INET, SOCK_STREAM, 0)
}

pub fn connect(fd: u64, ip: [u8; 4], port: u16) -> i64 {
    let be = ((ip[0] as u64) << 24)
        | ((ip[1] as u64) << 16)
        | ((ip[2] as u64) << 8)
        | ip[3] as u64;
    syscall3(SYS_CONNECT, fd, be, port as u64)
}

pub fn send(fd: u64, data: &[u8]) -> i64 {
    syscall3(SYS_SEND, fd, data.as_ptr() as u64, data.len() as u64)
}

pub fn recv(fd: u64, buf: &mut [u8]) -> i64 {
    syscall3(SYS_RECV, fd, buf.as_mut_ptr() as u64, buf.len() as u64)
}

pub fn resolve(name: &str, out: &mut [u8; 4]) -> i64 {
    syscall4(
        SYS_RESOLVE,
        name.as_ptr() as u64,
        name.len() as u64,
        out.as_mut_ptr() as u64,
        4,
    )
}

pub fn getuid() -> u64 {
    syscall3(SYS_GETUID, 0, 0, 0) as u64
}

pub fn getgid() -> u64 {
    syscall3(SYS_GETGID, 0, 0, 0) as u64
}

pub fn setuid(uid: u64) -> i64 {
    syscall3(SYS_SETUID, uid, 0, 0)
}

pub fn chmod(path: &str, mode: u32) -> i64 {
    syscall3(SYS_CHMOD, path.as_ptr() as u64, path.len() as u64, mode as u64)
}

pub fn getpid() -> u64 {
    syscall3(SYS_GETPID, 0, 0, 0) as u64
}

pub fn exit(code: i64) -> ! {
    unsafe {
        asm!("int 0x80", in("rax") SYS_EXIT, in("rdi") code as u64, options(noreturn));
    }
}

pub fn print_i64(mut v: i64) {
    let mut buf = [0u8; 21];
    let mut i = 0;
    let negative = v < 0;
    if negative {
        print("-");
        v = -v;
    }
    if v == 0 {
        buf[0] = b'0';
        i = 1;
    } else {
        while v > 0 {
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
        }
        buf[..i].reverse();
    }
    write(1, &buf[..i]);
}

/// Печатает понятное сообщение об ошибке по отрицательному коду.
pub fn print_errno(context: &str, code: i64) {
    print(context);
    print(": ");
    match -code {
        1 => {
            print("operation not permitted");
        }
        2 => {
            print("not found");
        }
        9 => {
            print("bad file descriptor");
        }
        13 => {
            print("permission denied");
        }
        14 => {
            print("bad address");
        }
        22 => {
            print("invalid argument");
        }
        28 => {
            print("no space left on device");
        }
        34 => {
            print("result too large");
        }
        38 => {
            print("function not implemented");
        }
        _ => {
            print("error ");
            print_i64(-code);
        }
    }
    print("\n");
}

// Программы линкуются без libc, поэтому нужные компилятору символы определяем сами.
// Крупные копии идут 8-байтовыми словами: построчный байтовый цикл на кадр
// рабочего стола стоил миллионы итераций.
#[no_mangle]
pub unsafe extern "C" fn memset(dst: *mut u8, c: i32, n: usize) -> *mut u8 {
    let b = c as u8;
    let word = (b as u64) * 0x0101_0101_0101_0101u64;
    let mut p = dst;
    let mut left = n;
    while left > 0 && (p as usize) & 7 != 0 {
        p.write_volatile(b);
        p = p.add(1);
        left -= 1;
    }
    while left >= 8 {
        (p as *mut u64).write_volatile(word);
        p = p.add(8);
        left -= 8;
    }
    while left > 0 {
        p.write_volatile(b);
        p = p.add(1);
        left -= 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let mut d = dst;
    let mut s = src;
    let mut left = n;
    if ((d as usize) ^ (s as usize)) & 7 == 0 {
        while left > 0 && (d as usize) & 7 != 0 {
            d.write_volatile(s.read_volatile());
            d = d.add(1);
            s = s.add(1);
            left -= 1;
        }
        while left >= 8 {
            (d as *mut u64).write_volatile((s as *const u64).read_volatile());
            d = d.add(8);
            s = s.add(8);
            left -= 8;
        }
    }
    while left > 0 {
        d.write_volatile(s.read_volatile());
        d = d.add(1);
        s = s.add(1);
        left -= 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if (dst as usize) <= (src as usize) {
        return memcpy(dst, src, n);
    }
    let mut d = dst.add(n);
    let mut s = src.add(n);
    let mut left = n;
    while left > 0 && (d as usize) & 7 != 0 {
        d = d.sub(1);
        s = s.sub(1);
        d.write_volatile(s.read_volatile());
        left -= 1;
    }
    while left >= 8 {
        d = d.sub(8);
        s = s.sub(8);
        (d as *mut u64).write_volatile((s as *const u64).read_volatile());
        left -= 8;
    }
    while left > 0 {
        d = d.sub(1);
        s = s.sub(1);
        d.write_volatile(s.read_volatile());
        left -= 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let x = a.add(i).read_volatile();
        let y = b.add(i).read_volatile();
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    let mut n = 0usize;
    while *s.add(n) != 0 {
        n += 1;
    }
    n
}

// Nonblocking pointer input: 1 event, 0 empty, or negative errno.
pub fn mouse_read(event: &mut MouseEvent) -> i64 {
    syscall3(SYS_MOUSE, event as *mut MouseEvent as u64, core::mem::size_of::<MouseEvent>() as u64, 0)
}
