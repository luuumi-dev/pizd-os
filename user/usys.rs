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
#[no_mangle]
pub unsafe extern "C" fn memset(dst: *mut u8, c: i32, n: usize) -> *mut u8 {
    let mut i = 0;
    while i < n {
        *dst.add(i) = c as u8;
        i += 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let mut i = 0;
    while i < n {
        *dst.add(i) = *src.add(i);
        i += 1;
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if (dst as usize) < (src as usize) {
        return memcpy(dst, src, n);
    }
    let mut i = n;
    while i > 0 {
        i -= 1;
        *dst.add(i) = *src.add(i);
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let x = *a.add(i);
        let y = *b.add(i);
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
