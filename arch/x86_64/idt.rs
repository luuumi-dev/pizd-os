use crate::arch::x86_64::{io::read_cr2, pic, pit};
use crate::drivers::keyboard;
use crate::abi;
use crate::kernel::sched;

#[repr(C, packed)]
#[derive(Copy, Clone)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl IdtEntry {
    const fn empty() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            zero: 0,
        }
    }

    fn set(&mut self, handler: u64, type_attr: u8) {
        self.set_with_ist(handler, type_attr, 0);
    }

    fn set_with_ist(&mut self, handler: u64, type_attr: u8, ist: u8) {
        self.offset_low = (handler & 0xFFFF) as u16;
        self.selector = 0x08; // 64-bit kernel CS
        self.ist = ist & 0x7;
        self.type_attr = type_attr;
        self.offset_mid = ((handler >> 16) & 0xFFFF) as u16;
        self.offset_high = ((handler >> 32) & 0xFFFF_FFFF) as u32;
        self.zero = 0;
    }
}

#[repr(C, packed)]
struct IdtPtr {
    limit: u16,
    base: u64,
}

#[repr(C)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub err_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

static mut IDT: [IdtEntry; 256] = [IdtEntry::empty(); 256];

extern "C" {
    fn load_idt_asm(ptr: *const IdtPtr);
    fn isr0(); fn isr1(); fn isr2(); fn isr3(); fn isr4(); fn isr5(); fn isr6(); fn isr7();
    fn isr8(); fn isr9(); fn isr10(); fn isr11(); fn isr12(); fn isr13(); fn isr14(); fn isr15();
    fn isr16(); fn isr17(); fn isr18(); fn isr19(); fn isr20(); fn isr21();
    fn isr32(); fn isr33(); fn isr44(); fn isr128();
}

pub fn init() {
    unsafe {
        let stubs: [unsafe extern "C" fn(); 22] = [
            isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7,
            isr8, isr9, isr10, isr11, isr12, isr13, isr14, isr15,
            isr16, isr17, isr18, isr19, isr20, isr21,
        ];
        for (i, &f) in stubs.iter().enumerate() {
            // Double fault получает отдельный стек IST1: обычный может быть испорчен.
            let ist = if i == 8 { 1 } else { 0 };
            IDT[i].set_with_ist(f as *const () as u64, 0x8E, ist);
        }
        IDT[32].set(isr32 as *const () as u64, 0x8E);
        IDT[33].set(isr33 as *const () as u64, 0x8E);
        IDT[44].set(isr44 as *const () as u64, 0x8E);
        IDT[128].set(isr128 as *const () as u64, 0xEE); // DPL=3 for int 0x80

        let ptr = IdtPtr {
            limit: (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16,
            base: (&raw const IDT) as u64,
        };
        load_idt_asm(&ptr);
    }
}

#[inline]
fn fs_errno(e: &'static str) -> u64 {
    let code: i64 = match e {
        "not found" => 2,                    // ENOENT
        "buffer too small for file" => 34,   // ERANGE
        "file too large for RUSTFS (max 64 KiB)" => 28, // ENOSPC
        "RUSTFS: not enough free space" => 28,
        "not mounted" => 5,                  // EIO
        "is a directory" => 21,              // EISDIR
        "not a directory" => 20,             // ENOTDIR
        "bad file descriptor" => 9,          // EBADF
        "too many open files" => 24,         // EMFILE
        "interrupted" => 4,                  // EINTR
        "path too long" => 36,               // ENAMETOOLONG
        "invalid argument" => 22,            // EINVAL
        "no such device" => 6,               // ENXIO
        "device does not support buffered reads" => 19, // ENODEV
        "already exists" => 17,              // EEXIST
        "permission denied" => 13,           // EACCES
        "read-only filesystem" => 30,        // EROFS
        "read-only file" => 30,              // EROFS
        "file too large for ramfs" => 27,    // EFBIG
        "end of file" => 61,                 // ENODATA
        "fb must be mapped at FB_VA" => 22,  // EINVAL
        _ => 5,
    };
    (-code) as u64
}

/// Строка из пользовательского пространства. Возвращаемый lifetime — внутренняя
/// условность ядра: ссылка действительна только на время системного вызова.
fn user_path(ptr: u64, len: u64) -> Option<&'static str> {
    let len = len as usize;
    if len == 0 || len > 64 {
        return None;
    }
    let cr3 = unsafe { crate::arch::x86_64::io::read_cr3() };
    if !crate::mm::vmm::is_user_range_mapped(cr3, ptr, len, false) {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
    if core::str::from_utf8(bytes).is_err() {
        return None;
    }
    // Копия в буфер задачи: дальнейший user_buf не будет алиасить этот &str.
    crate::kernel::sched::store_path(bytes)
}

fn user_buf(ptr: u64, len: u64, need_write: bool) -> Option<&'static mut [u8]> {
    let len = len as usize;
    if len == 0 {
        return Some(&mut []);
    }
    let cr3 = unsafe { crate::arch::x86_64::io::read_cr3() };
    if !crate::mm::vmm::is_user_range_mapped(cr3, ptr, len, need_write) {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) })
}

