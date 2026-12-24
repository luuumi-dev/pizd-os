//! Файловые дескрипторы и открытые файлы.
//!
//! Модель: таблица дескрипторов принадлежит процессу, а открытый файл
//! (смещение, флаги) — отдельная сущность со счётчиком ссылок. `dup` и будущий
//! `fork` делят одну запись, поэтому смещение у них общее.
//!
//! Ограничение: в открытом файле хранится нормализованный путь, а не
//! идентификатор узла. Переименования в системе нет, поэтому путь не устаревает;
//! когда появятся `rename`/`link`, здесь нужно будет хранить идентификатор.
//!
//! Блокировки: снимок записи берётся под замком и отпускается до обращения к
//! файловой системе. Порядок — SCHED → VFS → FS, обратного вызова нет.

use crate::fs::mount::{self, MAX_PATH};
use crate::fs::path::{self, Kind};
use crate::fs::ramfs::FileKind;
use crate::perm::{self, Access};
use crate::kernel::sync::IrqSpinLock;

pub const MAX_FD: usize = 32;
pub use crate::kernel::sched::MAX_TASKS;
const MAX_OFD: usize = 64;

pub use crate::abi::{O_APPEND, O_CREAT, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY};
pub use crate::abi::{SEEK_CUR, SEEK_END, SEEK_SET};

/// Размер структуры fstat: kind, mode, uid, gid (u32) + size, offset (u64).
pub const STAT_SIZE: usize = 32;

#[derive(Copy, Clone, PartialEq, Eq)]
enum Target {
    File,
    Console,
    Null,
    /// Сетевой сокет: номер во внутренней таблице.
    Socket(u8),
    /// Конец канала: номер канала и признак «на запись».
    Pipe { id: u8, write: bool },
}

#[derive(Copy, Clone)]
struct OpenFile {
    used: bool,
    refs: u16,
    target: Target,
    path: [u8; MAX_PATH],
    path_len: usize,
    offset: u64,
    flags: u32,
    size: usize,
    mode: u16,
    owner: u16,
    group: u16,
}

impl OpenFile {
    const fn empty() -> Self {
        Self {
            used: false,
            refs: 0,
            target: Target::File,
            path: [0; MAX_PATH],
            path_len: 0,
            offset: 0,
            flags: 0,
            size: 0,
            mode: 0,
            owner: 0,
            group: 0,
        }
    }

    fn path_str(&self) -> &str {
        core::str::from_utf8(&self.path[..self.path_len]).unwrap_or("")
    }
}

/// Снимок открытого файла, снятый под замком.
#[derive(Copy, Clone)]
struct Snapshot {
    ofd: usize,
    target: Target,
    path: [u8; MAX_PATH],
    path_len: usize,
    offset: u64,
    flags: u32,
    size: usize,
    mode: u16,
    owner: u16,
    group: u16,
}

impl Snapshot {
    fn path_str(&self) -> &str {
        core::str::from_utf8(&self.path[..self.path_len]).unwrap_or("")
    }
}

struct Tables {
    fds: [[u16; MAX_FD]; MAX_TASKS],
    ofds: [OpenFile; MAX_OFD],
}

impl Tables {
    const fn new() -> Self {
        Self {
            fds: [[u16::MAX; MAX_FD]; MAX_TASKS],
            ofds: [OpenFile::empty(); MAX_OFD],
        }
    }

    fn alloc_ofd(&mut self, file: OpenFile) -> Option<u16> {
        let idx = self.ofds.iter().position(|o| !o.used)?;
        self.ofds[idx] = file;
        self.ofds[idx].used = true;
        Some(idx as u16)
    }

    fn alloc_fd(&mut self, slot: usize, ofd: u16) -> Option<u32> {
        let idx = self.fds[slot].iter().position(|f| *f == u16::MAX)?;
        self.fds[slot][idx] = ofd;
        Some(idx as u32)
    }

