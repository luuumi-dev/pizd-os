use crate::arch::x86_64::{io::reboot_8042, pit};
use crate::drivers::{tty, vga};
use crate::fs::diskfs;
use crate::fs::mount::{self, FsId};
use crate::fs::path::{disk_path, mkdir as fs_mkdir, read as fs_read, write as fs_write};
use crate::fs::ramfs::{self, FileKind};

fn read_path(path: &str, buf: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    fs_read(path, buf)
}

fn print_fs_error(prefix: &str, path: &str, e: &str) {
    crate::printk!("{}: {}: {}\n", prefix, path, e);
}
use crate::kernel::sched;
use crate::mm::{kmalloc, pmm};

fn cmd_write(name: &str) {
    if name.is_empty() {
        crate::printk!("usage: write <filename>\n");
        return;
    }
    crate::printk!("Enter text ('.' on its own line to save, Ctrl+C to cancel):\n");
    let mut doc = [0u8; 2048];
    let mut total = 0usize;
    let mut line_buf = [0u8; tty::LINE_MAX];
    loop {
        let Some(line) = tty::read_line("> ", &mut line_buf) else {
            crate::printk!("cancelled\n");
            return;
        };
        if line == "." {
            break;
        }
        let b = line.as_bytes();
        if total + b.len() + 1 > doc.len() {
            crate::printk!("file buffer full (2048B)\n");
            break;
        }
        doc[total..total + b.len()].copy_from_slice(b);
        total += b.len();
        doc[total] = b'\n';
        total += 1;
    }
    let saved = fs_write(name, &doc[..total], FileKind::Text);
    match saved {
        Ok(()) => crate::printk!("saved {} ({} bytes)\n", name, total),
        Err(e) => print_fs_error("write", name, e),
    }
}

/// Создаёт адресное пространство с одной страницей кода и одной страницей стека.
/// Возвращает (pml4, точка входа, начальный RSP).
fn make_user_image(prog: &[u8]) -> Option<(u64, u64, u64)> {
    use crate::mm::{pmm, vmm};
    const CODE_VA: u64 = 0x4000_0000;
    const STACK_VA: u64 = 0x4000_2000;

    if prog.len() > 4096 {
        return None;
    }
    let pml4 = vmm::create_user_pml4()?;
    let Some(code) = pmm::alloc_frame() else {
        vmm::destroy_user_pml4(pml4);
        return None;
    };
    let Some(stack) = pmm::alloc_frame() else {
        pmm::free_frame(code);
        vmm::destroy_user_pml4(pml4);
        return None;
    };
    if vmm::map_page_in(pml4, CODE_VA, code, vmm::PAGE_USER | vmm::PAGE_WRITABLE).is_err() {
        pmm::free_frame(code);
        pmm::free_frame(stack);
        vmm::destroy_user_pml4(pml4);
        return None;
    }
    if vmm::map_page_in(
        pml4,
        STACK_VA,
        stack,
        vmm::PAGE_USER | vmm::PAGE_WRITABLE | vmm::PAGE_NO_EXECUTE,
    )
    .is_err()
    {
        // code уже отображён: его освободит destroy_user_pml4.
        pmm::free_frame(stack);
        vmm::destroy_user_pml4(pml4);
        return None;
    }
    unsafe {
        core::ptr::write_bytes(code as *mut u8, 0, 4096);
        core::ptr::copy_nonoverlapping(prog.as_ptr(), code as *mut u8, prog.len());
    }
    // RSP указывает на последний адресуемый байт стека, а не за его границу.
    Some((pml4, CODE_VA, STACK_VA + 4096 - 8))
}

