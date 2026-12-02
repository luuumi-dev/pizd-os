use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::arch::x86_64::io::{cpuid, invlpg, rdmsr, read_cr3, wrmsr};
use crate::kernel::sync::IrqSpinLock;
use crate::mm::pmm;

pub const PAGE_PRESENT: u64 = 1 << 0;
pub const PAGE_WRITABLE: u64 = 1 << 1;
pub const PAGE_USER: u64 = 1 << 2;
pub const PAGE_HUGE: u64 = 1 << 7;
pub const PAGE_NO_EXECUTE: u64 = 1 << 63;
/// Программный бит (доступен для ОС, CPU его игнорирует): страница отображает
/// MMIO/устройство, а не кадр из PMM, поэтому освобождать её нельзя.
pub const PAGE_DEVICE: u64 = 1 << 9;
/// Не кэшировать (MMIO): биты PCD/PWT.
pub const PAGE_PCD: u64 = 1 << 3;
pub const PAGE_PWT: u64 = 1 << 4;

/// Окно ядра для стеков задач: отдельные виртуальные адреса, чтобы под стеком
/// оставалась реально несмонтированная защитная страница.
pub const KSTACK_WINDOW: u64 = 0xFFFF_8000_0000_0000;
const KSTACK_PML4_INDEX: usize = 256;

pub const USER_BASE: u64 = 0x4000_0000;
pub const USER_LIMIT: u64 = 0x0000_8000_0000_0000;

const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const IA32_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;

static NX_ENABLED: AtomicBool = AtomicBool::new(false);
static KERNEL_PML4: AtomicU64 = AtomicU64::new(0);
static VMM_LOCK: IrqSpinLock<()> = IrqSpinLock::new(());

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VmmError {
    OutOfMemory,
    UnalignedAddress,
    HugePageConflict,
    AlreadyMapped,
    /// Пользовательское отображение запрошено вне USER_BASE..USER_LIMIT либо под
    /// существующей таблицей без USER: повышать права готовых таблиц запрещено.
    NotUserRange,
}

#[repr(C, align(4096))]
pub struct PageTable {
    pub entries: [u64; 512],
}

#[inline]
pub fn pml4_index(virt: u64) -> usize {
    ((virt >> 39) & 0x1FF) as usize
}

#[inline]
pub fn pdpt_index(virt: u64) -> usize {
    ((virt >> 30) & 0x1FF) as usize
}

#[inline]
pub fn pd_index(virt: u64) -> usize {
    ((virt >> 21) & 0x1FF) as usize
}

#[inline]
pub fn pt_index(virt: u64) -> usize {
    ((virt >> 12) & 0x1FF) as usize
}

/// Abstracts physical-to-virtual translation for page-table frames.
/// In Stage 1, 0..1GiB is identity-mapped; in Stage 2 this becomes `phys + DIRECT_MAP_BASE`.
#[inline]
unsafe fn phys_to_table<'a>(phys: u64) -> &'a mut PageTable {
    &mut *(phys as *mut PageTable)
}

pub fn nx_supported() -> bool {
    NX_ENABLED.load(Ordering::Relaxed)
}

pub fn kernel_pml4() -> u64 {
    KERNEL_PML4.load(Ordering::Relaxed)
}

/// Готовит общее окно стеков в PML4 ядра. Все адресные пространства получают
/// эту запись целиком, поэтому отображения стеков видны везде.
fn init_kstack_window(kernel_pml4_phys: u64) -> bool {
    unsafe {
        let pml4 = phys_to_table(kernel_pml4_phys & ADDR_MASK);
        if (pml4.entries[KSTACK_PML4_INDEX] & PAGE_PRESENT) != 0 {
            return true;
        }
        let Some(pdpt) = pmm::alloc_frame() else {
            return false;
        };
        let table = phys_to_table(pdpt);
        table.entries.fill(0);
        pml4.entries[KSTACK_PML4_INDEX] =
            (pdpt & ADDR_MASK) | PAGE_PRESENT | PAGE_WRITABLE;
        true
    }
}