    fn snapshot(&self, slot: usize, fd: u32) -> Option<Snapshot> {
        if slot >= MAX_TASKS || fd as usize >= MAX_FD {
            return None;
        }
        let ofd_idx = self.fds[slot][fd as usize];
        if ofd_idx == u16::MAX {
            return None;
        }
        let ofd = &self.ofds[ofd_idx as usize];
        if !ofd.used {
            return None;
        }
        Some(Snapshot {
            ofd: ofd_idx as usize,
            target: ofd.target,
            path: ofd.path,
            path_len: ofd.path_len,
            offset: ofd.offset,
            flags: ofd.flags,
            size: ofd.size,
            mode: ofd.mode,
            owner: ofd.owner,
            group: ofd.group,
        })
    }

    fn drop_ofd(&mut self, idx: usize) {
        if idx >= MAX_OFD || !self.ofds[idx].used {
            return;
        }
        self.ofds[idx].refs = self.ofds[idx].refs.saturating_sub(1);
        if self.ofds[idx].refs == 0 {
            match self.ofds[idx].target {
                Target::Socket(id) => crate::net::socket::close(id),
                Target::Pipe { id, write } => {
                    if write {
                        crate::kernel::pipe::close_writer(id);
                    } else {
                        crate::kernel::pipe::close_reader(id);
                    }
                }
                _ => {}
            }
            self.ofds[idx] = OpenFile::empty();
        }
    }
}

static VFS: IrqSpinLock<Tables> = IrqSpinLock::new(Tables::new());

/// Готовит таблицу дескрипторов для задачи: stdin/stdout/stderr — консоль.
/// Инициализирует fd-таблицу ребёнка stdio родителя (0/1/2), не наследуя
/// остальные дескрипторы. Если у родителя нет stdio (ядро), даёт консоль.
pub fn init_task_from(parent: usize, child: usize) {
    if parent >= MAX_TASKS || child >= MAX_TASKS {
        return;
    }
    let mut t = VFS.lock();
    t.fds[child] = [u16::MAX; MAX_FD];
    let mut copied = false;
    for fd in 0..3 {
        let ofd = t.fds[parent][fd];
        if ofd != u16::MAX {
            t.fds[child][fd] = ofd;
            if let Some(e) = t.ofds.get_mut(ofd as usize) {
                e.refs += 1;
            }
            copied = true;
        }
    }
    if !copied {
        drop(t);
        init_task(child);
    }
}

/// Копирует дескриптор `old_fd` родителя в `new_fd` ребёнка (refcount++).
pub fn copy_fd(
    parent: usize,
    child: usize,
    old_fd: u32,
    new_fd: u32,
) -> Result<(), &'static str> {
    if parent >= MAX_TASKS || child >= MAX_TASKS || old_fd as usize >= MAX_FD || new_fd as usize >= MAX_FD {
        return Err("bad file descriptor");
    }
    let mut t = VFS.lock();
    let ofd = t.fds[parent][old_fd as usize];
    if ofd == u16::MAX {
        return Err("bad file descriptor");
    }
    let prev = t.fds[child][new_fd as usize];
    if prev != u16::MAX {
        t.drop_ofd(prev as usize);
    }
    t.fds[child][new_fd as usize] = ofd;
    if let Some(e) = t.ofds.get_mut(ofd as usize) {
        e.refs += 1;
    }
    Ok(())
}

pub fn init_task(slot: usize) {
    if slot >= MAX_TASKS {
        return;
    }
    let mut t = VFS.lock();
    t.fds[slot] = [u16::MAX; MAX_FD];
    let console = OpenFile {
        used: true,
        refs: 3,
        target: Target::Console,
        path: [0; MAX_PATH],
        path_len: 0,
        offset: 0,
        flags: O_RDWR,
        size: 0,
        mode: 0o666,
        owner: 0,
        group: 0,
    };
    let mut console = console;
    let text = b"/dev/console";
    console.path[..text.len()].copy_from_slice(text);
    console.path_len = text.len();
    let Some(ofd) = t.alloc_ofd(console) else {
        return;
    };
    t.fds[slot][0] = ofd;
    t.fds[slot][1] = ofd;
    t.fds[slot][2] = ofd;
}

