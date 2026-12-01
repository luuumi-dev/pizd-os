use crate::kernel::sync::IrqSpinLock;
use crate::mm::kmalloc::{kfree, kmalloc};

const MAX_FILES: usize = 32;
const MAX_NAME: usize = 32;

#[derive(Copy, Clone, PartialEq, Debug)]
pub enum FileKind {
    Text,
    Binary,
}

#[derive(Copy, Clone)]
struct FileEntry {
    used: bool,
    name: [u8; MAX_NAME],
    name_len: usize,
    kind: FileKind,
    data: *mut u8,
    size: usize,
}

unsafe impl Send for FileEntry {}

impl FileEntry {
    const fn empty() -> Self {
        Self {
            used: false,
            name: [0; MAX_NAME],
            name_len: 0,
            kind: FileKind::Text,
            data: core::ptr::null_mut(),
            size: 0,
        }
    }
}

struct RamFsState {
    files: [FileEntry; MAX_FILES],
}

impl RamFsState {
    const fn new() -> Self {
        Self {
            files: [FileEntry::empty(); MAX_FILES],
        }
    }

    fn find_idx(&self, name: &str) -> Option<usize> {
        let nb = name.as_bytes();
        for (i, f) in self.files.iter().enumerate() {
            if f.used && f.name_len == nb.len() && &f.name[..f.name_len] == nb {
                return Some(i);
            }
        }
        None
    }
}

static RAMFS: IrqSpinLock<RamFsState> = IrqSpinLock::new(RamFsState::new());

pub fn write_file(name: &str, data: &[u8], kind: FileKind) -> bool {
    let nb = name.as_bytes();
    if nb.is_empty() || nb.len() > MAX_NAME {
        return false;
    }

    // Allocate outside RAMFS lock to respect lock ordering (RAMFS -> HEAP would violate if reversed;
    // allocating first avoids holding RAMFS across kmalloc).
    let new_ptr = if data.is_empty() {
        core::ptr::null_mut()
    } else {
        let p = kmalloc(data.len());
        if p.is_null() {
            return false;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        }
        p
    };

    let mut old_ptr: *mut u8 = core::ptr::null_mut();
    let ok = {
        let mut fs = RAMFS.lock();
        let slot = if let Some(idx) = fs.find_idx(name) {
            old_ptr = fs.files[idx].data;
            Some(idx)
        } else {
            fs.files.iter().position(|f| !f.used)
        };

        if let Some(s) = slot {
            fs.files[s].used = true;
            fs.files[s].name[..nb.len()].copy_from_slice(nb);
            fs.files[s].name_len = nb.len();
            fs.files[s].kind = kind;
            fs.files[s].data = new_ptr;
            fs.files[s].size = data.len();
            true
        } else {
            false
        }
    };

    if !ok && !new_ptr.is_null() {
        kfree(new_ptr);
    }
    if !old_ptr.is_null() {
        kfree(old_ptr);
    }
    ok
}

/// Копирует файл целиком. Частичное чтение не допускается: усечённый ELF
/// выглядел бы как «ошибка загрузки», поэтому размер проверяется явно.
pub fn read_into(name: &str, out: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    let fs = RAMFS.lock();
    let idx = fs.find_idx(name).ok_or("not found")?;
    let f = &fs.files[idx];
    if f.size > out.len() {
        return Err("buffer too small for file");
    }
    if f.size > 0 && !f.data.is_null() {
        unsafe {
            core::ptr::copy_nonoverlapping(f.data, out.as_mut_ptr(), f.size);
        }
    }
    Ok((f.size, f.kind))
}

pub fn remove_file(name: &str) -> bool {
    let old_ptr = {
        let mut fs = RAMFS.lock();
        if let Some(idx) = fs.find_idx(name) {
            let p = fs.files[idx].data;
            fs.files[idx] = FileEntry::empty();
            Some(p)
        } else {
            None
        }
    };
    if let Some(p) = old_ptr {
        if !p.is_null() {
            kfree(p);
        }
        true
    } else {
        false
    }
}

pub fn list_files() {
    let fs = RAMFS.lock();
    crate::printk!("  TYPE  SIZE     NAME\n");
    for f in fs.files.iter() {
        if f.used {
            let k = match f.kind {
                FileKind::Text => "TEXT",
                FileKind::Binary => "BIN ",
            };
            if let Ok(n) = core::str::from_utf8(&f.name[..f.name_len]) {
                crate::printk!("  {}  {:>6}B  {}\n", k, f.size, n);
            }
        }
    }
}

pub fn seed() {
    write_file(
        "readme.txt",
        b"Temporary Stage-1/2 RamFS.\nCommands: ls, cat <f>, write <f>, rm <f>, run <elf>, ring3test, ps, free, sysinfo, reboot.\n",
        FileKind::Text,
    );
    write_file("hello.elf", include_bytes!("../build/hello.elf"), FileKind::Binary);
    write_file("ucat.elf", include_bytes!("../build/ucat.elf"), FileKind::Binary);
    write_file("uedit.elf", include_bytes!("../build/uedit.elf"), FileKind::Binary);
    write_file("ush.elf", include_bytes!("../build/ush.elf"), FileKind::Binary);
    write_file("spin.elf", include_bytes!("../build/spin.elf"), FileKind::Binary);
}