/// Отображает страницу в окне стеков ядра.
pub fn map_kernel_va(virt: u64, phys: u64) -> Result<(), VmmError> {
    if (virt & 0xFFF) != 0 || (phys & 0xFFF) != 0 {
        return Err(VmmError::UnalignedAddress);
    }
    if virt < KSTACK_WINDOW {
        return Err(VmmError::NotUserRange);
    }
    let _guard = VMM_LOCK.lock();
    unsafe {
        let pml4 = phys_to_table(kernel_pml4() & ADDR_MASK);
        let pdpt = get_or_alloc_table(&mut pml4.entries[KSTACK_PML4_INDEX], false)?;
        let pd = get_or_alloc_table(&mut pdpt.entries[pdpt_index(virt)], false)?;
        let pt = get_or_alloc_table(&mut pd.entries[pd_index(virt)], false)?;
        let pte = &mut pt.entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) != 0 {
            return Err(VmmError::AlreadyMapped);
        }
        *pte = (phys & ADDR_MASK) | PAGE_PRESENT | PAGE_WRITABLE | PAGE_NO_EXECUTE;
        if (read_cr3() & ADDR_MASK) == kernel_pml4() {
            invlpg(virt);
        }
    }
    Ok(())
}

/// Снимает отображение страницы окна стеков.
pub fn unmap_kernel_va(virt: u64) -> Option<u64> {
    if (virt & 0xFFF) != 0 || virt < KSTACK_WINDOW {
        return None;
    }
    let _guard = VMM_LOCK.lock();
    unsafe {
        let pml4 = phys_to_table(kernel_pml4() & ADDR_MASK);
        let e4 = pml4.entries[KSTACK_PML4_INDEX];
        if (e4 & PAGE_PRESENT) == 0 {
            return None;
        }
        let pdpt = phys_to_table(e4 & ADDR_MASK);
        let e3 = pdpt.entries[pdpt_index(virt)];
        if (e3 & PAGE_PRESENT) == 0 || (e3 & PAGE_HUGE) != 0 {
            return None;
        }
        let pd = phys_to_table(e3 & ADDR_MASK);
        let e2 = pd.entries[pd_index(virt)];
        if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_HUGE) != 0 {
            return None;
        }
        let pt = phys_to_table(e2 & ADDR_MASK);
        let pte = &mut pt.entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) == 0 {
            return None;
        }
        let phys = *pte & ADDR_MASK;
        *pte = 0;
        if (read_cr3() & ADDR_MASK) == kernel_pml4() {
            invlpg(virt);
        }
        Some(phys)
    }
}

pub fn init() {
    unsafe {
        KERNEL_PML4.store(read_cr3() & ADDR_MASK, Ordering::Relaxed);
        let (max_ext, _, _, _) = cpuid(0x8000_0000);
        if max_ext >= 0x8000_0001 {
            let (_, _, _, edx) = cpuid(0x8000_0001);
            if (edx & (1 << 20)) != 0 {
                let efer = rdmsr(IA32_EFER);
                wrmsr(IA32_EFER, efer | EFER_NXE);
                NX_ENABLED.store(true, Ordering::Relaxed);
            }
        }
    }
    assert!(!crate::sysconf::NX_ENFORCE || nx_supported(), "NX protection required by system.toml but unsupported by CPU");
    assert!(
        init_kstack_window(kernel_pml4()),
        "vmm: cannot create the kernel stack window"
    );
}

fn sanitize_flags(flags: u64) -> u64 {
    if !nx_supported() {
        flags & !PAGE_NO_EXECUTE
    } else {
        flags
    }
}

unsafe fn get_or_alloc_table(entry: &mut u64, user: bool) -> Result<&'static mut PageTable, VmmError> {
    if (*entry & PAGE_PRESENT) != 0 {
        if (*entry & PAGE_HUGE) != 0 {
            return Err(VmmError::HugePageConflict);
        }
        // Права существующей таблицы не повышаем: иначе map_page_in мог бы
        // включить USER на общей ядерной PDPT и открыть Ring 3 доступ к ядру.
        if user && (*entry & PAGE_USER) == 0 {
            return Err(VmmError::NotUserRange);
        }
        return Ok(phys_to_table(*entry & ADDR_MASK));
    }

    let frame = pmm::alloc_frame().ok_or(VmmError::OutOfMemory)?;
    let tbl = phys_to_table(frame);
    tbl.entries.fill(0);
    let mut new_entry = (frame & ADDR_MASK) | PAGE_PRESENT | PAGE_WRITABLE;
    if user {
        new_entry |= PAGE_USER;
    }
    *entry = new_entry;
    Ok(tbl)
}