fn cmd_ring3test() {
    use crate::arch::x86_64::io::hlt;
    use crate::mm::{pmm, vmm};

    // 1) Process A: valid SYS_WRITE + invalid SYS_WRITE(0x100000) -> exits with RAX (-14 = EFAULT)
    let mut prog_a = [0u8; 0x80 + 26];
    prog_a[..54].copy_from_slice(&[
        0xB8, 0x01, 0x00, 0x00, 0x00,             // mov eax, 1 (SYS_WRITE)
        0xBF, 0x01, 0x00, 0x00, 0x00,             // mov edi, 1
        0xBE, 0x80, 0x00, 0x00, 0x40,             // mov esi, 0x40000080
        0xBA, 0x1A, 0x00, 0x00, 0x00,             // mov edx, 26
        0xCD, 0x80,                               // int 0x80
        0xB8, 0x01, 0x00, 0x00, 0x00,             // mov eax, 1 (SYS_WRITE)
        0xBF, 0x01, 0x00, 0x00, 0x00,             // mov edi, 1
        0xBE, 0x00, 0x00, 0x10, 0x00,             // mov esi, 0x100000 (kernel addr!)
        0xBA, 0x08, 0x00, 0x00, 0x00,             // mov edx, 8
        0xCD, 0x80,                               // int 0x80 -> RAX = -14
        0x48, 0x89, 0xC7,                         // mov rdi, rax
        0xB8, crate::abi::SYS_EXIT as u8,         // mov eax, SYS_EXIT
        0x00, 0x00, 0x00,                         // imm32 = 60
        0xCD, 0x80,                               // int 0x80
    ]);
    let msg = b"[ring3] hello via syscall\n";
    prog_a[0x80..0x80 + msg.len()].copy_from_slice(msg);

    let Some((pml4_a, entry_a, rsp_a)) = make_user_image(&prog_a) else {
        crate::printk!("ring3test: out of memory\n");
        return;
    };
    let Some(pid_a) = sched::spawn_user("ring3_ok", pml4_a, entry_a, rsp_a, 0, 0) else {
        vmm::destroy_user_pml4(pml4_a);
        crate::printk!("ring3test: scheduler full\n");
        return;
    };
    // Ждём и собираем код выхода: зомби освобождается только сборщиком.
    let _ = sched::wait_for(pid_a);

    // 2) Process B: attempts direct read from kernel memory [0x100000] -> #PF killed
    let prog_b: [u8; 7] = [
        0x8B, 0x04, 0x25, 0x00, 0x00, 0x10, 0x00, // mov eax, [0x100000]
    ];
    let Some((pml4_b, entry_b, rsp_b)) = make_user_image(&prog_b) else {
        crate::printk!("ring3test: out of memory\n");
        return;
    };
    let Some(pid_b) = sched::spawn_user("ring3_fault", pml4_b, entry_b, rsp_b, 0, 0) else {
        vmm::destroy_user_pml4(pml4_b);
        crate::printk!("ring3test: scheduler full\n");
        return;
    };
    let _ = sched::wait_for(pid_b);
    sched::reap_dead();
    crate::printk!("ring3test: kernel survived both Ring 3 tests!\n");
}

fn cmd_run(args: &str) {
    let mut words = args.split_whitespace();
    let Some(name) = words.next() else {
        crate::printk!("usage: run <elf_file> [args...]\n");
        return;
    };
    let rest = args[name.len()..].trim();

    let mut argv: [&str; crate::kernel::exec::MAX_ARGV] = [""; crate::kernel::exec::MAX_ARGV];
    let argc = crate::kernel::exec::build_argv(name, rest, &mut argv);
    match crate::kernel::exec::spawn_program(&argv[..argc]) {
        Ok(pid) => {
            // Ядерная оболочка ждёт «тихо»: она не должна становиться
            // передним планом, иначе Ctrl+C в приглашении убивал бы её саму.
            // Передний план регистрирует та оболочка, которая запускает программу.
            let code = sched::wait_for_quiet(pid).unwrap_or(-1);
            sched::reap_dead();
            if code != 0 {
                crate::printk!("run: {} exited with code {}\n", name, code);
            }
        }
        Err(e) => print_fs_error("run", name, e),
    }
}

// Raw-sector diagnostics; writes are explicit and replace the entire sector.
fn cmd_block(args: &str, write: bool) {
    let (sector, text) = args.trim().split_once(' ').unwrap_or((args.trim(), ""));
    let Ok(sector) = sector.parse::<u64>() else {
        crate::printk!("block: expected a decimal sector number\n");
        return;
    };
    let mut buf = [0u8; 512];
    if write {
        if text.is_empty() || text.len() > buf.len() {
            crate::printk!("block: supply 1..=512 bytes of text\n");
            return;
        }
        buf[..text.len()].copy_from_slice(text.as_bytes());
        match crate::drivers::virtio_blk::write_sector(sector, &buf)
            .and_then(|_| crate::drivers::virtio_blk::flush()) {
            Ok(()) => crate::printk!("block: wrote sector {}\n", sector),
            Err(e) => crate::printk!("block: {}\n", e),
        }
    } else {
        match crate::drivers::virtio_blk::read_sector(sector, &mut buf) {
            Ok(()) => {
                crate::printk!("block: sector {}:", sector);
                for b in &buf { crate::printk!("{:02x}", b); }
                crate::printk!("\n");
            }
            Err(e) => crate::printk!("block: {}\n", e),
        }
    }
}

