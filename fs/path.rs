//! Разрешение путей: `/mnt[/...]` — постоянный диск, остальное — RamFS.
//!
//! Один модуль используется и оболочкой, и системными вызовами, чтобы поведение
//! путей не расходилось между ними.

use crate::fs::diskfs;
use crate::fs::mount::{self, FsId, MAX_PATH};
use crate::fs::ramfs::{self, FileKind};

/// Возвращает путь внутри RUSTFS для `/mnt` и `/mnt/...`.
pub fn disk_path(path: &str) -> Option<&str> {
    if path == "/mnt" || path == "/mnt/" {
        return Some("");
    }
    path.strip_prefix("/mnt/")
}

/// Разрешает путь через таблицу монтирований.
fn resolve<'a>(path: &str, buf: &'a mut [u8; MAX_PATH]) -> Result<(FsId, &'a str), &'static str> {
    mount::resolve(path, buf).ok_or("path too long")
}

pub fn read(path: &str, buf: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::read_file(rest, buf),
        (FsId::Root, rest) => ramfs::read_into(rest, buf),
        (FsId::Dev, _) => Err("devices are not readable this way"),
    }
}

pub fn write(path: &str, data: &[u8], kind: FileKind) -> Result<(), &'static str> {
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::write_file(rest, data, kind),
        (FsId::Root, rest) => {
            if ramfs::write_file(rest, data, kind) {
                Ok(())
            } else {
                Err("ramfs write failed")
            }
        }
        (FsId::Dev, _) => Err("devices are not writable this way"),
    }
}

pub fn remove(path: &str) -> Result<(), &'static str> {
    let mut norm = [0u8; MAX_PATH];
    match resolve(path, &mut norm)? {
        (FsId::Disk, rest) => diskfs::remove(rest),
        (FsId::Root, rest) => {
            if ramfs::remove_file(rest) {
                Ok(())
            } else {
                Err("not found")
            }
        }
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