pub fn map_page(virt: u64, phys: u64, flags: u64) -> Result<(), VmmError> {
    if (virt & 0xFFF) != 0 || (phys & 0xFFF) != 0 {
        return Err(VmmError::UnalignedAddress);
    }
    let _guard = VMM_LOCK.lock();
    let user = (flags & PAGE_USER) != 0;
    if user && (virt < USER_BASE || virt >= USER_LIMIT) {
        return Err(VmmError::NotUserRange);
    }
    let final_flags = sanitize_flags(flags) | PAGE_PRESENT;

    unsafe {
        let cr3 = read_cr3() & ADDR_MASK;
        let pml4 = phys_to_table(cr3);
        let pdpt = get_or_alloc_table(&mut pml4.entries[pml4_index(virt)], user)?;
        let pd = get_or_alloc_table(&mut pdpt.entries[pdpt_index(virt)], user)?;
        let pt = get_or_alloc_table(&mut pd.entries[pd_index(virt)], user)?;

        let pte = &mut pt.entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) != 0 {
            return Err(VmmError::AlreadyMapped);
        }
        *pte = (phys & ADDR_MASK) | final_flags;
        invlpg(virt);
    }
    Ok(())
}

/// Unmaps a 4 KiB page and invalidates its TLB entry.
/// Does NOT free the physical frame; returns `Some(phys)` so the caller owns frame lifetime.
pub fn unmap_page(virt: u64) -> Option<u64> {
    if (virt & 0xFFF) != 0 {
        return None;
    }
    let _guard = VMM_LOCK.lock();
    unsafe {
        let cr3 = read_cr3() & ADDR_MASK;
        let pml4 = phys_to_table(cr3);
        let e4 = pml4.entries[pml4_index(virt)];
        if (e4 & PAGE_PRESENT) == 0 {
            return None;
        }
        let pdpt = phys_to_table(e4 & ADDR_MASK);
        let e3 = pdpt.entries[pdpt_index(virt)];
        if (e3 & PAGE_PRESENT) == 0 || (e3 & PAGE_HUGE) != 0 {
            return None;
        }
        let pd = phys_to_table(e3 & ADDR_MASK);
        let e2 = pd.entries[pd_index(virt)];
        if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_HUGE) != 0 {
            return None;
        }
        let pt = phys_to_table(e2 & ADDR_MASK);
        let pte = &mut pt.entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) == 0 {
            return None;
        }
        let phys = *pte & ADDR_MASK;
        *pte = 0;
        invlpg(virt);
        Some(phys)
    }
}

pub fn translate(virt: u64) -> Option<u64> {
    let _guard = VMM_LOCK.lock();
    unsafe {
        let cr3 = read_cr3() & ADDR_MASK;
        let pml4 = phys_to_table(cr3);
        let e4 = pml4.entries[pml4_index(virt)];
        if (e4 & PAGE_PRESENT) == 0 {
            return None;
        }
        let pdpt = phys_to_table(e4 & ADDR_MASK);
        let e3 = pdpt.entries[pdpt_index(virt)];
        if (e3 & PAGE_PRESENT) == 0 {
            return None;
        }
        if (e3 & PAGE_HUGE) != 0 {
            return Some((e3 & 0x000F_FFFF_C000_0000) | (virt & 0x3FFF_FFFF));
        }
        let pd = phys_to_table(e3 & ADDR_MASK);
        let e2 = pd.entries[pd_index(virt)];
        if (e2 & PAGE_PRESENT) == 0 {
            return None;
        }
        if (e2 & PAGE_HUGE) != 0 {
            return Some((e2 & 0x000F_FFFF_FFE0_0000) | (virt & 0x001F_FFFF));
        }
        let pt = phys_to_table(e2 & ADDR_MASK);
        let e1 = pt.entries[pt_index(virt)];
        if (e1 & PAGE_PRESENT) == 0 {
            return None;
        }
        Some((e1 & ADDR_MASK) | (virt & 0xFFF))
    }
}