fn user_args(ptr: u64, len: u64) -> Result<&'static str, u64> {
    let bytes = user_buf(ptr, len, false).ok_or((-14i64) as u64)?;
    core::str::from_utf8(bytes).map_err(|_| (-22i64) as u64)
}

#[no_mangle]
pub extern "C" fn rust_trap_handler(tf: &mut TrapFrame) {
    match tf.vector {
        32 => {
            pit::tick();
            pic::send_eoi(0);
            sched::on_timer_tick();
        }
        33 => {
            keyboard::handle_irq();
            pic::send_eoi(1);
        }
        44 => {
            crate::drivers::mouse::handle_irq();
            pic::send_eoi(12);
        }
        128 => {
            let from_user = (tf.cs & 3) == 3;
            match tf.rax {
                abi::SYS_WRITE | abi::SYS_SEND => {
                    // SYS_WRITE(fd, buf, len) через таблицу дескрипторов
                    let fd = tf.rdi as u32;
                    let ptr = tf.rsi;
                    let len = tf.rdx as usize;
                    if len == 0 {
                        tf.rax = 0;
                        return;
                    }
                    if from_user {
                        let cr3 = unsafe { crate::arch::x86_64::io::read_cr3() };
                        if !crate::mm::vmm::is_user_range_mapped(cr3, ptr, len, false) {
                            tf.rax = (-14i64) as u64; // -EFAULT
                            return;
                        }
                    }
                    let data = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::write(slot, fd, data) {
                        Ok(n) => n as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_OPEN => {
                    // SYS_OPEN(path, path_len, flags) -> fd
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::open(slot, path, tf.rdx as u32) {
                        Ok(fd) => fd as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_CLOSE => {
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::close(slot, tf.rdi as u32) {
                        Ok(()) => 0,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_LSEEK => {
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::lseek(
                        slot,
                        tf.rdi as u32,
                        tf.rsi as i64,
                        tf.rdx,
                    ) {
                        Ok(offset) => offset,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_FSTAT => {
                    // SYS_FSTAT(fd, buf, len) -> 24 байта: kind, size, offset
                    let fd = tf.rdi as u32;
                    let ptr = tf.rsi;
                    let len = tf.rdx as usize;
                    if from_user {
                        let cr3 = unsafe { crate::arch::x86_64::io::read_cr3() };
                        if !crate::mm::vmm::is_user_range_mapped(cr3, ptr, len, true) {
                            tf.rax = (-14i64) as u64;
                            return;
                        }
                    }
                    let out = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) };
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::fstat(slot, fd, out) {
                        Ok(n) => n as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_GETPID => {
                    tf.rax = sched::current_pid() as u64;
                }
                abi::SYS_FORK => {
                    // SYS_FORK() -> pid ребёнка (0 в ребёнке)
                    let cr3 = unsafe { crate::arch::x86_64::io::read_cr3() } & 0x000F_FFFF_FFFF_F000;
                    if cr3 == crate::mm::vmm::kernel_pml4() {
                        tf.rax = (-11i64) as u64; // -EAGAIN: ядерная задача не форкается
                        return;
                    }
                    let Some(new_cr3) = crate::mm::vmm::clone_user_pml4(cr3) else {
                        tf.rax = (-12i64) as u64; // -ENOMEM
                        return;
                    };
                    let ctx = sched::UserContext {
                        rip: tf.rip,
                        rsp: tf.rsp,
                        rflags: tf.rflags,
                        cs: tf.cs,
                        ss: tf.ss,
                        rdi: tf.rdi,
                        rsi: tf.rsi,
                        rdx: tf.rdx,
                        rcx: tf.rcx,
                        r8: tf.r8,
                        r9: tf.r9,
                        r10: tf.r10,
                        r11: tf.r11,
                        rbp: tf.rbp,
                        rbx: tf.rbx,
                        r12: tf.r12,
                        r13: tf.r13,
                        r14: tf.r14,
                        r15: tf.r15,
                    };
                    // isr_common сохраняет FP-состояние на 512 байт ниже кадра,
                    // выровненного по 16: ребёнок должен получить его копию.
                    let fx_ptr = ((tf as *const TrapFrame as usize) & !0xF).wrapping_sub(512);
                    let fx_state = unsafe { &*(fx_ptr as *const [u8; 512]) };
                    match sched::fork_from(ctx, new_cr3, fx_state) {
                        Some((pid, slot)) => {
                            crate::kernel::vfs::fork_task(sched::current_slot(), slot);
                            tf.rax = pid as u64;
                        }
                        None => {
                            crate::mm::vmm::destroy_user_pml4(new_cr3);
                            tf.rax = (-12i64) as u64;
                        }
                    }
                }
                abi::SYS_EXECVE => {
                    // SYS_EXECVE(path, path_len, args, args_len) — заменяет образ
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let args = match user_args(tf.rdx, tf.r10) {
                        Ok(args) => args,
                        Err(errno) => {
                            tf.rax = errno;
                            return;
                        }
                    };
                    let mut argv: [&str; crate::kernel::exec::MAX_ARGV] =
                        [""; crate::kernel::exec::MAX_ARGV];
                    let argc = crate::kernel::exec::build_argv(path, args, &mut argv);

                    match crate::kernel::exec::load_program(&argv[..argc]) {
                        Ok(img) => {
                            let old_cr3 = unsafe { crate::arch::x86_64::io::read_cr3() }
                                & 0x000F_FFFF_FFFF_F000;
                            unsafe { crate::arch::x86_64::io::write_cr3(img.pml4_phys); }
                            crate::mm::vmm::destroy_user_pml4(old_cr3);
                            sched::set_current_cr3(img.pml4_phys);

                            // Возврат в user mode по новой точке входа.
                            tf.rip = img.entry_rip;
                            tf.rsp = img.user_rsp;
                            tf.rflags = 0x202;
                            tf.rdi = img.argc;
                            tf.rsi = img.argv;
                            tf.rax = 0;
                            tf.rbx = 0;
                            tf.rcx = 0;
                            tf.rdx = 0;
                            tf.rbp = 0;
                            tf.r8 = 0;
                            tf.r9 = 0;
                            tf.r10 = 0;
                            tf.r11 = 0;
                            tf.r12 = 0;
                            tf.r13 = 0;
                            tf.r14 = 0;
                            tf.r15 = 0;
                        }
                        Err(e) => tf.rax = fs_errno(e),
                    }
                }
                abi::SYS_SOCKET => {
                    // SYS_SOCKET(domain, type, protocol) -> fd
                    let slot = sched::current_slot();
                    tf.rax = match crate::net::socket::create(tf.rdi, tf.rsi) {
                        Ok(id) => match crate::kernel::vfs::open_socket(slot, id) {
                            Ok(fd) => fd as u64,
                            Err(e) => {
                                crate::net::socket::close(id);
                                fs_errno(e)
                            }
                        },
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_CONNECT => {
                    // SYS_CONNECT(fd, ip_be, port)
                    let slot = sched::current_slot();
                    let Some(id) = crate::kernel::vfs::socket_of(slot, tf.rdi as u32) else {
                        tf.rax = (-9i64) as u64; // -EBADF
                        return;
                    };
                    let be = tf.rsi as u32;
                    let ip = [
                        (be >> 24) as u8,
                        (be >> 16) as u8,
                        (be >> 8) as u8,
                        be as u8,
                    ];
                    unsafe { crate::arch::x86_64::io::sti(); }
                    let res = crate::net::socket::connect(id, ip, tf.rdx as u16);
                    unsafe { crate::arch::x86_64::io::cli(); }
                    tf.rax = match res {
                        Ok(()) => 0,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_RESOLVE => {
                    // SYS_RESOLVE(name, name_len, buf, len) -> 0, 4 байта IPv4
                    let Some(name) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let Some(out) = user_buf(tf.rdx, tf.r10, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    if out.len() < 4 {
                        tf.rax = (-22i64) as u64;
                        return;
                    }
                    crate::drivers::virtio_net::init();
                    unsafe { crate::arch::x86_64::io::sti(); }
                    let res = crate::net::dns::resolve(name);
                    unsafe { crate::arch::x86_64::io::cli(); }
                    tf.rax = match res {
                        Ok(ip) => {
                            out[..4].copy_from_slice(&ip);
                            0
                        }
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_PIPE => {
                    // SYS_PIPE(buf, len): два fd — чтение и запись
                    let Some(out) = user_buf(tf.rdi, tf.rsi, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    if out.len() < 8 {
                        tf.rax = (-22i64) as u64;
                        return;
                    }
                    let Some(id) = crate::kernel::pipe::create() else {
                        tf.rax = (-24i64) as u64; // -EMFILE
                        return;
                    };
                    let slot = sched::current_slot();
                    let read_fd = match crate::kernel::vfs::open_pipe(slot, id, false) {
                        Ok(fd) => fd,
                        Err(_) => {
                            crate::kernel::pipe::close_reader(id);
                            crate::kernel::pipe::close_writer(id);
                            tf.rax = (-24i64) as u64;
                            return;
                        }
                    };
                    let write_fd = match crate::kernel::vfs::open_pipe(slot, id, true) {
                        Ok(fd) => fd,
                        Err(_) => {
                            // Закрываем уже выданный read-fd, иначе слот fd
                            // утекает при каждом неудачном pipe().
                            let _ = crate::kernel::vfs::close(slot, read_fd);
                            crate::kernel::pipe::close_writer(id);
                            tf.rax = (-24i64) as u64;
                            return;
                        }
                    };
                    out[..4].copy_from_slice(&read_fd.to_le_bytes());
                    out[4..8].copy_from_slice(&write_fd.to_le_bytes());
                    tf.rax = 0;
                }
                abi::SYS_DUP2 => {
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::dup2(slot, tf.rdi as u32, tf.rsi as u32) {
                        Ok(()) => 0,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_POLL => {
                    // SYS_POLL(entries, count, timeout_ms) -> маска готовых
                    let count = tf.rsi as usize;
                    if count == 0 || count > 64 {
                        tf.rax = (-22i64) as u64;
                        return;
                    }
                    let Some(bytes) = user_buf(tf.rdi, (count * 8) as u64, false) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let timeout = tf.rdx;
                    let start = crate::arch::x86_64::pit::jiffies();
                    loop {
                        let mut mask = 0u64;
                        for i in 0..count {
                            let off = i * 8;
                            let kind = u32::from_le_bytes([
                                bytes[off],
                                bytes[off + 1],
                                bytes[off + 2],
                                bytes[off + 3],
                            ]);
                            let id = u32::from_le_bytes([
                                bytes[off + 4],
                                bytes[off + 5],
                                bytes[off + 6],
                                bytes[off + 7],
                            ]);
                            let ready = match kind {
                                abi::POLL_CONSOLE => crate::drivers::tty::input_pending(),
                                abi::POLL_MOUSE => {
                                    if crate::drivers::fb::owner() != sched::current_pid() {
                                        tf.rax = (-1i64) as u64;
                                        return;
                                    }
                                    crate::drivers::mouse::has_pending()
                                },
                                abi::POLL_PIPE_READ => {
                                    // id — это fd; канал нужно разрешить через таблицу.
                                    let slot = sched::current_slot();
                                    match crate::kernel::vfs::pipe_of(slot, id) {
                                        Some(pipe_id) => crate::kernel::pipe::readable(pipe_id),
                                        // Не канал чтения — «готов», чтобы read вернул ошибку.
                                        None => true,
                                    }
                                }
                                _ => false,
                            };
                            if ready {
                                mask |= 1 << i;
                            }
                        }
                        if mask != 0 {
                            tf.rax = mask;
                            return;
                        }
                        // timeout == 0 — «проверить и вернуться», как в poll(2).
                        if timeout == 0 {
                            tf.rax = 0;
                            return;
                        }
                        if crate::arch::x86_64::pit::jiffies().wrapping_sub(start) * 10 >= timeout {
                            tf.rax = 0;
                            return;
                        }
                        unsafe {
                            crate::arch::x86_64::io::sti();
                            crate::arch::x86_64::io::hlt();
                            crate::arch::x86_64::io::cli();
                        }
                    }
                }
                abi::SYS_TIME => {
                    tf.rax = crate::arch::x86_64::pit::jiffies() * 10;
                }
                abi::SYS_FB => {
                    // SYS_FB(op, a, b, c)
                    // Менять режим и отображать LFB может только один процесс.
                    // Мёртвый владелец не блокирует следующий запуск.
                    let pid = sched::current_pid();
                    match tf.rdi {
                        abi::FB_INFO => {
                            if tf.rdx < 16 {
                                tf.rax = (-22i64) as u64;
                                return;
                            }
                            let Some(out) = user_buf(tf.rsi, 16, true) else {
                                tf.rax = (-14i64) as u64;
                                return;
                            };
                            match crate::drivers::fb::info() {
                                Some(i) => {
                                    let fields = [i.width, i.height, i.pitch, i.bpp];
                                    let dst = out.as_mut_ptr() as *mut u32;
                                    for (k, v) in fields.iter().enumerate() {
                                        unsafe { dst.add(k).write_unaligned(*v); }
                                    }
                                    tf.rax = 0;
                                }
                                None => tf.rax = (-19i64) as u64, // -ENODEV
                            }
                        }
                        abi::FB_MAP => {
                            if crate::drivers::fb::owner() != pid {
                                tf.rax = (-1i64) as u64; // -EPERM
                                return;
                            }
                            tf.rax = match crate::drivers::fb::map_user(tf.rsi) {
                                Ok(()) => 0,
                                Err("fb must be mapped at FB_VA") => (-22i64) as u64,
                                Err(_) => (-12i64) as u64, // -ENOMEM
                            };
                        }
                        abi::FB_RESTORE => {
                            if crate::drivers::fb::owner() != pid {
                                tf.rax = (-1i64) as u64;
                                return;
                            }
                            crate::drivers::fb::restore_text();
                            crate::drivers::fb::set_owner(0);
                            crate::drivers::vga::redraw();
                            tf.rax = 0;
                        }
                        abi::FB_INIT => {
                            let w = tf.rsi as u32;
                            let h = tf.rdx as u32;
                            let cur = crate::drivers::fb::owner();
                            if cur != 0 && cur != pid {
                                if sched::pid_alive(cur) {
                                    tf.rax = (-1i64) as u64; // -EPERM
                                    return;
                                }
                                crate::drivers::fb::set_owner(0);
                            }
                            // Владельцем становимся только после успешной
                            // смены режима: неудачный init не должен скводить
                            // дисплей и блокировать настоящий рабочий стол.
                            tf.rax = match crate::drivers::fb::init(w, h) {
                                Ok(_) => {
                                    crate::drivers::fb::set_owner(pid);
                                    0
                                }
                                Err(_) => (-19i64) as u64,
                            };
                        }
                        _ => tf.rax = (-22i64) as u64,
                    }
                }
                abi::SYS_SYSINFO => {
                    // SYS_SYSINFO(buf, len) -> 0
                    if tf.rsi < (abi::SI_WORDS * 8) as u64 {
                        tf.rax = (-22i64) as u64; // -EINVAL
                        return;
                    }
                    let Some(out) = user_buf(tf.rdi, (abi::SI_WORDS * 8) as u64, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let (mem_total, mem_free) = crate::mm::pmm::stats();
                    let (heap_used, heap_free) = crate::mm::kmalloc::stats();
                    let words: [u64; abi::SI_WORDS] = [
                        crate::arch::x86_64::pit::jiffies() * 10,
                        mem_total as u64,
                        mem_free as u64,
                        heap_used as u64,
                        heap_free as u64,
                        sched::process_count() as u64,
                        sched::idle_wakeups(),
                        crate::arch::x86_64::pit::jiffies(),
                    ];
                    let dst = out.as_mut_ptr() as *mut u64;
                    for (k, v) in words.iter().enumerate() {
                        unsafe { dst.add(k).write_unaligned(*v); }
                    }
                    tf.rax = 0;
                }
                abi::SYS_SCREEN => {
                    // SYS_SCREEN(op, a, b, c)
                    match tf.rdi {
                        abi::SCREEN_INFO => {
                            tf.rax = ((crate::drivers::vga::ROWS as u64) << 16)
                                | crate::drivers::vga::COLS as u64;
                        }
                        abi::SCREEN_BLIT => {
                            let packed = tf.rsi as u32;
                            let x = (packed & 0xFF) as usize;
                            let y = ((packed >> 8) & 0xFF) as usize;
                            let w = ((packed >> 16) & 0xFF) as usize;
                            let h = ((packed >> 24) & 0xFF) as usize;
                            let count = tf.r10 as usize;
                            // count ограничен экраном, поэтому count*2 не
                            // переполняется. Без этого Ring 3 мог подсунуть
                            // 2^63 и заставить ядро прочитать произвольную
                            // физическую память как массив ячеек.
                            let max_cells =
                                crate::drivers::vga::COLS * crate::drivers::vga::ROWS;
                            if count == 0 || count > max_cells || (tf.rdx & 1) != 0 {
                                tf.rax = (-22i64) as u64;
                                return;
                            }
                            let Some(bytes) = user_buf(tf.rdx, (count * 2) as u64, false) else {
                                tf.rax = (-14i64) as u64;
                                return;
                            };
                            let cells = unsafe {
                                core::slice::from_raw_parts(bytes.as_ptr() as *const u16, count)
                            };
                            crate::drivers::vga::blit(x, y, w, h, cells);
                            tf.rax = 0;
                        }
                        abi::SCREEN_QUIET => {
                            crate::drivers::vga::set_quiet(tf.rsi != 0);
                            tf.rax = 0;
                        }
                        abi::SCREEN_DUMP => {
                            let Some(out) = user_buf(tf.rsi, tf.rdx, true) else {
                                tf.rax = (-14i64) as u64;
                                return;
                            };
                            tf.rax = crate::drivers::vga::dump_text(out) as u64;
                        }
                        _ => tf.rax = (-22i64) as u64,
                    }
                }
                abi::SYS_MOUSE => {
                    if crate::drivers::fb::owner() != sched::current_pid() {
                        tf.rax = (-1i64) as u64;
                        return;
                    }
                    if tf.rsi < core::mem::size_of::<abi::MouseEvent>() as u64 {
                        tf.rax = (-22i64) as u64;
                        return;
                    }
                    let Some(out) = user_buf(tf.rdi, 12, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    tf.rax = if let Some(event) = crate::drivers::mouse::try_pop() {
                        out[..4].copy_from_slice(&event.dx.to_le_bytes());
                        out[4..8].copy_from_slice(&event.dy.to_le_bytes());
                        out[8..12].copy_from_slice(&event.buttons.to_le_bytes());
                        1
                    } else { 0 };
                }
                abi::SYS_READKEY => {
                    // Блокирующее чтение одного нажатия: TUI не хочет построчный ввод.
                    unsafe { crate::arch::x86_64::io::sti(); }
                    let key = crate::drivers::tty::read_key_raw();
                    unsafe { crate::arch::x86_64::io::cli(); }
                    tf.rax = key as u64;
                }
                abi::SYS_GETUID => {
                    tf.rax = sched::current_uid() as u64;
                }
                abi::SYS_GETGID => {
                    tf.rax = sched::current_gid() as u64;
                }
                abi::SYS_SETUID => {
                    let uid = tf.rdi as u16;
                    let current = sched::current_uid();
                    if current != 0 && uid != current {
                        tf.rax = (-1i64) as u64; // -EPERM
                        return;
                    }
                    sched::set_current_uid(uid);
                    tf.rax = 0;
                }
                abi::SYS_SETGID => {
                    let gid = tf.rdi as u16;
                    let current = sched::current_uid();
                    if current != 0 && gid != sched::current_gid() {
                        tf.rax = (-1i64) as u64;
                        return;
                    }
                    sched::set_current_gid(gid);
                    tf.rax = 0;
                }
                abi::SYS_UNLINK => {
                    // SYS_UNLINK(path, path_len) — через общий слой с проверками.
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    tf.rax = match crate::fs::path::remove(path) {
                        Ok(()) => 0,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_CHMOD => {
                    // SYS_CHMOD(path, path_len, mode) — владелец или root
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let st = match crate::fs::path::stat(path) {
                        Ok(st) => st,
                        Err(e) => {
                            tf.rax = fs_errno(e);
                            return;
                        }
                    };
                    let uid = sched::current_uid();
                    if uid != 0 && uid != st.uid {
                        tf.rax = (-1i64) as u64; // -EPERM
                        return;
                    }
                    tf.rax = match crate::fs::path::chmod(path, tf.rdx as u16) {
                        Ok(()) => 0,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_READ | abi::SYS_RECV => {
                    // SYS_READ(fd, buf, len) через таблицу дескрипторов
                    let fd = tf.rdi as u32;
                    let ptr = tf.rsi;
                    let len = tf.rdx as usize;
                    if len == 0 {
                        tf.rax = 0;
                        return;
                    }
                    if from_user {
                        let cr3 = unsafe { crate::arch::x86_64::io::read_cr3() };
                        if !crate::mm::vmm::is_user_range_mapped(cr3, ptr, len, true) {
                            tf.rax = (-14i64) as u64; // -EFAULT
                            return;
                        }
                    }
                    let out = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) };
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::read(slot, fd, out) {
                        Ok(n) => n as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_SPAWN_STDIO => {
                    // SYS_SPAWN_STDIO(path, path_len, in_fd, out_fd)
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let argv = [path];
                    tf.rax = match crate::kernel::exec::spawn_program_stdio(
                        &argv,
                        tf.rdx as u32,
                        tf.r10 as u32,
                    ) {
                        Ok(pid) => pid as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_READLINE => {
                    // SYS_READLINE(fd, buf, len)
                    let len = tf.rdx as usize;
                    if len == 0 {
                        tf.rax = 0;
                        return;
                    }
                    let Some(out) = user_buf(tf.rsi, len as u64, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let slot = sched::current_slot();
                    tf.rax = match crate::kernel::vfs::readline(slot, tf.rdi as u32, out) {
                        Ok(n) => n as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_FREAD => {
                    // SYS_FREAD(path_ptr, path_len, buf, len)
                    let (Some(path), Some(out)) = (user_path(tf.rdi, tf.rsi), user_buf(tf.rdx, tf.r10, true))
                    else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    tf.rax = match crate::fs::path::read(path, out) {
                        Ok((n, _)) => n as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_FWRITE => {
                    // SYS_FWRITE(path_ptr, path_len, buf, len)
                    let (Some(path), Some(data)) = (user_path(tf.rdi, tf.rsi), user_buf(tf.rdx, tf.r10, false))
                    else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    tf.rax = match crate::fs::path::write(path, data, crate::fs::ramfs::FileKind::Text) {
                        Ok(()) => data.len() as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_PS => {
                    // SYS_PS(buf, len) -> текст таблицы задач
                    let Some(out) = user_buf(tf.rdi, tf.rsi, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    tf.rax = sched::ps_lines(out) as u64;
                }
                abi::SYS_KILL => {
                    // SYS_KILL(pid, sig). sig=0 — проверка существования,
                    // а не SIGTERM. Чужой процесс можно убить только если он
                    // твой ребёнок; PID 1 и владелец дисплея защищены.
                    let pid = tf.rdi as u32;
                    let sig = tf.rsi as u32;
                    let caller = sched::current_pid();
                    if sig == 0 {
                        tf.rax = if sched::pid_alive(pid) { 0 } else { (-3i64) as u64 };
                        return;
                    }
                    if pid == 0 || (pid == 1 && caller != 0) {
                        tf.rax = (-1i64) as u64; // -EPERM
                        return;
                    }
                    let owner = crate::drivers::fb::owner();
                    if pid == owner && caller != 0 && caller != pid {
                        tf.rax = (-1i64) as u64;
                        return;
                    }
                    if caller != 0
                        && caller != pid
                        && !sched::is_descendant(caller, pid)
                    {
                        tf.rax = (-1i64) as u64;
                        return;
                    }
                    if sig >= 32 {
                        tf.rax = (-22i64) as u64; // -EINVAL
                        return;
                    }
                    tf.rax = if sched::send_signal(pid, sig) {
                        0
                    } else {
                        (-3i64) as u64 // -ESRCH
                    };
                }
                abi::SYS_SIGNAL => {
                    // SYS_SIGNAL(sig, disposition)
                    let sig = tf.rdi as u32;
                    let ignore = tf.rsi == crate::abi::SIG_IGN;
                    tf.rax = if sched::set_signal_disposition(sig, ignore) {
                        0
                    } else {
                        (-22i64) as u64 // -EINVAL
                    };
                }
                abi::SYS_EXIT => {
                    // SYS_EXIT(code)
                    let pid = sched::current_pid();
                    // Возврат текстового режима делает exit_current через
                    // fb::on_process_exit и только для владельца дисплея.
                    crate::printk!("[proc] PID {} exited (code={})\n", pid, tf.rdi as i64);
                    sched::exit_current(tf.rdi as i64);
                }
                abi::SYS_SPAWN => {
                    // SYS_SPAWN(path_ptr, path_len, args_ptr, args_len) -> pid
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let args = match user_args(tf.rdx, tf.r10) {
                        Ok(args) => args,
                        Err(errno) => {
                            tf.rax = errno;
                            return;
                        }
                    };
                    let mut argv: [&str; crate::kernel::exec::MAX_ARGV] =
                        [""; crate::kernel::exec::MAX_ARGV];
                    let argc = crate::kernel::exec::build_argv(path, args, &mut argv);
                    tf.rax = match crate::kernel::exec::spawn_program(&argv[..argc]) {
                        Ok(pid) => pid as u64,
                        Err(e) => fs_errno(e),
                    };
                }
                abi::SYS_WAITPID => {
                    // SYS_WAITPID(pid) -> код выхода или -ECHILD
                    let pid = tf.rdi as u32;
                    let caller = sched::current_pid();
                    // Ждать можно только своего ребёнка: иначе можно выбрать
                    // цель глобального Ctrl+C (wait_for шлёт сигнал pid).
                    if pid == 0 || pid == caller || sched::parent_of(pid) != Some(caller) {
                        tf.rax = (-10i64) as u64; // -ECHILD
                        return;
                    }
                    tf.rax = match sched::wait_for(pid) {
                        Some(code) => code as u64,
                        None => (-10i64) as u64,
                    };
                    sched::reap_dead();
                }
                abi::SYS_LIST => {
                    // SYS_LIST(path, path_len, buf, len) -> имена через '\n', каталоги с '/'
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let Some(out) = user_buf(tf.rdx, tf.r10, true) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    let mut norm = [0u8; crate::fs::mount::MAX_PATH];
                    let Some((fs_id, rest)) = crate::fs::mount::resolve(path, &mut norm) else {
                        tf.rax = (-36i64) as u64; // -ENAMETOOLONG
                        return;
                    };
                    tf.rax = match fs_id {
                        crate::fs::mount::FsId::Disk => {
                            let mut entries = [crate::fs::diskfs::Entry::empty(); 32];
                            match crate::fs::diskfs::list_dir(rest, &mut entries) {
                                Ok(n) => {
                                    let mut written = 0usize;
                                    for e in entries.iter().take(n) {
                                        let name = e.name_str().as_bytes();
                                        let suffix: &[u8] =
                                            if e.kind == crate::fs::diskfs::Kind::Dir {
                                                b"/\n"
                                            } else {
                                                b"\n"
                                            };
                                        if written + name.len() + suffix.len() > out.len() {
                                            break;
                                        }
                                        out[written..written + name.len()].copy_from_slice(name);
                                        written += name.len();
                                        out[written..written + suffix.len()]
                                            .copy_from_slice(suffix);
                                        written += suffix.len();
                                    }
                                    written as u64
                                }
                                Err(e) => fs_errno(e),
                            }
                        }
                        crate::fs::mount::FsId::Dev => {
                            crate::fs::root::list_devices(out) as u64
                        }
                        crate::fs::mount::FsId::Root => {
                            match crate::fs::root::list_text(rest, out) {
                                Ok(n) => n as u64,
                                Err(e) => fs_errno(e),
                            }
                        }
                    };
                }
                abi::SYS_MKDIR => {
                    // SYS_MKDIR(path_ptr, path_len)
                    let Some(path) = user_path(tf.rdi, tf.rsi) else {
                        tf.rax = (-14i64) as u64;
                        return;
                    };
                    // Общий путь, а не diskfs напрямую: иначе проверки прав
                    // родительского каталога обходятся.
                    tf.rax = match crate::fs::path::mkdir(path) {
                        Ok(()) => 0,
                        Err(e) => fs_errno(e),
                    };
                }
                _ => tf.rax = (-38i64) as u64, // -ENOSYS
            }
        }
        8 => {
            // Double fault: диагностируем и останавливаемся, не пытаясь продолжить.
            let cr2 = unsafe { read_cr2() };
            crate::eprintk!(
                "\n[DOUBLE FAULT] RIP=0x{:016x} RSP=0x{:016x} CR2=0x{:016x}\nSystem halted.\n",
                tf.rip, tf.rsp, cr2
            );
            loop {
                unsafe {
                    crate::arch::x86_64::io::cli();
                    crate::arch::x86_64::io::hlt();
                }
            }
        }
        v if v < 32 => {
            let cr2 = unsafe { read_cr2() };
            if (tf.cs & 3) == 3 {
                let pid = sched::current_pid();
                crate::printk!(
                    "[PROC FAULT] PID={} exception=#{} err=0x{:x} RIP=0x{:016x} CR2=0x{:016x} -> killed\n",
                    pid, v, tf.err_code, tf.rip, cr2
                );
                // Любое исключение пользовательского режима — SIGSEGV.
                sched::exit_current(-(crate::abi::SIGSEGV as i64));
            }
            crate::eprintk!(
                "\n[KERNEL PANIC] CPU Exception #{} (err=0x{:x})\n  RIP=0x{:016x} RSP=0x{:016x} CR2=0x{:016x}\n  RAX=0x{:016x} RBX=0x{:016x} RCX=0x{:016x} RDX=0x{:016x}\nSystem halted.\n",
                v, tf.err_code, tf.rip, tf.rsp, cr2, tf.rax, tf.rbx, tf.rcx, tf.rdx
            );
            loop {
                unsafe {
                    crate::arch::x86_64::io::cli();
                    crate::arch::x86_64::io::hlt();
                }
            }
        }
        _ => {}
    }

    // Перед возвратом в user mode доставляем ожидающий сигнал.
    if (tf.cs & 3) == 3 {
        sched::deliver_pending_signal();
    }
}