/// Копирует таблицу дескрипторов при fork: открытые файлы общие (refs++),
/// поэтому смещение у родителя и ребёнка одно и то же — как в POSIX.
pub fn fork_task(parent: usize, child: usize) {
    if parent >= MAX_TASKS || child >= MAX_TASKS {
        return;
    }
    let mut t = VFS.lock();
    t.fds[child] = t.fds[parent];
    for fd in 0..MAX_FD {
        let ofd = t.fds[child][fd];
        if ofd == u16::MAX {
            continue;
        }
        if let Some(o) = t.ofds.get_mut(ofd as usize) {
            if o.used {
                o.refs += 1;
            }
        }
    }
}

/// Закрывает все дескрипторы задачи при её завершении.
pub fn close_all(slot: usize) {
    if slot >= MAX_TASKS {
        return;
    }
    let mut t = VFS.lock();
    for fd in 0..MAX_FD {
        let ofd = t.fds[slot][fd];
        if ofd != u16::MAX {
            t.drop_ofd(ofd as usize);
            t.fds[slot][fd] = u16::MAX;
        }
    }
}

pub fn open(slot: usize, raw_path: &str, flags: u32) -> Result<u32, &'static str> {
    if slot >= MAX_TASKS {
        return Err("bad task");
    }
    let mut norm = [0u8; MAX_PATH];
    let Some(len) = mount::normalize(raw_path, &mut norm) else {
        return Err("path too long");
    };
    if len == 0 {
        return Err("is a directory");
    }
    let full = core::str::from_utf8(&norm[..len]).map_err(|_| "bad path")?;

    let stat = match path::stat(full) {
        Ok(s) => Some(s),
        Err("not found") => None,
        Err(e) => return Err(e),
    };
    let (kind, size, mode, owner, group) = match stat {
        Some(st) => (st.kind, st.size, st.mode, st.uid, st.gid),
        None => {
            if flags & O_CREAT == 0 {
                return Err("not found");
            }
            path::write(full, &[], FileKind::Text)?;
            let st = path::stat(full)?;
            (st.kind, st.size, st.mode, st.uid, st.gid)
        }
    };
    if kind == Kind::Dir {
        return Err("is a directory");
    }
    if flags & O_TRUNC != 0 && kind == Kind::File {
        path::write(full, &[], FileKind::Text)?;
    }

    // Проверка доступа по запрошенному режиму.
    let wants_write = flags & (O_WRONLY | O_RDWR) != 0;
    let wants_read = flags & (O_WRONLY | O_RDWR) != O_WRONLY;
    if kind != Kind::Dir {
        if wants_read {
            path::check(full, Access::Read)?;
        }
        if wants_write {
            path::check(full, Access::Write)?;
        }
    }

    let target = match full {
        "/dev/console" | "/dev/tty" => Target::Console,
        "/dev/null" => Target::Null,
        _ => Target::File,
    };
    let size = if target == Target::File && flags & O_TRUNC != 0 {
        0
    } else {
        size
    };

    let mut file = OpenFile {
        used: true,
        refs: 1,
        target,
        path: [0; MAX_PATH],
        path_len: len,
        offset: if flags & O_APPEND != 0 { size as u64 } else { 0 },
        flags,
        size,
        mode,
        owner,
        group,
    };
    file.path[..len].copy_from_slice(&norm[..len]);

    let mut t = VFS.lock();
    let Some(ofd) = t.alloc_ofd(file) else {
        return Err("too many open files");
    };
    match t.alloc_fd(slot, ofd) {
        Some(fd) => Ok(fd),
        None => {
            t.drop_ofd(ofd as usize);
            Err("too many open files")
        }
    }
}