/// Allocates a private PML4 + PDPT[0] for a Ring 3 process.
/// Shares only the supervisor-only 0..1GiB kernel identity entry (USER=0).
pub fn create_user_pml4() -> Option<u64> {
    let _guard = VMM_LOCK.lock();
    let new_pml4_phys = pmm::alloc_frame()?;
    let new_pdpt_phys = match pmm::alloc_frame() {
        Some(f) => f,
        None => {
            pmm::free_frame(new_pml4_phys);
            return None;
        }
    };
    unsafe {
        let new_pml4 = phys_to_table(new_pml4_phys);
        new_pml4.entries.fill(0);
        let new_pdpt = phys_to_table(new_pdpt_phys);
        new_pdpt.entries.fill(0);

        let k_pml4 = phys_to_table(kernel_pml4());
        let k_pdpt_entry = k_pml4.entries[0];
        if (k_pdpt_entry & PAGE_PRESENT) != 0 {
            let k_pdpt = phys_to_table(k_pdpt_entry & ADDR_MASK);
            // Copy ONLY 0..1GiB kernel entry (USER=0) so Ring 3 cannot access 0..1GiB
            new_pdpt.entries[0] = k_pdpt.entries[0] & !PAGE_USER;
        }
        // PML4[0] needs USER=1 so CPU can walk PDPT[1..] for user pages at >= 1GiB;
        // kernel protection is enforced by PDPT[0] having USER=0.
        new_pml4.entries[0] = (new_pdpt_phys & ADDR_MASK) | PAGE_PRESENT | PAGE_WRITABLE | PAGE_USER;
        // Окно стеков ядра общее для всех адресных пространств.
        new_pml4.entries[KSTACK_PML4_INDEX] = k_pml4.entries[KSTACK_PML4_INDEX];
    }
    Some(new_pml4_phys)
}

/// Копирует пользовательское адресное пространство целиком (eager copy).
///
/// COW здесь нет намеренно: при 8 задачах экономия меньше мегабайта, а
/// refcount'ы на PTE и разбор COW-#PF дали бы больше отказов, чем пользы.
/// Общий остаётся только ядерный `PDPT[0]`.
pub fn clone_user_pml4(src_pml4: u64) -> Option<u64> {
    let _guard = VMM_LOCK.lock();
    unsafe {
        let new_pml4 = pmm::alloc_frame()?;
        let new_pdpt = match pmm::alloc_frame() {
            Some(f) => f,
            None => {
                pmm::free_frame(new_pml4);
                return None;
            }
        };
        let dst_pml4 = phys_to_table(new_pml4);
        dst_pml4.entries.fill(0);
        let dst_pdpt = phys_to_table(new_pdpt);
        dst_pdpt.entries.fill(0);

        let src = phys_to_table(src_pml4 & ADDR_MASK);
        // Окно стеков ядра общее, а не копия.
        dst_pml4.entries[KSTACK_PML4_INDEX] = src.entries[KSTACK_PML4_INDEX];
        let src_pdpt_entry = src.entries[0];
        if (src_pdpt_entry & PAGE_PRESENT) == 0 {
            pmm::free_frame(new_pdpt);
            pmm::free_frame(new_pml4);
            return None;
        }
        let src_pdpt = phys_to_table(src_pdpt_entry & ADDR_MASK);
        // Общая только запись ядра 0..1GiB.
        dst_pdpt.entries[0] = src_pdpt.entries[0] & !PAGE_USER;
        dst_pml4.entries[0] =
            (new_pdpt & ADDR_MASK) | PAGE_PRESENT | PAGE_WRITABLE | PAGE_USER;

        for i3 in 1..512 {
            let e3 = src_pdpt.entries[i3];
            if (e3 & PAGE_PRESENT) == 0 {
                continue;
            }
            if (e3 & PAGE_HUGE) != 0 {
                // 1 GiB пользовательские страницы не поддерживаются.
                destroy_user_pml4_locked(new_pml4);
                return None;
            }
            let Some(new_pd) = pmm::alloc_frame() else {
                destroy_user_pml4_locked(new_pml4);
                return None;
            };
            let dst_pd = phys_to_table(new_pd);
            dst_pd.entries.fill(0);
            dst_pdpt.entries[i3] = (new_pd & ADDR_MASK) | (e3 & 0xFFF);

            let src_pd = phys_to_table(e3 & ADDR_MASK);
            for i2 in 0..512 {
                let e2 = src_pd.entries[i2];
                if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_HUGE) != 0 {
                    continue;
                }
                let Some(new_pt) = pmm::alloc_frame() else {
                    destroy_user_pml4_locked(new_pml4);
                    return None;
                };
                let dst_pt = phys_to_table(new_pt);
                dst_pt.entries.fill(0);
                dst_pd.entries[i2] = (new_pt & ADDR_MASK) | (e2 & 0xFFF);

                let src_pt = phys_to_table(e2 & ADDR_MASK);
                for i1 in 0..512 {
                    let e1 = src_pt.entries[i1];
                    if (e1 & PAGE_PRESENT) == 0 {
                        continue;
                    }
                    // MMIO/device mappings никогда не копируются: физический
                    // адрес LFB может быть выше identity map, и fork не должен
                    // ни читать его как виртуальный, ни плодить копии.
                    if (e1 & PAGE_DEVICE) != 0 {
                        continue;
                    }
                    let Some(new_frame) = pmm::alloc_frame() else {
                        destroy_user_pml4_locked(new_pml4);
                        return None;
                    };
                    core::ptr::copy_nonoverlapping(
                        (e1 & ADDR_MASK) as *const u8,
                        new_frame as *mut u8,
                        4096,
                    );
                    // Флаги: младшие 12 бит плюс NX (бит 63).
                    dst_pt.entries[i1] =
                        (new_frame & ADDR_MASK) | (e1 & 0xFFF) | (e1 & PAGE_NO_EXECUTE);
                }
            }
        }
        Some(new_pml4)
    }
}

