//! Синтетический корень системы: `/bin` (RamFS), `/dev` (устройства), `/mnt` (диск).
//!
//! RamFS плоская, поэтому каталог `/bin` — это представление её пространства имён,
//! а не настоящий каталог. Голое имя по-прежнему адресует RamFS напрямую, чтобы
//! существующие программы и тесты не ломались.

use crate::fs::ramfs;

pub const DEVICES: &[&str] = &["console", "null", "tty"];

/// Переводит путь корневой ФС в плоское имя RamFS.
pub fn to_ramfs(path: &str) -> Option<&str> {
    if path.is_empty() {
        return None;
    }
    if let Some(rest) = path.strip_prefix("bin/") {
        if rest.is_empty() || rest.contains('/') {
            return None;
        }
        return Some(rest);
    }
    if matches!(path, "bin" | "dev" | "mnt") {
        return None;
    }
    if path.starts_with("dev/") || path.starts_with("mnt/") {
        return None;
    }
    if path.contains('/') {
        return None;
    }
    Some(path)
}

/// Возвращает имя устройства, если оно существует. `name` — путь
/// относительно точки монтирования `/dev`, без префикса.
pub fn device(name: &str) -> Option<&str> {
    if name.is_empty() || name.contains('/') || !DEVICES.contains(&name) {
        return None;
    }
    Some(name)
}

/// Листинг каталога устройств.
pub fn list_devices(out: &mut [u8]) -> usize {
    write_lines(DEVICES, out)
}

pub fn is_dir(path: &str) -> bool {
    matches!(path, "" | "bin" | "dev" | "mnt")
}

fn write_lines(items: &[&str], out: &mut [u8]) -> usize {
    let mut n = 0usize;
    for item in items {
        let bytes = item.as_bytes();
        if n + bytes.len() + 1 > out.len() {
            break;
        }
        out[n..n + bytes.len()].copy_from_slice(bytes);
        n += bytes.len();
        out[n] = b'\n';
        n += 1;
    }
    n
}

/// Текстовый листинг: имена через '\n', каталоги с завершающим '/'.
pub fn list_text(path: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    match path {
        "" => Ok(write_lines(&["bin/", "dev/", "mnt/"], out)),
        "bin" => Ok(ramfs::list_names(out)),
        "mnt" => Err("mnt is served by the disk filesystem"),
        _ => Err("not a directory"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_maps_to_flat_ramfs_names() {
        assert_eq!(to_ramfs("bin/hello.elf"), Some("hello.elf"));
        assert_eq!(to_ramfs("hello.elf"), Some("hello.elf"));
        assert_eq!(to_ramfs("bin"), None);
        assert_eq!(to_ramfs("bin/"), None);
        assert_eq!(to_ramfs("bin/a/b"), None);
        assert_eq!(to_ramfs("dev/console"), None);
        assert_eq!(to_ramfs("mnt/note"), None);
        assert_eq!(to_ramfs("a/b"), None);
        assert_eq!(to_ramfs(""), None);
    }

    #[test]
    fn devices_are_a_fixed_set() {
        assert_eq!(device("console"), Some("console"));
        assert_eq!(device("null"), Some("null"));
        assert_eq!(device("sda"), None);
        assert_eq!(device(""), None);
        assert_eq!(device("a/b"), None);
    }

    #[test]
    fn root_listing_is_textual() {
        let mut buf = [0u8; 64];
        let n = list_text("", &mut buf).unwrap();
        assert_eq!(&buf[..n], b"bin/\ndev/\nmnt/\n");

        let n = list_devices(&mut buf);
        assert_eq!(&buf[..n], b"console\nnull\ntty\n");

        assert!(list_text("bin", &mut buf).is_ok());
        assert!(list_text("mnt", &mut buf).is_err());
        assert!(list_text("nope", &mut buf).is_err());
    }
}