fn cmd_ls(arg: &str) {
    if arg.is_empty() {
        ramfs::list_files();
        return;
    }
    let mut norm = [0u8; mount::MAX_PATH];
    let Some((fs_id, rest)) = mount::resolve(arg, &mut norm) else {
        crate::printk!("ls: {}: path too long\n", arg);
        return;
    };
    match fs_id {
        FsId::Disk => {
            if !diskfs::is_mounted() {
                crate::printk!("ls: {}: not mounted (use 'mount' or 'mkfs')\n", arg);
                return;
            }
            let mut entries = [diskfs::Entry::empty(); 64];
            match diskfs::list_dir(rest, &mut entries) {
                Ok(0) => crate::printk!("{}: empty\n", arg),
                Ok(n) => {
                    for e in entries.iter().take(n) {
                        let kind = match e.kind {
                            diskfs::Kind::Dir => "dir ",
                            diskfs::Kind::Text => "text",
                            diskfs::Kind::Binary => "bin ",
                        };
                        crate::printk!("  {:<32} {:>7} B  {}\n", e.name_str(), e.size, kind);
                    }
                }
                Err(e) => print_fs_error("ls", arg, e),
            }
        }
        FsId::Dev => {
            let mut buf = [0u8; 512];
            let n = crate::fs::root::list_devices(&mut buf);
            crate::printk!("{}", core::str::from_utf8(&buf[..n]).unwrap_or(""));
        }
        FsId::Root => {
            let mut buf = [0u8; 512];
            match crate::fs::root::list_text(rest, &mut buf) {
                Ok(0) => crate::printk!("{}: empty\n", arg),
                Ok(n) => crate::printk!("{}", core::str::from_utf8(&buf[..n]).unwrap_or("")),
                Err(e) => print_fs_error("ls", arg, e),
            }
        }
    }
}