pub fn map_page_in(pml4_phys: u64, virt: u64, phys: u64, flags: u64) -> Result<(), VmmError> {
    if (virt & 0xFFF) != 0 || (phys & 0xFFF) != 0 {
        return Err(VmmError::UnalignedAddress);
    }
    let _guard = VMM_LOCK.lock();
    let user = (flags & PAGE_USER) != 0;
    if user && (virt < USER_BASE || virt >= USER_LIMIT) {
        return Err(VmmError::NotUserRange);
    }
    let final_flags = sanitize_flags(flags) | PAGE_PRESENT;
    unsafe {
        let pml4 = phys_to_table(pml4_phys & ADDR_MASK);
        let pdpt = get_or_alloc_table(&mut pml4.entries[pml4_index(virt)], user)?;
        let pd = get_or_alloc_table(&mut pdpt.entries[pdpt_index(virt)], user)?;
        let pt = get_or_alloc_table(&mut pd.entries[pd_index(virt)], user)?;
        let pte = &mut pt.entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) != 0 {
            return Err(VmmError::AlreadyMapped);
        }
        *pte = (phys & ADDR_MASK) | final_flags;
        if (read_cr3() & ADDR_MASK) == (pml4_phys & ADDR_MASK) {
            invlpg(virt);
        }
    }
    Ok(())
}

/// Снимает одно отображение в заданном PML4 без освобождения фрейма.
/// Нужен для отката частично выполненного `FB_MAP`.
pub fn unmap_page_in(pml4_phys: u64, virt: u64) -> Option<u64> {
    if (virt & 0xFFF) != 0 {
        return None;
    }
    let _guard = VMM_LOCK.lock();
    unsafe {
        let pml4 = phys_to_table(pml4_phys & ADDR_MASK);
        let e4 = pml4.entries[pml4_index(virt)];
        if (e4 & PAGE_PRESENT) == 0 {
            return None;
        }
        let pdpt = phys_to_table(e4 & ADDR_MASK);
        let e3 = pdpt.entries[pdpt_index(virt)];
        if (e3 & PAGE_PRESENT) == 0 || (e3 & PAGE_HUGE) != 0 {
            return None;
        }
        let pd = phys_to_table(e3 & ADDR_MASK);
        let e2 = pd.entries[pd_index(virt)];
        if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_HUGE) != 0 {
            return None;
        }
        let pt = phys_to_table(e2 & ADDR_MASK);
        let pte = &mut pt.entries[pt_index(virt)];
        if (*pte & PAGE_PRESENT) == 0 {
            return None;
        }
        let phys = *pte & ADDR_MASK;
        *pte = 0;
        if (read_cr3() & ADDR_MASK) == (pml4_phys & ADDR_MASK) {
            invlpg(virt);
        }
        Some(phys)
    }
}

