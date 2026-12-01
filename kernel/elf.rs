use crate::mm::{pmm, vmm};

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

const USER_STACK_TOP: u64 = 0x4100_4000;
const USER_STACK_PAGES: u64 = 4; // 16 KiB
/// Максимум аргументов и суммарный объём строк argv, помещаемый на стек.
const MAX_ARGV: usize = 8;
const MAX_ARGV_BYTES: usize = 1024;

#[repr(C, packed)]
#[derive(Copy, Clone)]
struct Elf64Ehdr {
    e_ident: [u8; 16],
    e_type: u16,
    e_machine: u16,
    e_version: u32,
    e_entry: u64,
    e_phoff: u64,
    e_shoff: u64,
    e_flags: u32,
    e_ehsize: u16,
    e_phentsize: u16,
    e_phnum: u16,
    e_shentsize: u16,
    e_shnum: u16,
    e_shstrndx: u16,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
struct Elf64Phdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ElfError {
    TooSmall,
    BadMagic,
    UnsupportedFormat,
    BadSegment,
    OutOfMemory,
}

pub struct LoadedElf {
    pub pml4_phys: u64,
    pub entry_rip: u64,
    pub user_rsp: u64,
    pub argc: u64,
    /// Виртуальный адрес массива argv в новом адресном пространстве.
    pub argv: u64,
}

pub fn load_elf64(image: &[u8], argv: &[&str]) -> Result<LoadedElf, ElfError> {
    if image.len() < core::mem::size_of::<Elf64Ehdr>() {
        return Err(ElfError::TooSmall);
    }
    let ehdr = unsafe { core::ptr::read_unaligned(image.as_ptr() as *const Elf64Ehdr) };
    if ehdr.e_ident[0..4] != ELF_MAGIC {
        return Err(ElfError::BadMagic);
    }
    if ehdr.e_ident[4] != ELFCLASS64
        || ehdr.e_ident[5] != ELFDATA2LSB
        || ehdr.e_type != ET_EXEC
        || ehdr.e_machine != EM_X86_64
        || ehdr.e_ident[6] != 1
        || ehdr.e_version != 1
        || ehdr.e_ehsize as usize != core::mem::size_of::<Elf64Ehdr>()
    {
        return Err(ElfError::UnsupportedFormat);
    }
    if ehdr.e_entry < vmm::USER_BASE || ehdr.e_entry >= vmm::USER_LIMIT {
        return Err(ElfError::BadSegment);
    }

    let phoff = ehdr.e_phoff as usize;
    let phentsize = ehdr.e_phentsize as usize;
    let phnum = ehdr.e_phnum as usize;
    if phentsize < core::mem::size_of::<Elf64Phdr>()
        || phoff.checked_add(phentsize * phnum).map_or(true, |end| end > image.len())
    {
        return Err(ElfError::TooSmall);
    }

    // Reject invalid entry points before allocating any process resources.
    let mut executable_entry = false;
    for i in 0..phnum {
        let off = phoff + i * phentsize;
        let ph = unsafe { core::ptr::read_unaligned(image[off..].as_ptr() as *const Elf64Phdr) };
        if ph.p_type == PT_LOAD && (ph.p_flags & PF_X) != 0 {
            if let Some(end) = ph.p_vaddr.checked_add(ph.p_memsz) {
                executable_entry |= ehdr.e_entry >= ph.p_vaddr && ehdr.e_entry < end;
            }
        }
    }
    if !executable_entry {
        return Err(ElfError::BadSegment);
    }

    let pml4 = vmm::create_user_pml4().ok_or(ElfError::OutOfMemory)?;

    for i in 0..phnum {
        let off = phoff + i * phentsize;
        let ph = unsafe { core::ptr::read_unaligned(image[off..].as_ptr() as *const Elf64Phdr) };
        if ph.p_type != PT_LOAD || ph.p_memsz == 0 {
            continue;
        }
        if ph.p_filesz > ph.p_memsz {
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::BadSegment);
        }
        let Some(seg_end) = ph.p_vaddr.checked_add(ph.p_memsz) else {
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::BadSegment);
        };
        if ph.p_vaddr < vmm::USER_BASE || seg_end > vmm::USER_LIMIT || seg_end >= USER_STACK_TOP - USER_STACK_PAGES * 4096 {
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::BadSegment);
        }
        let file_end = (ph.p_offset as usize).checked_add(ph.p_filesz as usize);
        if file_end.map_or(true, |e| e > image.len()) {
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::TooSmall);
        }

        let mut flags = vmm::PAGE_USER;
        if (ph.p_flags & PF_W) != 0 {
            flags |= vmm::PAGE_WRITABLE;
        }
        if (ph.p_flags & PF_X) == 0 {
            flags |= vmm::PAGE_NO_EXECUTE;
        }

        let page_start = ph.p_vaddr & !0xFFF;
        let page_end = (seg_end + 0xFFF) & !0xFFF;
        let mut va = page_start;
        while va < page_end {
            let frame = match pmm::alloc_frame() {
                Some(f) => f,
                None => {
                    vmm::destroy_user_pml4(pml4);
                    return Err(ElfError::OutOfMemory);
                }
            };
            unsafe {
                core::ptr::write_bytes(frame as *mut u8, 0, 4096);
                let page_hi = va + 4096;
                let file_va_end = ph.p_vaddr + ph.p_filesz;
                let copy_lo = va.max(ph.p_vaddr);
                let copy_hi = page_hi.min(file_va_end);
                if copy_hi > copy_lo {
                    let dst_off = (copy_lo - va) as usize;
                    let src_off = (ph.p_offset + (copy_lo - ph.p_vaddr)) as usize;
                    let count = (copy_hi - copy_lo) as usize;
                    core::ptr::copy_nonoverlapping(
                        image[src_off..].as_ptr(),
                        (frame as *mut u8).add(dst_off),
                        count,
                    );
                }
            }
            if vmm::map_page_in(pml4, va, frame, flags).is_err() {
                pmm::free_frame(frame);
                vmm::destroy_user_pml4(pml4);
                return Err(ElfError::OutOfMemory);
            }
            va += 4096;
        }
    }

    // Map 16 KiB user stack (RW + NX)
    let stack_base = USER_STACK_TOP - USER_STACK_PAGES * 4096;
    let mut stack_frames = [0u64; USER_STACK_PAGES as usize];
    for p in 0..USER_STACK_PAGES {
        let va = USER_STACK_TOP - (USER_STACK_PAGES - p) * 4096;
        let frame = match pmm::alloc_frame() {
            Some(f) => f,
            None => {
                vmm::destroy_user_pml4(pml4);
                return Err(ElfError::OutOfMemory);
            }
        };
        stack_frames[p as usize] = frame;
        unsafe { core::ptr::write_bytes(frame as *mut u8, 0, 4096); }
        if vmm::map_page_in(
            pml4,
            va,
            frame,
            vmm::PAGE_USER | vmm::PAGE_WRITABLE | vmm::PAGE_NO_EXECUTE,
        )
        .is_err()
        {
            pmm::free_frame(frame);
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::OutOfMemory);
        }
    }

    if argv.len() > MAX_ARGV || argv.iter().map(|a| a.len() + 1).sum::<usize>() > MAX_ARGV_BYTES {
        vmm::destroy_user_pml4(pml4);
        return Err(ElfError::BadSegment);
    }

    // Строки argv кладутся в верх стека, ниже — массив указателей.
    let mut sp = USER_STACK_TOP;
    let mut arg_ptrs = [0u64; MAX_ARGV];
    for (i, arg) in argv.iter().enumerate().rev() {
        let bytes = arg.as_bytes();
        if bytes.contains(&0) {
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::BadSegment);
        }
        sp -= (bytes.len() + 1) as u64;
        if sp < stack_base + 64 {
            vmm::destroy_user_pml4(pml4);
            return Err(ElfError::BadSegment);
        }
        write_stack(&stack_frames, stack_base, sp, bytes);
        write_stack(&stack_frames, stack_base, sp + bytes.len() as u64, &[0]);
        arg_ptrs[i] = sp;
    }
    sp &= !0xF;
    sp -= 8 * (argv.len() + 1) as u64;
    if sp < stack_base + 16 {
        vmm::destroy_user_pml4(pml4);
        return Err(ElfError::BadSegment);
    }
    for i in 0..argv.len() {
        write_stack(
            &stack_frames,
            stack_base,
            sp + (i * 8) as u64,
            &arg_ptrs[i].to_le_bytes(),
        );
    }
    write_stack(
        &stack_frames,
        stack_base,
        sp + (argv.len() * 8) as u64,
        &[0u8; 8],
    );
    // Соглашение о вызове SysV: на входе в функцию rsp ≡ 8 (mod 16), потому что
    // call уже положил адрес возврата. Точка входа программы — обычная функция,
    // и кодогенератор опирается на это: `movaps` по смещению от rsp иначе даёт #GP.
    let user_rsp = (sp & !0xF) - 8;
    if user_rsp < stack_base + 16 {
        vmm::destroy_user_pml4(pml4);
        return Err(ElfError::BadSegment);
    }

    Ok(LoadedElf {
        pml4_phys: pml4,
        entry_rip: ehdr.e_entry,
        user_rsp,
        argc: argv.len() as u64,
        argv: sp,
    })
}

/// Копирует байты по виртуальному адресу стека через identity-mapped физические
/// страницы: ядро не зависит от того, активно ли адресное пространство процесса.
fn write_stack(frames: &[u64], base: u64, va: u64, bytes: &[u8]) {
    let mut off = 0usize;
    while off < bytes.len() {
        let cur = va + off as u64;
        let page = ((cur - base) / 4096) as usize;
        let page_off = ((cur - base) % 4096) as usize;
        let n = (4096 - page_off).min(bytes.len() - off);
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes[off..].as_ptr(),
                (frames[page] as *mut u8).add(page_off),
                n,
            );
        }
        off += n;
    }
}