fn cmd_netinfo() {
    // Ленивая инициализация: без сети устройство не нужно.
    crate::drivers::virtio_net::init();
    if !crate::drivers::virtio_net::is_ready() {
        crate::printk!("net: no virtio-net device\n");
        return;
    }
    let mac = crate::drivers::virtio_net::mac();
    crate::printk!(
        "net: virtio-net ready, mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
}

fn parse_ip(text: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = text.split('.');
    for slot in out.iter_mut() {
        *slot = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

fn cmd_ping(arg: &str) {
    let Some(ip) = parse_ip(arg) else {
        crate::printk!("usage: ping <a.b.c.d>\n");
        return;
    };
    crate::drivers::virtio_net::init();
    crate::printk!(
        "ping: {} -> {}.{}.{}.{}\n",
        crate::sysconf::HOSTNAME,
        ip[0], ip[1], ip[2], ip[3]
    );
    match crate::net::ping(ip) {
        Ok(ticks) => crate::printk!("reply from {}.{}.{}.{} in {} ticks\n", ip[0], ip[1], ip[2], ip[3], ticks),
        Err(e) => crate::printk!("ping: {}\n", e),
    }
}

fn cmd_dns(arg: &str) {
    if arg.is_empty() {
        crate::printk!("usage: dns <name>\n");
        return;
    }
    crate::drivers::virtio_net::init();
    match crate::net::dns::resolve(arg) {
        Ok(ip) => crate::printk!("{} -> {}.{}.{}.{}\n", arg, ip[0], ip[1], ip[2], ip[3]),
        Err(e) => crate::printk!("dns: {}\n", e),
    }
}

fn append(out: &mut [u8], len: &mut usize, text: &str) {
    let bytes = text.as_bytes();
    let space = out.len().saturating_sub(*len);
    let n = bytes.len().min(space);
    out[*len..*len + n].copy_from_slice(&bytes[..n]);
    *len += n;
}

fn cmd_http(args: &str) {
    let mut it = args.split_whitespace();
    let host = it.next().unwrap_or("");
    let path = it.next().unwrap_or("/");
    if host.is_empty() {
        crate::printk!("usage: http <host> [path]\n");
        return;
    }
    crate::drivers::virtio_net::init();
    let ip = match crate::net::dns::resolve(host) {
        Ok(ip) => ip,
        Err(e) => {
            crate::printk!("http: dns {}: {}\n", host, e);
            return;
        }
    };
    crate::printk!("http: {} -> {}.{}.{}.{}:80\n", host, ip[0], ip[1], ip[2], ip[3]);

    let mut conn = match crate::net::tcp::connect(ip, 80, 40000) {
        Ok(c) => c,
        Err(e) => {
            crate::printk!("http: {}\n", e);
            return;
        }
    };

    let mut request = [0u8; 256];
    let mut len = 0usize;
    append(&mut request, &mut len, "GET ");
    append(&mut request, &mut len, path);
    append(&mut request, &mut len, " HTTP/1.0\r\nHost: ");
    append(&mut request, &mut len, host);
    append(&mut request, &mut len, "\r\nConnection: close\r\n\r\n");
    if let Err(e) = crate::net::tcp::send(&mut conn, &request[..len]) {
        crate::printk!("http: {}\n", e);
        return;
    }

    let mut total = 0usize;
    let mut shown = 0usize;
    loop {
        let mut buf = [0u8; 512];
        match crate::net::tcp::recv(&mut conn, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                // Показываем только начало ответа: заголовки и первые строки.
                if shown < 320 {
                    let take = n.min(320 - shown);
                    if let Ok(text) = core::str::from_utf8(&buf[..take]) {
                        crate::printk!("{}", text);
                    }
                    shown += take;
                }
                if total > 8192 {
                    break;
                }
            }
            Err(e) => {
                crate::printk!("\nhttp: {}\n", e);
                break;
            }
        }
    }
    let _ = crate::net::tcp::close(&mut conn);
    crate::printk!("\nhttp: received {} bytes\n", total);
}

fn cmd_screendump() {
    let mut buf = [0u8; 2048];
    let n = crate::drivers::vga::dump_text(&mut buf);
    // Вывод только в последовательный порт: экран остаётся как есть.
    for &byte in &buf[..n] {
        if byte == b'\n' {
            crate::drivers::serial::write_byte(b'\r');
        }
        crate::drivers::serial::write_byte(byte);
    }
}

#[inline(never)]
fn stack_probe(depth: usize) -> usize {
    let mut pad = [0u8; 256];
    unsafe { core::ptr::write_volatile(&mut pad[0], depth as u8) };
    let here = (&raw const pad) as usize;
    if depth < 100_000 {
        return stack_probe(depth + 1) ^ here;
    }
    here
}

fn cmd_stackoverflow() {
    crate::printk!("overflow: probing the guard page on purpose\n");
    let v = stack_probe(0);
    // Сюда попадать не должны: переполнение обязано упереться в защитную страницу.
    crate::printk!("overflow: survived depth probe (unexpected) {}\n", v);
}

fn cmd_stackcheck() {
    match crate::kernel::sched::check_stacks() {
        Ok(n) => crate::printk!("stacks: {} guards intact\n", n),
        Err(pid) => crate::printk!("stacks: PID {} overflowed its kernel stack\n", pid),
    }
}

fn cmd_heapcheck() {
    match crate::mm::kmalloc::check() {
        Ok(blocks) => crate::printk!("heap: {} blocks, list intact\n", blocks),
        Err((addr, prev, prev_size, base)) => crate::printk!(
            "heap: corrupted at 0x{:x} (base 0x{:x}), prev 0x{:x} size {}\n",
            addr,
            base,
            prev,
            prev_size
        ),
    }
    let (used, free) = crate::mm::kmalloc::stats();
    crate::printk!("heap: used {} B, free {} B\n", used, free);
}

fn cmd_bench() {
    use crate::arch::x86_64::io::{hlt, rdtsc};
    use crate::arch::x86_64::pit;
    const SIZE: usize = 64 * 1024;

    // Калибровка TSC по PIT: 5 тиков по 10 мс.
    let j0 = pit::jiffies();
    let c0 = unsafe { rdtsc() };
    while pit::jiffies() - j0 < 5 {
        unsafe { hlt(); }
    }
    let elapsed_ticks = (pit::jiffies() - j0) as u64;
    let cycles_per_ms = (unsafe { rdtsc() } - c0) / (elapsed_ticks * 10).max(1);
    if cycles_per_ms == 0 {
        crate::printk!("bench: cannot calibrate timer\n");
        return;
    }

    let buf = kmalloc::kmalloc(SIZE);
    if buf.is_null() {
        crate::printk!("bench: out of heap\n");
        return;
    }
    let data = unsafe { core::slice::from_raw_parts_mut(buf, SIZE) };
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = (i & 0xFF) as u8;
    }

    let w0 = unsafe { rdtsc() };
    let wrote = crate::fs::path::write("/mnt/bench.bin", data, FileKind::Binary);
    let w1 = unsafe { rdtsc() };
    let read = crate::fs::path::read("/mnt/bench.bin", data);
    let r1 = unsafe { rdtsc() };

    // cycles_per_ms — тактов в миллисекунде, поэтому cycles / cycles_per_ms = мс.
    let micros = |cycles: u64| (cycles as u128 * 1000 / cycles_per_ms as u128).max(1);
    let mbs = |cycles: u64| {
        (SIZE as u128 * 1_000_000 / (1_048_576u128 * micros(cycles))) as u64
    };

    // Метаданные: сто stat подряд. Без кэша таблицы inode каждый из них
    // перечитывал два блока с диска.
    let m0 = unsafe { rdtsc() };
    for _ in 0..100 {
        let _ = crate::fs::path::stat("/mnt/bench.bin");
    }
    let m1 = unsafe { rdtsc() };
    let stat_us = micros(m1 - m0);

    match (wrote, read) {
        (Ok(()), Ok((n, _))) => {
            crate::printk!(
                "bench: {} KiB -> write {} us ({} MB/s), read {} us ({} MB/s), {} B\n",
                SIZE / 1024,
                micros(w1 - w0),
                mbs(w1 - w0),
                micros(r1 - w1),
                mbs(r1 - w1),
                n
            );
            crate::printk!(
                "bench: 100 stat -> {} us total, {} us each\n",
                stat_us,
                stat_us / 100
            );
        }
        _ => crate::printk!("bench: failed (is /mnt mounted?)\n"),
    }
    kmalloc::kfree(buf);
}

fn cmd_chmod(args: &str) {
    let mut it = args.split_whitespace();
    let (Some(mode), Some(path)) = (it.next(), it.next()) else {
        crate::printk!("usage: chmod <octal> <path>\n");
        return;
    };
    let Ok(mode) = u16::from_str_radix(mode, 8) else {
        crate::printk!("chmod: bad mode\n");
        return;
    };
    match crate::fs::path::chmod(path, mode) {
        Ok(()) => crate::printk!("{}: mode {:03o}\n", path, mode),
        Err(e) => print_fs_error("chmod", path, e),
    }
}

fn cmd_mkdir(arg: &str) {
    if arg.is_empty() {
        crate::printk!("usage: mkdir /mnt/<dir>\n");
        return;
    }
    match fs_mkdir(arg) {
        Ok(()) => crate::printk!("created {}\n", arg),
        Err(e) => print_fs_error("mkdir", arg, e),
    }
}

fn cmd_mkfs(force: bool) {
    if !crate::drivers::virtio_blk::is_ready() {
        crate::printk!("mkfs: no block device\n");
        return;
    }
    if let Some(info) = diskfs::info() {
        if info.files > 0 && !force {
            crate::printk!(
                "mkfs: /mnt holds {} file(s); rerun 'mkfs --force' to destroy them\n",
                info.files
            );
            return;
        }
    }
    match diskfs::format() {
        Ok(info) => crate::printk!(
            "mkfs: RUSTFS created ({} blocks, {} B each)\n",
            info.total_blocks,
            diskfs::BLOCK_SIZE
        ),
        Err(e) => crate::printk!("mkfs: {}\n", e),
    }
}

fn cmd_mount() {
    match diskfs::mount() {
        Ok(info) => crate::printk!(
            "mounted /mnt: RUSTFS, {} blocks, {} used, {} free, {} files\n",
            info.total_blocks,
            info.used_blocks,
            info.total_blocks - info.used_blocks,
            info.files
        ),
        Err(e) => crate::printk!("mount: {}\n", e),
    }
}

fn cmd_df() {
    match diskfs::info() {
        Some(info) => crate::printk!(
            "/mnt  RUSTFS  {} blocks total, {} used, {} free, {} files\n",
            info.total_blocks,
            info.used_blocks,
            info.total_blocks - info.used_blocks,
            info.files
        ),
        None => crate::printk!("/mnt: not mounted\n"),
    }
}

fn cmd_install(args: &str) {
    let mut it = args.split_whitespace();
    let (Some(src), Some(dst)) = (it.next(), it.next()) else {
        crate::printk!("usage: install <ramfs-file> /mnt/<name>\n");
        return;
    };
    let Some(dst_path) = disk_path(dst) else {
        crate::printk!("install: destination must be /mnt/<path>\n");
        return;
    };
    // Буфер равен максимальному загружаемому образу, иначе рабочий стол
    // (около 85 КиБ) не установить на диск.
    let cap = crate::kernel::exec::EXEC_MAX;
    let buf_ptr = kmalloc::kmalloc(cap);
    if buf_ptr.is_null() {
        crate::printk!("install: out of heap\n");
        return;
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr, cap) };
    match ramfs::read_into(src, buf) {
        Ok((n, kind)) => {
            let res = diskfs::write_file(dst_path, &buf[..n], kind);
            kmalloc::kfree(buf_ptr);
            match res {
                Ok(()) => crate::printk!("installed {} -> {} ({} bytes)\n", src, dst, n),
                Err(e) => print_fs_error("install", dst, e),
            }
        }
        Err(e) => {
            kmalloc::kfree(buf_ptr);
            print_fs_error("install", src, e);
        }
    }
}

