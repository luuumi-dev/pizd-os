//! Точки монтирования и разрешение путей.
//!
//! Одно дерево: `/` (корень), `/mnt` (постоянный диск), `/dev` (устройства).
//! Резолвер нормализует путь по компонентам (`.`, `..`, повторные слэши) и
//! выбирает самое длинное совпавшее монтирование — поэтому `/mntx` не считается
//! частью `/mnt`.

pub const MAX_PATH: usize = 128;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum FsId {
    /// Корневая файловая система (RamFS с системными программами).
    Root,
    /// Постоянный диск RUSTFS.
    Disk,
    /// Устройства: консоль, null.
    Dev,
}

pub struct Mount {
    pub prefix: &'static str,
    pub fs: FsId,
}

pub const MOUNTS: &[Mount] = &[
    Mount { prefix: "/mnt", fs: FsId::Disk },
    Mount { prefix: "/dev", fs: FsId::Dev },
];

/// Нормализует путь в `out` и возвращает длину. Возвращает `None`, если путь
/// длиннее буфера.
pub fn normalize(path: &str, out: &mut [u8; MAX_PATH]) -> Option<usize> {
    let mut len = 0usize;
    for comp in path.split('/') {
        match comp {
            "" | "." => continue,
            ".." => {
                // Поднимаемся на компонент вверх, но не выше корня.
                while len > 0 && out[len - 1] != b'/' {
                    len -= 1;
                }
                if len > 0 {
                    len -= 1;
                }
            }
            _ => {
                let bytes = comp.as_bytes();
                if len + 1 + bytes.len() >= MAX_PATH {
                    return None;
                }
                out[len] = b'/';
                len += 1;
                out[len..len + bytes.len()].copy_from_slice(bytes);
                len += bytes.len();
            }
        }
    }
    Some(len)
}

/// Разрешает путь в (файловая система, путь внутри неё без ведущего слэша).
pub fn resolve<'a>(path: &str, out: &'a mut [u8; MAX_PATH]) -> Option<(FsId, &'a str)> {
    let len = normalize(path, out)?;
    let norm = core::str::from_utf8(&out[..len]).ok()?;

    let mut best: Option<(usize, FsId)> = None;
    for mount in MOUNTS {
        let matches = norm == mount.prefix
            || (norm.starts_with(mount.prefix)
                && norm.as_bytes().get(mount.prefix.len()) == Some(&b'/'));
        if matches && best.map_or(true, |(best_len, _)| mount.prefix.len() > best_len) {
            best = Some((mount.prefix.len(), mount.fs));
        }
    }

    Some(match best {
        Some((prefix_len, fs)) => {
            let rest = &norm[prefix_len..];
            (fs, rest.strip_prefix('/').unwrap_or(rest))
        }
        None => (FsId::Root, norm.strip_prefix('/').unwrap_or(norm)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(path: &str) -> (FsId, &'static str) {
        let mut buf = [0u8; MAX_PATH];
        // Возвращаем владеющую копию, чтобы тест не держал ссылку на buf.
        let (fs, rest) = resolve(path, &mut buf).unwrap();
        let leaked: &'static str = Box::leak(rest.to_string().into_boxed_str());
        (fs, leaked)
    }

    #[test]
    fn mount_boundaries_match_by_component() {
        assert_eq!(r("/mnt/note"), (FsId::Disk, "note"));
        assert_eq!(r("/mnt"), (FsId::Disk, ""));
        assert_eq!(r("/mnt/"), (FsId::Disk, ""));
        assert_eq!(r("/mnt/docs/readme"), (FsId::Disk, "docs/readme"));
        // /mntx не должен считаться точкой монтирования /mnt.
        assert_eq!(r("/mntx/note"), (FsId::Root, "mntx/note"));
        assert_eq!(r("/dev/console"), (FsId::Dev, "console"));
        assert_eq!(r("/dev"), (FsId::Dev, ""));
        assert_eq!(r("/bin/hello.elf"), (FsId::Root, "bin/hello.elf"));
        assert_eq!(r("note"), (FsId::Root, "note"));
        assert_eq!(r("/"), (FsId::Root, ""));
    }

    #[test]
    fn normalization_handles_dots_and_slashes() {
        assert_eq!(r("/a/./b"), (FsId::Root, "a/b"));
        assert_eq!(r("/a/../b"), (FsId::Root, "b"));
        assert_eq!(r("/a/b/../../c"), (FsId::Root, "c"));
        assert_eq!(r("/../.."), (FsId::Root, ""));
        assert_eq!(r("//a///b//"), (FsId::Root, "a/b"));
        assert_eq!(r("/mnt/../bin"), (FsId::Root, "bin"));
    }

    #[test]
    fn overlong_paths_are_rejected() {
        let mut buf = [0u8; MAX_PATH];
        let long = "x".repeat(MAX_PATH);
        assert!(normalize(&long, &mut buf).is_none());
    }
}
