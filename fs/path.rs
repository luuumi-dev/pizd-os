//! Разрешение путей: `/mnt[/...]` — постоянный диск, остальное — RamFS.
//!
//! Один модуль используется и оболочкой, и системными вызовами, чтобы поведение
//! путей не расходилось между ними.

use crate::fs::diskfs;
use crate::fs::mount::{self, FsId, MAX_PATH};
use crate::fs::ramfs::{self, FileKind};
use crate::fs::root;
use crate::kernel::sched;
use crate::perm::{self, Access};

/// Возвращает путь внутри RUSTFS для `/mnt` и `/mnt/...`.
pub fn disk_path(path: &str) -> Option<&str> {
    if path == "/mnt" || path == "/mnt/" {
        return Some("");
    }
    path.strip_prefix("/mnt/")
}

/// Тип узла в едином дереве.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Dir,
    Device,
}

/// Метаданные узла: тип, размер, права, владелец.
#[derive(Copy, Clone)]
pub struct Stat {
    pub kind: Kind,
    pub size: usize,
    pub mode: u16,
    pub uid: u16,
    pub gid: u16,
}

/// Метаданные узла без чтения содержимого.
pub fn stat(path: &str) -> Result<Stat, &'static str> {
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => {
            let (kind, size, mode, uid, gid) = diskfs::stat(rest)?;
            Ok(Stat {
                kind: if kind == diskfs::Kind::Dir { Kind::Dir } else { Kind::File },
                size,
                mode,
                uid,
                gid,
            })
        }
        (FsId::Root, rest) => {
            if root::is_dir(rest) {
                return Ok(Stat { kind: Kind::Dir, size: 0, mode: 0o755, uid: 0, gid: 0 });
            }
            match root::to_ramfs(rest) {
                Some(name) => match ramfs::stat(name) {
                    Some((_, size)) => Ok(Stat {
                        kind: Kind::File,
                        size,
                        mode: 0o755,
                        uid: 0,
                        gid: 0,
                    }),
                    None => Err("not found"),
                },
                None => Err("not found"),
            }
        }
        (FsId::Dev, rest) => match root::device(rest) {
            Some(_) => Ok(Stat { kind: Kind::Device, size: 0, mode: 0o666, uid: 0, gid: 0 }),
            None if rest.is_empty() => {
                Ok(Stat { kind: Kind::Dir, size: 0, mode: 0o755, uid: 0, gid: 0 })
            }
            None => Err("not found"),
        },
    }
}

/// Проверяет право прохода (Execute/Search) по всем родительским каталогам.
fn check_ancestors(path: &str) -> Result<(), &'static str> {
    let uid = sched::current_uid();
    let gid = sched::current_gid();
    let mut search_from = 0usize;
    while let Some(offset) = path[search_from..].find('/') {
        let cut = search_from + offset;
        let prefix = &path[..cut];
        if !prefix.is_empty() && prefix != "/" {
            let st = stat(prefix)?;
            if !perm::allowed(st.mode, st.uid, st.gid, uid, gid, Access::Execute) {
                return Err("permission denied");
            }
        }
        search_from = cut + 1;
    }
    Ok(())
}

/// Проверяет доступ текущего процесса к узлу.
pub fn check(path: &str, want: Access) -> Result<(), &'static str> {
    check_ancestors(path)?;
    let st = stat(path)?;
    if perm::allowed(st.mode, st.uid, st.gid, sched::current_uid(), sched::current_gid(), want) {
        Ok(())
    } else {
        Err("permission denied")
    }
}

/// Проверяет право записи в родительский каталог (для создания/удаления).
fn check_parent(path: &str) -> Result<(), &'static str> {
    let parent = match path.rfind('/') {
        Some(0) | None => "/",
        Some(idx) => &path[..idx],
    };
    // Запись в каталог без права поиска не даёт создать или удалить в нём файл:
    // нужны оба права. check() проверяет ещё и всех предков.
    check(parent, Access::Write)?;
    check(parent, Access::Execute)
}

/// Читает диапазон файла, не меняя позицию в файловой системе.
pub fn read_at(path: &str, offset: usize, out: &mut [u8]) -> Result<usize, &'static str> {
    check(path, Access::Read)?;
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::read_at(rest, offset, out),
        (FsId::Root, rest) => match root::to_ramfs(rest) {
            Some(name) => ramfs::read_at(name, offset, out),
            None => Err("is a directory"),
        },
        (FsId::Dev, rest) => match root::device(rest) {
            Some("null") => Ok(0),
            Some(_) => Err("device does not support buffered reads"),
            None if rest.is_empty() => Err("is a directory"),
            None => Err("no such device"),
        },
    }
}