fn cmd_cp(args: &str) {
    let mut it = args.split_whitespace();
    let (Some(src), Some(dst)) = (it.next(), it.next()) else {
        crate::printk!("usage: cp <src> <dst>\n");
        return;
    };
    let cap = crate::kernel::exec::EXEC_MAX;
    let ptr = kmalloc::kmalloc(cap);
    if ptr.is_null() {
        crate::printk!("cp: out of heap\n");
        return;
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(ptr, cap) };
    let res = match crate::fs::path::read(src, buf) {
        Ok((n, kind)) => crate::fs::path::write(dst, &buf[..n], kind).map(|()| n),
        Err(e) => Err(e),
    };
    kmalloc::kfree(ptr);
    match res {
        Ok(n) => crate::printk!("copied {} -> {} ({} bytes)\n", src, dst, n),
        Err(e) => print_fs_error("cp", src, e),
    }
}

fn cmd_stat(path: &str) {
    match crate::fs::path::stat(path) {
        Ok(st) => {
            let kind = match st.kind {
                crate::fs::path::Kind::File => "file",
                crate::fs::path::Kind::Dir => "dir ",
                crate::fs::path::Kind::Device => "dev ",
            };
            crate::printk!(
                "{}  {}  {} B  mode {:o}  uid {} gid {}\n",
                kind,
                path,
                st.size,
                st.mode,
                st.uid,
                st.gid
            );
        }
        Err(e) => print_fs_error("stat", path, e),
    }
}

