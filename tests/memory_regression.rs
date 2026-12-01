#![allow(dead_code)]
// Exercise the real allocator and ELF loader with host-safe hardware substitutes.
mod sysconf { pub const HEAP_KB: usize = 512; pub const NX_ENFORCE: bool = true; pub const PMM_MAX_MB: usize = 128; }
mod kernel { pub mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
} }
#[path = "../mm/kmalloc.rs"] mod heap;
mod mm {
    pub mod pmm {
        pub fn alloc_frame() -> Option<u64> { None }
        pub fn free_frame(_: u64) {}
    }
    pub mod vmm {
        pub const USER_BASE: u64 = 0x4000_0000;
        pub const USER_LIMIT: u64 = 0x0000_8000_0000_0000;
        pub const PAGE_USER: u64 = 4;
        pub const PAGE_WRITABLE: u64 = 2;
        pub const PAGE_NO_EXECUTE: u64 = 1 << 63;
        pub fn create_user_pml4() -> Option<u64> { None }
        pub fn destroy_user_pml4(_: u64) {}
        pub fn map_page_in(_: u64, _: u64, _: u64, _: u64) -> Result<(), ()> { Ok(()) }
    }
}
#[path = "../kernel/elf.rs"] mod elf;

#[test]
fn heap_alignment_overflow_and_coalescing() {
    heap::init();
    let before = heap::stats();
    let a = heap::kmalloc(1);
    let b = heap::kmalloc(17);
    assert!(!a.is_null() && !b.is_null());
    assert_eq!(a as usize % 16, 0);
    assert_eq!(b as usize % 16, 0);
    assert!(heap::kmalloc(usize::MAX).is_null());
    heap::kfree(a);
    heap::kfree(b);
    assert_eq!(heap::stats(), before);
}

fn elf_image(entry: u64, flags: u32) -> Vec<u8> {
    let mut image = vec![0u8; 121];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16..18].copy_from_slice(&2u16.to_le_bytes());
    image[18..20].copy_from_slice(&62u16.to_le_bytes());
    image[20..24].copy_from_slice(&1u32.to_le_bytes());
    image[24..32].copy_from_slice(&entry.to_le_bytes());
    image[32..40].copy_from_slice(&64u64.to_le_bytes());
    image[52..54].copy_from_slice(&64u16.to_le_bytes());
    image[54..56].copy_from_slice(&56u16.to_le_bytes());
    image[56..58].copy_from_slice(&1u16.to_le_bytes());
    image[64..68].copy_from_slice(&1u32.to_le_bytes());
    image[68..72].copy_from_slice(&flags.to_le_bytes());
    image[72..80].copy_from_slice(&120u64.to_le_bytes());
    image[80..88].copy_from_slice(&0x4000_1000u64.to_le_bytes());
    image[96..104].copy_from_slice(&1u64.to_le_bytes());
    image[104..112].copy_from_slice(&1u64.to_le_bytes());
    image[112..120].copy_from_slice(&1u64.to_le_bytes());
    image
}

#[test]
fn elf_rejects_unmapped_or_nonexecutable_entry_before_allocating() {
    for (entry, flags) in [(0x4000_2000, 5), (0x4000_1000, 4)] {
        assert!(matches!(elf::load_elf64(&elf_image(entry, flags), &[]), Err(elf::ElfError::BadSegment)));
    }
    assert!(matches!(elf::load_elf64(&elf_image(0x4000_1000, 5), &[]), Err(elf::ElfError::OutOfMemory)));
}

mod arch { pub mod x86_64 { pub mod io {
    pub fn cpuid(_: u32) -> (u32, u32, u32, u32) { (0, 0, 0, 0) }
    pub unsafe fn invlpg(_: u64) {}
    pub unsafe fn rdmsr(_: u32) -> u64 { 0 }
    pub unsafe fn read_cr3() -> u64 { 0 }
    pub unsafe fn wrmsr(_: u32, _: u64) {}
} } }
#[path = "../mm/vmm.rs"] mod real_vmm;
#[test]
fn user_buffer_checks_every_page_and_parent_permissions() {
    use real_vmm::*;
    let mut root = Box::new(PageTable { entries: [0; 512] });
    let mut pdpt = Box::new(PageTable { entries: [0; 512] });
    let mut pd = Box::new(PageTable { entries: [0; 512] });
    let mut pt = Box::new(PageTable { entries: [0; 512] });
    let flags = PAGE_PRESENT | PAGE_USER | PAGE_WRITABLE;
    let addr = USER_BASE;
    root.entries[0] = (&mut *pdpt as *mut PageTable as u64) | flags;
    pdpt.entries[1] = (&mut *pd as *mut PageTable as u64) | flags;
    pd.entries[0] = (&mut *pt as *mut PageTable as u64) | flags;
    pt.entries[0] = 0x2000 | flags;
    let cr3 = &mut *root as *mut PageTable as u64;
    assert!(is_user_range_mapped(cr3, addr, 4096, true));
    assert!(!is_user_range_mapped(cr3, addr, 4097, false));
    for level in 0..3 {
        let entry = match level { 0 => &mut root.entries[0], 1 => &mut pdpt.entries[1], _ => &mut pd.entries[0] };
        *entry &= !PAGE_WRITABLE;
        assert!(!is_user_range_mapped(cr3, addr, 1, true));
        assert!(is_user_range_mapped(cr3, addr, 1, false));
        *entry |= PAGE_WRITABLE;
    }
    assert!(!is_user_range_mapped(cr3, u64::MAX - 1, 4, false));
    assert!(!is_user_range_mapped(cr3, USER_LIMIT, 1, false));
    assert!(!is_user_range_mapped(cr3, 0x100000, 1, false));
}

#[path = "../mm/pmm.rs"] mod real_pmm;