pub fn is_user_range_mapped(pml4_phys: u64, ptr: u64, len: usize, need_write: bool) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = ptr.checked_add(len as u64) else {
        return false;
    };
    if ptr < USER_BASE || end > USER_LIMIT {
        return false;
    }
    let _guard = VMM_LOCK.lock();
    let mut page = ptr & !0xFFF;
    unsafe {
        let pml4 = phys_to_table(pml4_phys & ADDR_MASK);
        while page < end {
            let e4 = pml4.entries[pml4_index(page)];
            if (e4 & PAGE_PRESENT) == 0 || (e4 & PAGE_USER) == 0 || (need_write && (e4 & PAGE_WRITABLE) == 0) {
                return false;
            }
            let pdpt = phys_to_table(e4 & ADDR_MASK);
            let e3 = pdpt.entries[pdpt_index(page)];
            if (e3 & PAGE_PRESENT) == 0 || (e3 & PAGE_USER) == 0 || (e3 & PAGE_HUGE) != 0 || (need_write && (e3 & PAGE_WRITABLE) == 0) {
                return false;
            }
            let pd = phys_to_table(e3 & ADDR_MASK);
            let e2 = pd.entries[pd_index(page)];
            if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_USER) == 0 || (e2 & PAGE_HUGE) != 0 || (need_write && (e2 & PAGE_WRITABLE) == 0) {
                return false;
            }
            let pt = phys_to_table(e2 & ADDR_MASK);
            let e1 = pt.entries[pt_index(page)];
            if (e1 & PAGE_PRESENT) == 0 || (e1 & PAGE_USER) == 0 {
                return false;
            }
            if need_write && (e1 & PAGE_WRITABLE) == 0 {
                return false;
            }
            page += 4096;
        }
    }
    true
}

/// Frees all user-owned leaf frames and intermediate page tables (PT/PD/PDPT/PML4)
/// for a dead Ring 3 process, preserving the shared 0..1GiB kernel entry at PDPT[0].
pub fn destroy_user_pml4(pml4_phys: u64) {
    if pml4_phys == 0 || pml4_phys == kernel_pml4() {
        return;
    }
    let _guard = VMM_LOCK.lock();
    unsafe { destroy_user_pml4_locked(pml4_phys); }
}

/// Освобождает адресное пространство, уже удерживая VMM_LOCK. Нужен для отката
/// неудачного clone_user_pml4: иначе частично построенные таблицы утекают.
unsafe fn destroy_user_pml4_locked(pml4_phys: u64) {
    if (read_cr3() & ADDR_MASK) == (pml4_phys & ADDR_MASK) {
        return; // Never free active CR3
    }
    let pml4 = phys_to_table(pml4_phys & ADDR_MASK);
    for i4 in 0..512 {
        // Окно стеков ядра общее: освобождать его вместе с процессом нельзя.
        if i4 == KSTACK_PML4_INDEX {
            continue;
        }
        let e4 = pml4.entries[i4];
        if (e4 & PAGE_PRESENT) == 0 {
            continue;
        }
        let pdpt_phys = e4 & ADDR_MASK;
        let pdpt = phys_to_table(pdpt_phys);
        for i3 in 0..512 {
            // Skip PDPT[0] inside PML4[0]: it is the shared 0..1GiB kernel identity map
            if i4 == 0 && i3 == 0 {
                continue;
            }
            let e3 = pdpt.entries[i3];
            if (e3 & PAGE_PRESENT) == 0 || (e3 & PAGE_HUGE) != 0 {
                continue;
            }
            let pd_phys = e3 & ADDR_MASK;
            let pd = phys_to_table(pd_phys);
            for i2 in 0..512 {
                let e2 = pd.entries[i2];
                if (e2 & PAGE_PRESENT) == 0 || (e2 & PAGE_HUGE) != 0 {
                    continue;
                }
                let pt_phys = e2 & ADDR_MASK;
                let pt = phys_to_table(pt_phys);
                for i1 in 0..512 {
                    let e1 = pt.entries[i1];
                    // MMIO (framebuffer) не принадлежит PMM: освобождать нельзя.
                    if (e1 & PAGE_PRESENT) != 0
                        && (e1 & PAGE_USER) != 0
                        && (e1 & PAGE_DEVICE) == 0
                    {
                        pmm::free_frame(e1 & ADDR_MASK);
                    }
                }
                pmm::free_frame(pt_phys);
            }
            pmm::free_frame(pd_phys);
        }
        pmm::free_frame(pdpt_phys);
    }
    pmm::free_frame(pml4_phys & ADDR_MASK);
}