/// Пишет диапазон файла.
pub fn write_at(path: &str, offset: usize, data: &[u8]) -> Result<usize, &'static str> {
    check(path, Access::Write)?;
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::write_at(rest, offset, data),
        (FsId::Root, rest) => match root::to_ramfs(rest) {
            Some(name) => ramfs::write_at(name, offset, data),
            None => Err("is a directory"),
        },
        (FsId::Dev, rest) => match root::device(rest) {
            Some("console") | Some("tty") => {
                if let Ok(text) = core::str::from_utf8(data) {
                    crate::printk!("{}", text);
                }
                Ok(data.len())
            }
            Some("null") => Ok(data.len()),
            _ => Err("no such device"),
        },
    }
}

/// Меняет права узла. RamFS и устройства только для чтения.
pub fn chmod(path: &str, mode: u16) -> Result<(), &'static str> {
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::chmod(rest, mode),
        _ => Err("read-only filesystem"),
    }
}

/// Разрешает путь через таблицу монтирований.
fn resolve<'a>(path: &str, buf: &'a mut [u8; MAX_PATH]) -> Result<(FsId, &'a str), &'static str> {
    mount::resolve(path, buf).ok_or("path too long")
}

pub fn read(path: &str, buf: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    check(path, Access::Read)?;
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::read_file(rest, buf),
        (FsId::Root, rest) => match root::to_ramfs(rest) {
            Some(name) => ramfs::read_into(name, buf),
            None => Err("is a directory"),
        },
        (FsId::Dev, rest) => match root::device(rest) {
            Some("null") => Ok((0, FileKind::Text)),
            Some(_) => Err("device does not support buffered reads"),
            None if rest.is_empty() => Err("is a directory"),
            None => Err("no such device"),
        },
    }
}

pub fn write(path: &str, data: &[u8], kind: FileKind) -> Result<(), &'static str> {
    // Существующий файл требует права записи, новый — права записи в каталог.
    match check(path, Access::Write) {
        Ok(()) => {}
        Err("not found") => check_parent(path)?,
        Err(e) => return Err(e),
    }
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::write_file(rest, data, kind),
        (FsId::Root, rest) => match root::to_ramfs(rest) {
            Some(name) => {
                if ramfs::write_file(name, data, kind) {
                    Ok(())
                } else {
                    Err("ramfs write failed")
                }
            }
            None => Err("is a directory"),
        },
        (FsId::Dev, rest) => match root::device(rest) {
            Some("console") | Some("tty") => {
                // Текстовые устройства принимают байты как есть.
                if let Ok(text) = core::str::from_utf8(data) {
                    crate::printk!("{}", text);
                }
                Ok(())
            }
            Some("null") => Ok(()),
            _ => Err("no such device"),
        },
    }
}

pub fn remove(path: &str) -> Result<(), &'static str> {
    check_parent(path)?;
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::remove(rest),
        (FsId::Root, rest) => match root::to_ramfs(rest) {
            Some(name) => {
                if ramfs::remove_file(name) {
                    Ok(())
                } else {
                    Err("not found")
                }
            }
            None => Err("is a directory"),
        },
        (FsId::Dev, _) => Err("cannot remove a device"),
    }
}

pub fn mkdir(path: &str) -> Result<(), &'static str> {
    check_parent(path)?;
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::mkdir(rest),
        (FsId::Root, _) => Err("mkdir is only supported under /mnt"),
        (FsId::Dev, _) => Err("cannot create a device"),
    }
}

#[cfg(test)]
mod tests {
    use super::disk_path;

    #[test]
    fn mount_paths_map_to_rustfs_paths() {
        assert_eq!(disk_path("/mnt"), Some(""));
        assert_eq!(disk_path("/mnt/"), Some(""));
        assert_eq!(disk_path("/mnt/note"), Some("note"));
        assert_eq!(disk_path("/mnt/docs/readme"), Some("docs/readme"));
        assert_eq!(disk_path("/etc/hostname"), None);
        assert_eq!(disk_path("note"), None);
        assert_eq!(disk_path("/mntx/note"), None);
    }
}