fn cmd_preempt() {
    use crate::arch::x86_64::io::hlt;
    use crate::mm::{pmm, vmm};

    // `jmp $` — задача никогда не отдаёт управление добровольно, только по таймеру.
    const SPIN: [u8; 2] = [0xEB, 0xFE];

    let mut pids = [0u32; 2];
    for slot in 0..2 {
        let Some((pml4, entry, rsp)) = make_user_image(&SPIN) else {
            crate::printk!("preempt: out of memory\n");
            return;
        };
        match sched::spawn_user("spin", pml4, entry, rsp, 0, 0) {
            Some(pid) => pids[slot] = pid,
            None => {
                vmm::destroy_user_pml4(pml4);
                crate::printk!("preempt: scheduler full\n");
                return;
            }
        }
    }

    crate::printk!(
        "preempt: PIDs {} and {} spin without yielding; waiting 60 ticks...\n",
        pids[0],
        pids[1]
    );
    let start = pit::jiffies();
    while pit::jiffies() - start < 60 {
        unsafe { hlt(); }
    }

    sched::ps_dump();
    let a = sched::ticks_of(pids[0]).unwrap_or(0);
    let b = sched::ticks_of(pids[1]).unwrap_or(0);
    let both = a > 0 && b > 0;
    crate::printk!(
        "preempt: ticks pid{}={} pid{}={} -> {}\n",
        pids[0],
        a,
        pids[1],
        b,
        if both {
            "PASS (timer preemption)"
        } else {
            "FAIL (one task was starved)"
        }
    );

    for pid in pids {
        sched::kill(pid);
    }
    sched::reap_dead();
    crate::printk!("preempt: stopped both tasks, resources reclaimed\n");
}

