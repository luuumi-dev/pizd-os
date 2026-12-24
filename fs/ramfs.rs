use crate::kernel::sync::IrqSpinLock;
use crate::mm::kmalloc::{kfree, kmalloc};

const MAX_FILES: usize = 32;
const MAX_NAME: usize = 32;
/// Верхний предел файла в RamFS: защищает кучу от разреженных записей.
const MAX_FILE_SIZE: usize = 256 * 1024;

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
    /// Выделенная ёмкость буфера; >= size.
    cap: usize,
    /// Данные лежат в .rodata ядра (include_bytes!), а не в куче.
    is_static: bool,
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
            cap: 0,
            is_static: false,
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
    if data.len() > MAX_FILE_SIZE {
        return false;
    }

    // Allocate outside RAMFS lock to respect lock ordering (RAMFS -> HEAP would violate if reversed;
    // allocating first avoids holding RAMFS across kmalloc).
    let cap = if data.is_empty() { 0 } else { (data.len() + 4095) & !4095 };
    let new_ptr = if cap == 0 {
        core::ptr::null_mut()
    } else {
        let p = kmalloc(cap);
        if p.is_null() {
            return false;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        }
        p
    };

    let mut old_ptr: *mut u8 = core::ptr::null_mut();
    let mut old_static = false;
    let ok = {
        let mut fs = RAMFS.lock();
        let slot = if let Some(idx) = fs.find_idx(name) {
            old_ptr = fs.files[idx].data;
            old_static = fs.files[idx].is_static;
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
            fs.files[s].cap = cap;
            fs.files[s].is_static = false;
            true
        } else {
            false
        }
    };

    if !ok && !new_ptr.is_null() {
        kfree(new_ptr);
    }
    if !old_ptr.is_null() && !old_static {
        kfree(old_ptr);
    }
    ok
}

/// Регистрирует файл, данные которого уже лежат в .rodata (include_bytes!).
/// Копии в куче нет, поэтому шрифты и другие крупные ресурсы не съедают heap.
pub fn write_static(name: &str, data: &'static [u8], kind: FileKind) -> bool {
    let nb = name.as_bytes();
    if nb.is_empty() || nb.len() > MAX_NAME {
        return false;
    }
    let mut old_ptr: *mut u8 = core::ptr::null_mut();
    let ok = {
        let mut fs = RAMFS.lock();
        let slot = match fs.find_idx(name) {
            Some(idx) => Some(idx),
            None => fs.files.iter().position(|f| !f.used),
        };
        let Some(s) = slot else {
            return false;
        };
        if fs.files[s].used && !fs.files[s].is_static {
            old_ptr = fs.files[s].data;
        }
        let f = &mut fs.files[s];
        f.used = true;
        f.name[..nb.len()].copy_from_slice(nb);
        f.name_len = nb.len();
        f.kind = kind;
        f.data = data.as_ptr() as *mut u8;
        f.size = data.len();
        f.cap = data.len();
        f.is_static = true;
        true
    };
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

/// Метаданные файла без копирования содержимого.
pub fn stat(name: &str) -> Option<(FileKind, usize)> {
    let fs = RAMFS.lock();
    let idx = fs.find_idx(name)?;
    Some((fs.files[idx].kind, fs.files[idx].size))
}

/// Читает диапазон файла. Возвращает число прочитанных байт.
pub fn read_at(name: &str, offset: usize, out: &mut [u8]) -> Result<usize, &'static str> {
    let fs = RAMFS.lock();
    let idx = fs.find_idx(name).ok_or("not found")?;
    let f = &fs.files[idx];
    if offset >= f.size || out.is_empty() {
        return Ok(0);
    }
    let n = (f.size - offset).min(out.len());
    unsafe {
        core::ptr::copy_nonoverlapping(f.data.add(offset), out.as_mut_ptr(), n);
    }
    Ok(n)
}