/// Заводит дескриптор конца канала.
pub fn open_pipe(slot: usize, id: u8, write: bool) -> Result<u32, &'static str> {
    if slot >= MAX_TASKS {
        return Err("bad task");
    }
    let file = OpenFile {
        used: true,
        refs: 1,
        target: Target::Pipe { id, write },
        path: [0; MAX_PATH],
        path_len: 0,
        offset: 0,
        flags: if write { O_WRONLY } else { O_RDONLY },
        size: 0,
        mode: 0o600,
        owner: 0,
        group: 0,
    };
    let mut t = VFS.lock();
    let Some(ofd) = t.alloc_ofd(file) else {
        return Err("too many open files");
    };
    match t.alloc_fd(slot, ofd) {
        Some(fd) => Ok(fd),
        None => {
            t.drop_ofd(ofd as usize);
            Err("too many open files")
        }
    }
}

/// Копирует дескриптор `old` в `new`, закрывая прежний `new`.
pub fn dup2(slot: usize, old: u32, new: u32) -> Result<(), &'static str> {
    if slot >= MAX_TASKS || old as usize >= MAX_FD || new as usize >= MAX_FD {
        return Err("bad file descriptor");
    }
    let mut t = VFS.lock();
    let ofd = t.fds[slot][old as usize];
    if ofd == u16::MAX {
        return Err("bad file descriptor");
    }
    // dup2(fd, fd) — no-op, иначе refcount упадёт до нуля и дескриптор умрёт.
    if old == new {
        return Ok(());
    }
    let previous = t.fds[slot][new as usize];
    if previous != u16::MAX {
        t.drop_ofd(previous as usize);
    }
    t.fds[slot][new as usize] = ofd;
    if let Some(entry) = t.ofds.get_mut(ofd as usize) {
        entry.refs += 1;
    }
    Ok(())
}

/// Заводит дескриптор поверх уже созданного сокета.
pub fn open_socket(slot: usize, socket_id: u8) -> Result<u32, &'static str> {
    if slot >= MAX_TASKS {
        return Err("bad task");
    }
    let file = OpenFile {
        used: true,
        refs: 1,
        target: Target::Socket(socket_id),
        path: [0; MAX_PATH],
        path_len: 0,
        offset: 0,
        flags: O_RDWR,
        size: 0,
        mode: 0o666,
        owner: 0,
        group: 0,
    };
    let mut t = VFS.lock();
    let Some(ofd) = t.alloc_ofd(file) else {
        return Err("too many open files");
    };
    match t.alloc_fd(slot, ofd) {
        Some(fd) => Ok(fd),
        None => {
            t.drop_ofd(ofd as usize);
            Err("too many open files")
        }
    }
}

/// Номер канала для дескриптора чтения: `poll` работает с fd, а не с номером.
pub fn pipe_of(slot: usize, fd: u32) -> Option<u8> {
    let t = VFS.lock();
    match t.snapshot(slot, fd)?.target {
        Target::Pipe { id, write } => {
            if write {
                None
            } else {
                Some(id)
            }
        }
        _ => None,
    }
}

/// Номер сокета, если дескриптор ссылается на сокет.
pub fn socket_of(slot: usize, fd: u32) -> Option<u8> {
    let t = VFS.lock();
    match t.snapshot(slot, fd)?.target {
        Target::Socket(id) => Some(id),
        _ => None,
    }
}

pub fn close(slot: usize, fd: u32) -> Result<(), &'static str> {
    if slot >= MAX_TASKS || fd as usize >= MAX_FD {
        return Err("bad file descriptor");
    }
    let mut t = VFS.lock();
    let ofd = t.fds[slot][fd as usize];
    if ofd == u16::MAX {
        return Err("bad file descriptor");
    }
    t.fds[slot][fd as usize] = u16::MAX;
    t.drop_ofd(ofd as usize);
    Ok(())
}