fn exec_cmd(line: &str) {
    let cmd = line.trim();
    if cmd.is_empty() {
        return;
    }
    if cmd == "help" {
        crate::printk!("commands: help, ls [path], cat <f>, write <f>, rm <f>, mkdir <dir>, chmod <octal> <f>, bench, netinfo, stackcheck, heapcheck, screendump, ping <a.b.c.d>, dns <name>, http <host> [path], run <elf> [args], install <src> /mnt/<dst>, cp <src> <dst>, stat <path>, mkfs [--force], mount, df, gfx, pci, blkread <sector>, blkwrite <sector> <text>, ring3test, preempt, ps, free, uptime, sysinfo, clear, reboot\n");
        crate::printk!("paths: plain names live in RamFS; /mnt/<name> lives on the persistent VirtIO disk\n");
    } else if cmd == "pci" {
        crate::drivers::pci::dump_devices();
    } else if let Some(args) = cmd.strip_prefix("blkread ") {
        cmd_block(args, false);
    } else if let Some(args) = cmd.strip_prefix("blkwrite ") {
        cmd_block(args, true);
    } else if let Some(name) = cmd.strip_prefix("run ") {
        cmd_run(name.trim());
    } else if let Some(args) = cmd.strip_prefix("http ") {
        cmd_http(args.trim());
    } else if let Some(arg) = cmd.strip_prefix("dns ") {
        cmd_dns(arg.trim());
    } else if let Some(arg) = cmd.strip_prefix("ping ") {
        cmd_ping(arg.trim());
    } else if cmd == "stackoverflow" {
        cmd_stackoverflow();
    } else if cmd == "stackcheck" {
        cmd_stackcheck();
    } else if cmd == "heapcheck" {
        cmd_heapcheck();
    } else if cmd == "screendump" {
        cmd_screendump();
    } else if cmd == "netinfo" {
        cmd_netinfo();
    } else if cmd == "bench" {
        cmd_bench();
    } else if let Some(args) = cmd.strip_prefix("chmod ") {
        cmd_chmod(args.trim());
    } else if let Some(path) = cmd.strip_prefix("mkdir ") {
        cmd_mkdir(path.trim());
    } else if cmd == "mkfs" {
        cmd_mkfs(false);
    } else if cmd == "mkfs --force" {
        cmd_mkfs(true);
    } else if cmd == "mount" {
        cmd_mount();
    } else if cmd == "df" {
        cmd_df();
    } else if cmd == "gfx" {
        match crate::drivers::fb::info() {
            Some(i) => crate::printk!(
                "fb {}x{} pitch={} bpp={} phys=0x{:x} size={} B\n",
                i.width,
                i.height,
                i.pitch,
                i.bpp,
                i.phys,
                i.size
            ),
            None => crate::printk!("gfx: text mode (no framebuffer active)\n"),
        }
    } else if let Some(args) = cmd.strip_prefix("install ") {
        cmd_install(args.trim());
    } else if let Some(args) = cmd.strip_prefix("cp ") {
        cmd_cp(args.trim());
    } else if let Some(path) = cmd.strip_prefix("stat ") {
        cmd_stat(path.trim());
    } else if cmd == "ls" {
        cmd_ls("");
    } else if let Some(path) = cmd.strip_prefix("ls ") {
        cmd_ls(path.trim());
    } else if let Some(path) = cmd.strip_prefix("cat ") {
        let path = path.trim();
        let mut buf = [0u8; 2048];
        match read_path(path, &mut buf) {
            Ok((n, _)) => {
                if let Ok(s) = core::str::from_utf8(&buf[..n]) {
                    crate::printk!("{}", s);
                    if !s.ends_with('\n') {
                        crate::printk!("\n");
                    }
                } else {
                    crate::printk!("cat: {}: not valid UTF-8 (binary file)\n", path);
                }
            }
            Err(e) => print_fs_error("cat", path, e),
        }
    } else if let Some(name) = cmd.strip_prefix("write ") {
        cmd_write(name.trim());
    } else if let Some(path) = cmd.strip_prefix("rm ") {
        let path = path.trim();
        match disk_path(path) {
            Some(inner) => match diskfs::remove(inner) {
                Ok(()) => crate::printk!("removed {}\n", path),
                Err(e) => print_fs_error("rm", path, e),
            },
            None => {
                if !ramfs::remove_file(path) {
                    crate::printk!("rm: {}: not found\n", path);
                }
            }
        }
    } else if cmd == "ps" {
        sched::ps_dump();
    } else if cmd == "free" {
        let mem = pmm::meminfo();
        let (h_used, h_free) = kmalloc::stats();
        crate::printk!(
            "PMM:  physical {} KB, managed {} KB (cap {} KB), free {} KB, used {} KB\n",
            mem.physical_kb,
            mem.managed_kb,
            mem.cap_kb,
            mem.free_kb,
            mem.managed_kb - mem.free_kb
        );
        crate::printk!("Heap: used {} B, free {} B\n", h_used, h_free);
    } else if cmd == "uptime" {
        let j = pit::jiffies();
        crate::printk!("{}.{:02}s ({} jiffies)\n", j / pit::HZ, (j % pit::HZ) * 100 / pit::HZ, j);
    } else if cmd == "syscall" {
        let msg = b"[syscall int 0x80] sys_write from task\n";
        let mut pid: u64 = 0;
        unsafe {
            core::arch::asm!(
                "int 0x80",
                in("rax") crate::abi::SYS_WRITE,
                in("rdi") 1u64,
                in("rsi") msg.as_ptr() as u64,
                in("rdx") msg.len() as u64,
                lateout("rax") _,
            );
            core::arch::asm!(
                "int 0x80",
                in("rax") crate::abi::SYS_GETPID,
                lateout("rax") pid,
            );
        }
        crate::printk!("[syscall int 0x80] sys_getpid() -> {}\n", pid);
    } else if cmd == "panic" {
        unsafe { core::arch::asm!("ud2"); }
    } else if cmd == "ring3test" {
        cmd_ring3test();
    } else if cmd == "preempt" {
        cmd_preempt();
    } else if cmd == "sysinfo" {
        crate::printk!(
            "generation={} hash=0x{:016x} host={} tick_hz={} heap_kb={} vga=({},{})\n",
            crate::sysconf::GENERATION_ID,
            crate::sysconf::CONFIG_HASH,
            crate::sysconf::HOSTNAME,
            crate::sysconf::TICK_HZ,
            crate::sysconf::HEAP_KB,
            crate::sysconf::VGA_FG,
            crate::sysconf::VGA_BG
        );
    } else if cmd == "clear" {
        vga::clear();
    } else if cmd == "reboot" {
        crate::printk!("rebooting via 8042...\n");
        unsafe { reboot_8042(); }
    } else {
        crate::printk!("sh: {}: unknown command\n", cmd);
    }
}

