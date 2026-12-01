//! Разрешение путей: `/mnt/<name>` — постоянный диск, остальное — RamFS.
//!
//! Один модуль используется и оболочкой, и системными вызовами, чтобы поведение
//! путей не расходилось между ними.

use crate::fs::diskfs;
use crate::fs::ramfs::{self, FileKind};

pub fn disk_name(path: &str) -> Option<&str> {
    path.strip_prefix("/mnt/")
        .filter(|n| !n.is_empty() && !n.contains('/'))
}

pub fn read(path: &str, buf: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    match disk_name(path) {
        Some(name) => diskfs::read_file(name, buf),
        None => ramfs::read_into(path, buf).ok_or("not found"),
    }
}

pub fn write(path: &str, data: &[u8], kind: FileKind) -> Result<(), &'static str> {
    match disk_name(path) {
        Some(name) => diskfs::write_file(name, data, kind),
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
    match disk_name(path) {
        Some(name) => diskfs::remove_file(name),
        None => {
            if ramfs::remove_file(path) {
                Ok(())
            } else {
                Err("not found")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::disk_name;

    #[test]
    fn mount_paths_resolve_only_to_flat_names() {
        assert_eq!(disk_name("/mnt/note"), Some("note"));
        assert_eq!(disk_name("/mnt/"), None);
        assert_eq!(disk_name("/mnt/a/b"), None);
        assert_eq!(disk_name("/etc/hostname"), None);
        assert_eq!(disk_name("note"), None);
    }
}