/// Пишет диапазон, при необходимости расширяя файл. Возвращает число записанных байт.
pub fn write_at(name: &str, offset: usize, data: &[u8]) -> Result<usize, &'static str> {
    if data.is_empty() {
        return Ok(0);
    }
    let nb = name.as_bytes();
    if nb.is_empty() || nb.len() > MAX_NAME {
        return Err("bad name");
    }
    let needed = offset
        .checked_add(data.len())
        .ok_or("invalid argument")?;
    if needed > MAX_FILE_SIZE {
        return Err("file too large for ramfs");
    }

    // Статические ресурсы (шрифты, объект хаба) только для чтения через
    // open+write; иначе запись ушла бы прямо в .rodata ядра.
    {
        let fs = RAMFS.lock();
        if let Some(idx) = fs.find_idx(name) {
            if fs.files[idx].is_static {
                return Err("read-only file");
            }
        }
    }

    // Проверяем, хватает ли ёмкости; при нехватке выделяем буфер вне блокировки,
    // чтобы не нарушать порядок RAMFS -> HEAP.
    let grow_to = {
        let fs = RAMFS.lock();
        match fs.find_idx(name) {
            Some(idx) => {
                let f = &fs.files[idx];
                if needed <= f.cap {
                    None
                } else {
                    Some(needed.next_multiple_of(4096))
                }
            }
            None => {
                if offset != 0 {
                    return Err("not found");
                }
                Some(needed.next_multiple_of(4096))
            }
        }
    };

    if let Some(cap) = grow_to {
        let new_ptr = kmalloc(cap);
        if new_ptr.is_null() {
            return Err("out of heap");
        }
        unsafe { core::ptr::write_bytes(new_ptr, 0, cap); }
        // Копируем старое содержимое и освобождаем прежний буфер.
        let mut old_ptr = core::ptr::null_mut();
        {
            let mut fs = RAMFS.lock();
            if let Some(idx) = fs.find_idx(name) {
                old_ptr = fs.files[idx].data;
                let old_size = fs.files[idx].size;
                if !old_ptr.is_null() {
                    unsafe { core::ptr::copy_nonoverlapping(old_ptr, new_ptr, old_size); }
                }
                fs.files[idx].data = new_ptr;
                fs.files[idx].cap = cap;
                fs.files[idx].is_static = false;
            } else {
                let slot = fs.files.iter().position(|f| !f.used);
                let Some(slot) = slot else {
                    kfree(new_ptr);
                    return Err("ramfs full");
                };
                fs.files[slot].used = true;
                fs.files[slot].name[..nb.len()].copy_from_slice(nb);
                fs.files[slot].name_len = nb.len();
                fs.files[slot].kind = FileKind::Text;
                fs.files[slot].data = new_ptr;
                fs.files[slot].size = 0;
                fs.files[slot].cap = cap;
            }
        }
        if !old_ptr.is_null() {
            kfree(old_ptr);
        }
    }

    let mut fs = RAMFS.lock();
    let idx = fs.find_idx(name).ok_or("not found")?;
    if fs.files[idx].is_static {
        return Err("read-only file");
    }
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), fs.files[idx].data.add(offset), data.len());
    }
    if needed > fs.files[idx].size {
        fs.files[idx].size = needed;
    }
    Ok(data.len())
}

pub fn remove_file(name: &str) -> bool {
    let old = {
        let mut fs = RAMFS.lock();
        if let Some(idx) = fs.find_idx(name) {
            let p = fs.files[idx].data;
            let is_static = fs.files[idx].is_static;
            fs.files[idx] = FileEntry::empty();
            Some((p, is_static))
        } else {
            None
        }
    };
    if let Some((p, is_static)) = old {
        // .rodata освобождать нельзя; kfree это и так отвергает, но лучше явно.
        if !p.is_null() && !is_static {
            kfree(p);
        }
        true
    } else {
        false
    }
}

/// Записывает имена файлов по одному в строке. Возвращает длину текста.
pub fn list_names(out: &mut [u8]) -> usize {
    let fs = RAMFS.lock();
    let mut n = 0usize;
    for f in fs.files.iter() {
        if !f.used {
            continue;
        }
        if n + f.name_len + 1 > out.len() {
            break;
        }
        out[n..n + f.name_len].copy_from_slice(&f.name[..f.name_len]);
        n += f.name_len;
        out[n] = b'\n';
        n += 1;
    }
    n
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
    write_file("uexec.elf", include_bytes!("../build/uexec.elf"), FileKind::Binary);
    write_file("ufork.elf", include_bytes!("../build/ufork.elf"), FileKind::Binary);
    write_file("usig.elf", include_bytes!("../build/usig.elf"), FileKind::Binary);
    write_file("uhttp.elf", include_bytes!("../build/uhttp.elf"), FileKind::Binary);
    write_file("ubrowse.elf", include_bytes!("../build/ubrowse.elf"), FileKind::Binary);
    write_file("utui.elf", include_bytes!("../build/utui.elf"), FileKind::Binary);
    write_file("ufd.elf", include_bytes!("../build/ufd.elf"), FileKind::Binary);
    write_file("uforkctx.elf", include_bytes!("../build/uforkctx.elf"), FileKind::Binary);
    write_file("upipe.elf", include_bytes!("../build/upipe.elf"), FileKind::Binary);
    write_file("upoll.elf", include_bytes!("../build/upoll.elf"), FileKind::Binary);
    write_file("ucrash.elf", include_bytes!("../build/ucrash.elf"), FileKind::Binary);
    write_file("ufb.elf", include_bytes!("../build/ufb.elf"), FileKind::Binary);
    write_file("usectest.elf", include_bytes!("../build/usectest.elf"), FileKind::Binary);

    // Шрифтовые атласы лежат в .rodata: копия в куче не нужна.
    write_static("mono13.fnt", include_bytes!("../build/fonts/mono13.fnt"), FileKind::Binary);
    write_static("mono16.fnt", include_bytes!("../build/fonts/mono16.fnt"), FileKind::Binary);
    write_static("sans18.fnt", include_bytes!("../build/fonts/sans18.fnt"), FileKind::Binary);
    write_static("sans22.fnt", include_bytes!("../build/fonts/sans22.fnt"), FileKind::Binary);
    write_static("sans30.fnt", include_bytes!("../build/fonts/sans30.fnt"), FileKind::Binary);
    write_static("display64.fnt", include_bytes!("../build/fonts/display64.fnt"), FileKind::Binary);
    write_static(
        "object600.bin",
        include_bytes!("../build/assets/object600.bin"),
        FileKind::Binary,
    );
}