/// Читает строку до '\n' (не включая его). Для канала — по байту, потому что
/// pipe возвращает столько байт, сколько уже пришло, а не целую строку.
/// Для консоли используется штатный редактор строки.
pub fn readline(slot: usize, fd: u32, out: &mut [u8]) -> Result<usize, &'static str> {
    if out.is_empty() {
        return Ok(0);
    }
    let snap = {
        let t = VFS.lock();
        t.snapshot(slot, fd).ok_or("bad file descriptor")?
    };
    match snap.target {
        Target::Console => {
            let mut line = [0u8; crate::drivers::tty::LINE_MAX];
            crate::kernel::sched::set_console_wait(true);
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = crate::drivers::tty::read_line("", &mut line);
            unsafe { crate::arch::x86_64::io::cli(); }
            crate::kernel::sched::set_console_wait(false);
            match res {
                Some(text) => {
                    let n = text.len().min(out.len());
                    out[..n].copy_from_slice(&text.as_bytes()[..n]);
                    Ok(n)
                }
                None => Err("interrupted"),
            }
        }
        Target::Pipe { id, write: is_write } => {
            if is_write {
                return Err("bad file descriptor");
            }
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = (|| -> Result<usize, &'static str> {
                let mut n = 0usize;
                while n < out.len() {
                    if crate::kernel::sched::signal_pending() {
                        return Err("interrupted");
                    }
                    let mut b = [0u8; 1];
                    let r = crate::kernel::pipe::read(id, &mut b)?;
                    if r == 0 {
                        // EOF отличается от пустой строки: оболочка должна
                        // завершиться, а не печатать приглашение вечно.
                        if n == 0 {
                            return Err("end of file");
                        }
                        break;
                    }
                    match b[0] {
                        b'\n' => {
                            // Перевод строки после Enter: иначе команда и её
                            // вывод склеиваются в терминале.
                            let _ = write(slot, 1, b"\n");
                            break;
                        }
                        b'\r' => continue,
                        0x03 => {
                            let _ = write(slot, 1, b"^C\n");
                            return Err("interrupted");
                        }
                        0x08 | 0x7F => {
                            if n > 0 {
                                n -= 1;
                                let _ = write(slot, 1, b"\x08 \x08");
                            }
                        }
                        c if (0x20..0x7F).contains(&c) => {
                            out[n] = c;
                            n += 1;
                            // Эхо в stdout: канал не имеет tty-эха, иначе
                            // ввод в терминале был бы невидимым.
                            let _ = write(slot, 1, &[c]);
                        }
                        _ => {}
                    }
                }
                Ok(n)
            })();
            unsafe { crate::arch::x86_64::io::cli(); }
            res
        }
        _ => read(slot, fd, out),
    }
}

pub fn read(slot: usize, fd: u32, out: &mut [u8]) -> Result<usize, &'static str> {
    let snap = {
        let t = VFS.lock();
        t.snapshot(slot, fd).ok_or("bad file descriptor")?
    };
    if snap.target == Target::File {
        // Режим самого дескриптора: O_WRONLY не даёт читать.
        if snap.flags & O_WRONLY != 0 {
            return Err("bad file descriptor");
        }
        if !perm::allowed(
            snap.mode,
            snap.owner,
            snap.group,
            crate::kernel::sched::current_uid(),
            crate::kernel::sched::current_gid(),
            Access::Read,
        ) {
            return Err("permission denied");
        }
    }
    match snap.target {
        Target::Null => Ok(0),
        Target::Pipe { id, write } => {
            if write {
                return Err("bad file descriptor");
            }
            // Канал блокируется через hlt: на время вызова нужны прерывания.
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = crate::kernel::pipe::read(id, out);
            unsafe { crate::arch::x86_64::io::cli(); }
            res
        }
        Target::Socket(id) => {
            // Сеть ждёт кадры через hlt: на время вызова нужны прерывания.
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = crate::net::socket::recv(id, out);
            unsafe { crate::arch::x86_64::io::cli(); }
            res
        }
        Target::Console => {
            // Блокирующее чтение: обработчик int 0x80 работает с IF=0.
            let mut line = [0u8; crate::drivers::tty::LINE_MAX];
            crate::kernel::sched::set_console_wait(true);
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = crate::drivers::tty::read_line("", &mut line);
            unsafe { crate::arch::x86_64::io::cli(); }
            crate::kernel::sched::set_console_wait(false);
            match res {
                Some(text) => {
                    let n = text.len().min(out.len());
                    out[..n].copy_from_slice(&text.as_bytes()[..n]);
                    Ok(n)
                }
                None => Err("interrupted"),
            }
        }
        Target::File => {
            let n = path::read_at(snap.path_str(), snap.offset as usize, out)?;
            let mut t = VFS.lock();
            if let Some(ofd) = t.ofds.get_mut(snap.ofd) {
                if ofd.used {
                    ofd.offset += n as u64;
                }
            }
            Ok(n)
        }
    }
}

