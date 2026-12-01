// Host-side unit tests for pure OS logic (VMM indexing/page-walk, heap coalescing).
// Run with: make test

const PAGE_PRESENT: u64 = 1 << 0;
const PAGE_WRITABLE: u64 = 1 << 1;
const PAGE_USER: u64 = 1 << 2;
const PAGE_HUGE: u64 = 1 << 7;
const PAGE_NO_EXECUTE: u64 = 1 << 63;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

fn pml4_index(virt: u64) -> usize { ((virt >> 39) & 0x1FF) as usize }
fn pdpt_index(virt: u64) -> usize { ((virt >> 30) & 0x1FF) as usize }
fn pd_index(virt: u64) -> usize { ((virt >> 21) & 0x1FF) as usize }
fn pt_index(virt: u64) -> usize { ((virt >> 12) & 0x1FF) as usize }

#[repr(C, align(4096))]
struct PageTable {
    entries: [u64; 512],
}

#[derive(Debug, PartialEq, Eq)]
enum VmmError {
    OutOfMemory,
    UnalignedAddress,
    HugePageConflict,
    AlreadyMapped,
}

struct MockVmm {
    tables: Vec<Box<PageTable>>,
    root: usize,
    nx_enabled: bool,
}

impl MockVmm {
    fn new(nx_enabled: bool) -> Self {
        let root_tbl = Box::new(PageTable { entries: [0; 512] });
        Self {
            tables: vec![root_tbl],
            root: 0,
            nx_enabled,
        }
    }

    fn alloc_table(&mut self) -> usize {
        let idx = self.tables.len();
        self.tables.push(Box::new(PageTable { entries: [0; 512] }));
        idx
    }

    fn get_or_alloc(&mut self, tbl_idx: usize, slot: usize, user: bool) -> Result<usize, VmmError> {
        let e = self.tables[tbl_idx].entries[slot];
        if (e & PAGE_PRESENT) != 0 {
            if (e & PAGE_HUGE) != 0 {
                return Err(VmmError::HugePageConflict);
            }
            if user && (e & PAGE_USER) == 0 {
                self.tables[tbl_idx].entries[slot] |= PAGE_USER;
            }
            return Ok(((e & ADDR_MASK) >> 12) as usize);
        }
        let child = self.alloc_table();
        let mut flags = PAGE_PRESENT | PAGE_WRITABLE;
        if user {
            flags |= PAGE_USER;
        }
        self.tables[tbl_idx].entries[slot] = ((child as u64) << 12) | flags;
        Ok(child)
    }

    fn map_page(&mut self, virt: u64, phys: u64, flags: u64) -> Result<(), VmmError> {
        if (virt & 0xFFF) != 0 || (phys & 0xFFF) != 0 {
            return Err(VmmError::UnalignedAddress);
        }
        let user = (flags & PAGE_USER) != 0;
        let final_flags = if self.nx_enabled { flags } else { flags & !PAGE_NO_EXECUTE } | PAGE_PRESENT;

        let pdpt = self.get_or_alloc(self.root, pml4_index(virt), user)?;
        let pd = self.get_or_alloc(pdpt, pdpt_index(virt), user)?;
        let pt = self.get_or_alloc(pd, pd_index(virt), user)?;
        let pte = &mut self.tables[pt].entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) != 0 {
            return Err(VmmError::AlreadyMapped);
        }
        *pte = (phys & ADDR_MASK) | final_flags;
        Ok(())
    }

    fn translate(&self, virt: u64) -> Option<u64> {
        let e4 = self.tables[self.root].entries[pml4_index(virt)];
        if (e4 & PAGE_PRESENT) == 0 { return None; }
        let pdpt = ((e4 & ADDR_MASK) >> 12) as usize;
        let e3 = self.tables[pdpt].entries[pdpt_index(virt)];
        if (e3 & PAGE_PRESENT) == 0 { return None; }
        if (e3 & PAGE_HUGE) != 0 {
            return Some((e3 & 0x000F_FFFF_C000_0000) | (virt & 0x3FFF_FFFF));
        }
        let pd = ((e3 & ADDR_MASK) >> 12) as usize;
        let e2 = self.tables[pd].entries[pd_index(virt)];
        if (e2 & PAGE_PRESENT) == 0 { return None; }
        if (e2 & PAGE_HUGE) != 0 {
            return Some((e2 & 0x000F_FFFF_FFE0_0000) | (virt & 0x001F_FFFF));
        }
        let pt = ((e2 & ADDR_MASK) >> 12) as usize;
        let e1 = self.tables[pt].entries[pt_index(virt)];
        if (e1 & PAGE_PRESENT) == 0 { return None; }
        Some((e1 & ADDR_MASK) | (virt & 0xFFF))
    }

    fn unmap_page(&mut self, virt: u64) -> Option<u64> {
        if (virt & 0xFFF) != 0 { return None; }
        let e4 = self.tables[self.root].entries[pml4_index(virt)];
        if (e4 & PAGE_PRESENT) == 0 { return None; }
        let pdpt = ((e4 & ADDR_MASK) >> 12) as usize;
        let e3 = self.tables[pdpt].entries[pdpt_index(virt)];
        if (e3 & PAGE_PRESENT) == 0 || (e3 & PAGE_HUGE) != 0 { return None; }
        let pd = ((e3 & ADDR_MASK) >> 12) as usize;
        let e2 = self.tables[pd].entries[pd_index(virt)];
        if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_HUGE) != 0 { return None; }
        let pt = ((e2 & ADDR_MASK) >> 12) as usize;
        let pte = &mut self.tables[pt].entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) == 0 { return None; }
        let phys = *pte & ADDR_MASK;
        *pte = 0;
        Some(phys)
    }
}

