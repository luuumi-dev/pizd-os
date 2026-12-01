// Права доступа: mode-биты и проверка по uid/gid.
//
// Один файл включается ядром и хостовыми тестами, чтобы правила не разошлись.
// Модель простая и явная: владелец, группа, остальные; root (uid 0) обходит
// проверки. Никакой аутентификации здесь нет — это только проверка доступа.

pub const S_IRUSR: u16 = 0o400;
pub const S_IWUSR: u16 = 0o200;
pub const S_IXUSR: u16 = 0o100;
pub const S_IRGRP: u16 = 0o040;
pub const S_IWGRP: u16 = 0o020;
pub const S_IXGRP: u16 = 0o010;
pub const S_IROTH: u16 = 0o004;
pub const S_IWOTH: u16 = 0o002;
pub const S_IXOTH: u16 = 0o001;

pub const S_IFREG: u16 = 0o100000;
pub const S_IFDIR: u16 = 0o040000;
pub const S_IFCHR: u16 = 0o020000;

/// Что именно проверяем.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

fn bits_for(want: Access, owner: bool, group: bool) -> u16 {
    let (r, w, x) = if owner {
        (S_IRUSR, S_IWUSR, S_IXUSR)
    } else if group {
        (S_IRGRP, S_IWGRP, S_IXGRP)
    } else {
        (S_IROTH, S_IWOTH, S_IXOTH)
    };
    match want {
        Access::Read => r,
        Access::Write => w,
        Access::Execute => x,
    }
}

/// Проверяет доступ субъекта (uid, gid) к объекту (mode, owner, group).
pub fn allowed(
    mode: u16,
    owner: u16,
    group: u16,
    uid: u16,
    gid: u16,
    want: Access,
) -> bool {
    // root обходит проверки прав; это стандартное поведение, а не дыра.
    if uid == 0 {
        return true;
    }
    let owner_match = uid == owner;
    let group_match = gid == group;
    let bit = bits_for(want, owner_match, !owner_match && group_match);
    (mode & bit) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_bypasses_every_check() {
        assert!(allowed(0o000, 1000, 1000, 0, 0, Access::Read));
        assert!(allowed(0o000, 1000, 1000, 0, 0, Access::Write));
        assert!(allowed(0o000, 1000, 1000, 0, 0, Access::Execute));
    }

    #[test]
    fn owner_group_other_are_distinct() {
        // rw-r----- : владелец 1000, группа 100
        let mode = 0o640;
        assert!(allowed(mode, 1000, 100, 1000, 999, Access::Read));
        assert!(allowed(mode, 1000, 100, 1000, 999, Access::Write));
        assert!(!allowed(mode, 1000, 100, 1000, 999, Access::Execute));

        // Член группы читает, но не пишет.
        assert!(allowed(mode, 1000, 100, 2000, 100, Access::Read));
        assert!(!allowed(mode, 1000, 100, 2000, 100, Access::Write));

        // Посторонний не читает вообще.
        assert!(!allowed(mode, 1000, 100, 2000, 200, Access::Read));
    }

    #[test]
    fn owner_bits_win_over_group_membership() {
        // Владелец с mode 0600 читает даже если он ещё и в группе.
        let mode = 0o600;
        assert!(allowed(mode, 1000, 100, 1000, 100, Access::Read));
        assert!(!allowed(mode, 1000, 100, 2000, 100, Access::Read));
    }

    #[test]
    fn execute_bit_is_checked_separately() {
        assert!(allowed(0o755, 0, 0, 1000, 1000, Access::Execute));
        assert!(!allowed(0o644, 0, 0, 1000, 1000, Access::Execute));
    }
}