pub fn write(slot: usize, fd: u32, data: &[u8]) -> Result<usize, &'static str> {
    let snap = {
        let t = VFS.lock();
        t.snapshot(slot, fd).ok_or("bad file descriptor")?
    };
    if snap.target == Target::File {
        // O_RDONLY не даёт писать, даже если файл доступен на запись.
        if snap.flags & (O_WRONLY | O_RDWR) == 0 {
            return Err("bad file descriptor");
        }
        if !perm::allowed(
            snap.mode,
            snap.owner,
            snap.group,
            crate::kernel::sched::current_uid(),
            crate::kernel::sched::current_gid(),
            Access::Write,
        ) {
            return Err("permission denied");
        }
    }
    match snap.target {
        Target::Null => Ok(data.len()),
        Target::Pipe { id, write } => {
            if !write {
                return Err("bad file descriptor");
            }
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = crate::kernel::pipe::write(id, data);
            unsafe { crate::arch::x86_64::io::cli(); }
            res
        }
        Target::Socket(id) => {
            unsafe { crate::arch::x86_64::io::sti(); }
            let res = crate::net::socket::send(id, data);
            unsafe { crate::arch::x86_64::io::cli(); }
            res
        }
        Target::Console => {
            if let Ok(text) = core::str::from_utf8(data) {
                crate::printk!("{}", text);
            }
            Ok(data.len())
        }
        Target::File => {
            let offset = if snap.flags & O_APPEND != 0 {
                snap.size as u64
            } else {
                snap.offset
            };
            let n = path::write_at(snap.path_str(), offset as usize, data)?;
            let mut t = VFS.lock();
            if let Some(ofd) = t.ofds.get_mut(snap.ofd) {
                if ofd.used {
                    ofd.offset = offset + n as u64;
                    if ofd.offset as usize > ofd.size {
                        ofd.size = ofd.offset as usize;
                    }
                }
            }
            Ok(n)
        }
    }
}

pub fn lseek(slot: usize, fd: u32, offset: i64, whence: u64) -> Result<u64, &'static str> {
    let mut t = VFS.lock();
    let snap = t.snapshot(slot, fd).ok_or("bad file descriptor")?;
    let base = match whence {
        SEEK_SET => 0i64,
        SEEK_CUR => snap.offset as i64,
        SEEK_END => snap.size as i64,
        _ => return Err("invalid argument"),
    };
    let next = base.checked_add(offset).ok_or("invalid argument")?;
    if next < 0 {
        return Err("invalid argument");
    }
    if let Some(ofd) = t.ofds.get_mut(snap.ofd) {
        ofd.offset = next as u64;
    }
    Ok(next as u64)
}

/// Записывает в буфер: kind u32, size u64, offset u64.
pub fn fstat(slot: usize, fd: u32, out: &mut [u8]) -> Result<usize, &'static str> {
    let snap = {
        let t = VFS.lock();
        t.snapshot(slot, fd).ok_or("bad file descriptor")?
    };
    if out.len() < STAT_SIZE {
        return Err("buffer too small for file");
    }
    let kind: u32 = match snap.target {
        Target::Console | Target::Null => 2,
        Target::Socket(_) => 3,
        Target::Pipe { .. } => 4,
        Target::File => 0,
    };
    out[..4].copy_from_slice(&kind.to_le_bytes());
    out[4..8].copy_from_slice(&(snap.mode as u32).to_le_bytes());
    out[8..12].copy_from_slice(&(snap.owner as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(snap.group as u32).to_le_bytes());
    out[16..24].copy_from_slice(&(snap.size as u64).to_le_bytes());
    out[24..32].copy_from_slice(&snap.offset.to_le_bytes());
    Ok(STAT_SIZE)
}
