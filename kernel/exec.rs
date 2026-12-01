//! Загрузка и запуск пользовательских программ из файловой системы.
//!
//! Общий путь для команды `run` ядерной оболочки и системного вызова SYS_SPAWN:
//! иначе они разошлись бы в обработке ошибок и в построении argv.

use crate::fs::ramfs::FileKind;
use crate::kernel::{elf, sched};
use crate::mm::{kmalloc, vmm};

/// Верхняя граница размера исполняемого файла, который мы грузим в память.
// Рабочий стол — самая большая программа (около 85 КиБ), поэтому буфер загрузки
// увеличен; RUSTFS по-прежнему хранит файлы до 64 КиБ, системные программы
// живут в RamFS.
pub const EXEC_MAX: usize = 131072;
/// Максимум аргументов, включая argv[0].
pub const MAX_ARGV: usize = 8;

/// Загружает ELF из файловой системы и создаёт процесс Ring 3.
/// `argv[0]` — путь к файлу; остальные элементы становятся аргументами программы.
/// Загружает программу в новое адресное пространство, не создавая процесс.
/// Используется и spawn, и execve (замена образа текущего процесса).
pub fn load_program(argv: &[&str]) -> Result<elf::LoadedElf, &'static str> {
    let Some(name) = argv.first() else {
        return Err("empty argv");
    };
    if argv.len() > MAX_ARGV {
        return Err("too many arguments");
    }

    // Даже root не запускает файл, у которого нет ни одного x-бита.
    let st = crate::fs::path::stat(name)?;
    if st.mode & 0o111 == 0 {
        return Err("permission denied");
    }
    crate::fs::path::check(name, crate::perm::Access::Execute)?;

    let buf = kmalloc::kmalloc(EXEC_MAX);
    if buf.is_null() {
        return Err("out of heap");
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, EXEC_MAX) };
    let loaded = match crate::fs::path::read(name, slice) {
        Ok((n, FileKind::Binary)) => elf::load_elf64(&slice[..n], argv),
        Ok(_) => {
            kmalloc::kfree(buf);
            return Err("not an executable");
        }
        Err(e) => {
            kmalloc::kfree(buf);
            return Err(e);
        }
    };
    kmalloc::kfree(buf);

    loaded.map_err(|_| "ELF load failed")
}

pub fn spawn_program(argv: &[&str]) -> Result<u32, &'static str> {
    let Some(name) = argv.first() else {
        return Err("empty argv");
    };
    let img = load_program(argv)?;
    let base = name.rsplit('/').next().unwrap_or(name);
    let label = base.strip_suffix(".elf").unwrap_or(base);
    match sched::spawn_user(
        label,
        img.pml4_phys,
        img.entry_rip,
        img.user_rsp,
        img.argc,
        img.argv,
    ) {
        Some(pid) => Ok(pid),
        None => {
            vmm::destroy_user_pml4(img.pml4_phys);
            Err("scheduler full")
        }
    }
}

/// Разбирает строку аргументов в `argv` фиксированного размера.
/// Возвращает количество элементов.
pub fn build_argv<'a>(name: &'a str, args: &'a str, argv: &mut [&'a str; MAX_ARGV]) -> usize {
    let mut argc = 1;
    argv[0] = name;
    for word in args.split_whitespace() {
        if argc == argv.len() {
            break;
        }
        argv[argc] = word;
        argc += 1;
    }
    argc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_building_is_bounded_and_ordered() {
        let mut argv = [""; MAX_ARGV];
        assert_eq!(build_argv("a.elf", "", &mut argv), 1);
        assert_eq!(argv[0], "a.elf");

        let mut argv = [""; MAX_ARGV];
        let n = build_argv("a.elf", "x y z", &mut argv);
        assert_eq!(n, 4);
        assert_eq!(&argv[..n], &["a.elf", "x", "y", "z"]);

        let mut argv = [""; MAX_ARGV];
        let n = build_argv("a.elf", "1 2 3 4 5 6 7 8 9", &mut argv);
        assert_eq!(n, MAX_ARGV);
    }
}