/// Точка входа PID 1: пользовательская оболочка в Ring 3, при неудаче — ядерная.
/// `exit` в ush завершает её и открывает ядерную оболочку для диагностики.
pub fn run_init() -> ! {
    // Рабочий стол — основной интерфейс, если так задано в system.toml.
    // Ctrl+Q в рабочем столе возвращает диагностическую оболочку.
    if crate::sysconf::DESKTOP_AUTOSTART {
        crate::pr_info!("init[1]: starting the desktop (Ring 3); Ctrl+Q gives the kernel shell");
        match crate::kernel::exec::spawn_program(&["utui.elf"]) {
            Ok(pid) => {
                let code = sched::wait_for_quiet(pid).unwrap_or(-1);
                sched::reap_dead();
                crate::printk!("init: desktop exited (code={}), kernel shell\n", code);
            }
            Err(e) => crate::printk!("init: cannot start utui.elf: {}; kernel shell\n", e),
        }
        return run_init_shell();
    }

    crate::pr_info!("init[1]: starting ush (Ring 3); 'exit' drops to the kernel shell");
    match crate::kernel::exec::spawn_program(&["ush.elf"]) {
        Ok(pid) => {
            let code = sched::wait_for_quiet(pid).unwrap_or(-1);
            sched::reap_dead();
            crate::printk!("init: ush exited (code={}), switching to the kernel shell\n", code);
        }
        Err(e) => crate::printk!("init: cannot start ush.elf: {}; using the kernel shell\n", e),
    }
    run_init_shell()
}

pub fn run_init_shell() -> ! {
    crate::pr_info!("init[1]: kernel shell (diagnostics): help for commands");
    let mut buf = [0u8; tty::LINE_MAX];
    let mut prompt_buf = [0u8; 32];
    let hb = crate::sysconf::HOSTNAME.as_bytes();
    let plen = hb.len().min(24);
    prompt_buf[..plen].copy_from_slice(&hb[..plen]);
    prompt_buf[plen] = b'>';
    prompt_buf[plen + 1] = b' ';
    let prompt = core::str::from_utf8(&prompt_buf[..plen + 2]).unwrap_or("os> ");
    loop {
        if let Some(line) = tty::read_line(prompt, &mut buf) {
            exec_cmd(line);
        }
    }
}
