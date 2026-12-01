//! Разрешение путей: `/mnt[/...]` — постоянный диск, остальное — RamFS.
//!
//! Один модуль используется и оболочкой, и системными вызовами, чтобы поведение
//! путей не расходилось между ними.

use crate::fs::diskfs;
use crate::fs::ramfs::{self, FileKind};

/// Возвращает путь внутри RUSTFS для `/mnt` и `/mnt/...`.
pub fn disk_path(path: &str) -> Option<&str> {
    if path == "/mnt" || path == "/mnt/" {
        return Some("");
    }
    path.strip_prefix("/mnt/")
}

pub fn read(path: &str, buf: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    match disk_path(path) {
        Some(inner) => diskfs::read_file(inner, buf),
        None => ramfs::read_into(path, buf),
    }
}

pub fn write(path: &str, data: &[u8], kind: FileKind) -> Result<(), &'static str> {
    match disk_path(path) {
        Some(inner) => diskfs::write_file(inner, data, kind),
        None => {
            if ramfs::write_file(path, data, kind) {
                Ok(())
            } else {
                Err("ramfs write failed")
            }
        }
    }
}

pub fn remove(path: &str) -> Result<(), &'static str> {
    match disk_path(path) {
        Some(inner) => diskfs::remove(inner),
        None => {
            if ramfs::remove_file(path) {
                Ok(())
            } else {
                Err("not found")
            }
        }
    }
}

pub fn mkdir(path: &str) -> Result<(), &'static str> {
    match disk_path(path) {
        Some(inner) => diskfs::mkdir(inner),
        None => Err("mkdir is only supported under /mnt"),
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