#[test]
fn test_vmm_indices() {
    let addr = 0xFFFF_8000_4020_1000u64;
    assert_eq!(pml4_index(addr), 256);
    assert_eq!(pdpt_index(addr), 1);
    assert_eq!(pd_index(addr), 1);
    assert_eq!(pt_index(addr), 1);
}

#[test]
fn test_vmm_map_translate_unmap() {
    let mut vmm = MockVmm::new(true);
    let virt = 0x4000_0000u64;
    let phys = 0x0012_3000u64;

    assert_eq!(vmm.map_page(virt + 1, phys, PAGE_WRITABLE), Err(VmmError::UnalignedAddress));
    assert_eq!(vmm.map_page(virt, phys, PAGE_WRITABLE | PAGE_NO_EXECUTE), Ok(()));
    assert_eq!(vmm.map_page(virt, phys, PAGE_WRITABLE), Err(VmmError::AlreadyMapped));
    assert_eq!(vmm.translate(virt + 0x42), Some(phys + 0x42));
    assert_eq!(vmm.unmap_page(virt), Some(phys));
    assert_eq!(vmm.translate(virt), None);
    assert_eq!(vmm.unmap_page(virt), None);
}

#[test]
fn test_vmm_nx_stripped_when_unsupported() {
    let mut vmm = MockVmm::new(false);
    vmm.map_page(0x4000_0000, 0x2000_0000, PAGE_WRITABLE | PAGE_NO_EXECUTE).unwrap();
    let e4 = vmm.tables[0].entries[0];
    let pdpt = ((e4 & ADDR_MASK) >> 12) as usize;
    let e3 = vmm.tables[pdpt].entries[1];
    let pd = ((e3 & ADDR_MASK) >> 12) as usize;
    let e2 = vmm.tables[pd].entries[0];
    let pt = ((e2 & ADDR_MASK) >> 12) as usize;
    let pte = vmm.tables[pt].entries[0];
    assert_eq!(pte & PAGE_NO_EXECUTE, 0);
}

#[test]
fn test_vmm_huge_page_conflict() {
    let mut vmm = MockVmm::new(true);
    let pdpt = vmm.get_or_alloc(0, 0, false).unwrap();
    let pd = vmm.get_or_alloc(pdpt, 0, false).unwrap();
    vmm.tables[pd].entries[0] = 0x0000_0000 | PAGE_PRESENT | PAGE_WRITABLE | PAGE_HUGE;
    assert_eq!(vmm.translate(0x0010_1234), Some(0x0010_1234));
    assert_eq!(vmm.map_page(0x0010_0000, 0x0050_0000, PAGE_WRITABLE), Err(VmmError::HugePageConflict));
}
