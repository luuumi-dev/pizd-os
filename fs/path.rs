//! Разрешение путей: `/mnt[/...]` — постоянный диск, остальное — RamFS.
//!
//! Один модуль используется и оболочкой, и системными вызовами, чтобы поведение
//! путей не расходилось между ними.

use crate::fs::diskfs;
use crate::fs::mount::{self, FsId, MAX_PATH};
use crate::fs::ramfs::{self, FileKind};
use crate::fs::root;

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

/// Метаданные узла без чтения содержимого.
pub fn stat(path: &str) -> Result<(Kind, usize), &'static str> {
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => match diskfs::stat(rest)? {
            (diskfs::Kind::Dir, size) => Ok((Kind::Dir, size)),
            (_, size) => Ok((Kind::File, size)),
        },
        (FsId::Root, rest) => {
            if root::is_dir(rest) {
                return Ok((Kind::Dir, 0));
            }
            match root::to_ramfs(rest) {
                Some(name) => match ramfs::stat(name) {
                    Some((_, size)) => Ok((Kind::File, size)),
                    None => Err("not found"),
                },
                None => Err("not found"),
            }
        }
        (FsId::Dev, rest) => match root::device(rest) {
            Some(_) => Ok((Kind::Device, 0)),
            None if rest.is_empty() => Ok((Kind::Dir, 0)),
            None => Err("not found"),
        },
    }
}

/// Читает диапазон файла, не меняя позицию в файловой системе.
pub fn read_at(path: &str, offset: usize, out: &mut [u8]) -> Result<usize, &'static str> {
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

/// Разрешает путь через таблицу монтирований.
fn resolve<'a>(path: &str, buf: &'a mut [u8; MAX_PATH]) -> Result<(FsId, &'a str), &'static str> {
    mount::resolve(path, buf).ok_or("path too long")
}

pub fn read(path: &str, buf: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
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
