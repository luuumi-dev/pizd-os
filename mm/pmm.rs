use crate::kernel::sync::IrqSpinLock;
use core::sync::atomic::{AtomicUsize, Ordering};

pub const PAGE_SIZE: usize = 4096;
const MAX_MEM_MB: usize = crate::sysconf::PMM_MAX_MB;
const MAX_FRAMES: usize = (MAX_MEM_MB * 1024 * 1024) / PAGE_SIZE;
const BITMAP_WORDS: usize = MAX_FRAMES / 64;

struct PmmState {
    bitmap: [u64; BITMAP_WORDS],
    total_frames: usize,
    used_frames: usize,
}

impl PmmState {
    const fn new() -> Self {
        Self {
            bitmap: [u64::MAX; BITMAP_WORDS],
            total_frames: MAX_FRAMES,
            used_frames: MAX_FRAMES,
        }
    }

    fn mark_free(&mut self, frame: usize) {
        if frame >= MAX_FRAMES {
            return;
        }
        let w = frame / 64;
        let b = frame % 64;
        if (self.bitmap[w] & (1u64 << b)) != 0 {
            self.bitmap[w] &= !(1u64 << b);
            self.used_frames -= 1;
        }
    }

    fn mark_used(&mut self, frame: usize) {
        if frame >= MAX_FRAMES {
            return;
        }
        let w = frame / 64;
        let b = frame % 64;
        if (self.bitmap[w] & (1u64 << b)) == 0 {
            self.bitmap[w] |= 1u64 << b;
            self.used_frames += 1;
        }
    }
}

static PMM: IrqSpinLock<PmmState> = IrqSpinLock::new(PmmState::new());

/// Сколько физической памяти реально сообщил загрузчик (КиБ).
static PHYSICAL_KB: AtomicUsize = AtomicUsize::new(0);

#[repr(C, packed)]
struct MultibootInfo {
    flags: u32,
    mem_lower: u32,
    mem_upper: u32,
    boot_device: u32,
    cmdline: u32,
    mods_count: u32,
    mods_addr: u32,
    syms: [u32; 4],
    mmap_length: u32,
    mmap_addr: u32,
}

#[repr(C, packed)]
struct MmapEntry {
    size: u32,
    addr: u64,
    len: u64,
    typ: u32,
}

extern "C" {
    static _kernel_end: u8;
}

fn usable_frames(addr: u64, len: u64) -> core::ops::Range<usize> {
    let start = addr.saturating_add(PAGE_SIZE as u64 - 1) / PAGE_SIZE as u64;
    let end = addr.saturating_add(len) / PAGE_SIZE as u64;
    (start.min(MAX_FRAMES as u64) as usize)..(end.min(MAX_FRAMES as u64) as usize)
}

pub fn init(mb_info_addr: u64) {
    let mut pmm = PMM.lock();
    pmm.bitmap.fill(u64::MAX);
    pmm.total_frames = MAX_FRAMES;
    pmm.used_frames = MAX_FRAMES;

    let mut physical_kb = 0usize;
    unsafe {
        if mb_info_addr != 0 {
            let mb = &*(mb_info_addr as *const MultibootInfo);
            if (mb.flags & (1 << 6)) != 0 {
                let mut cur = mb.mmap_addr as u64;
                let end = cur + mb.mmap_length as u64;
                while cur < end {
                    let entry = &*(cur as *const MmapEntry);
                    if entry.typ == 1 {
                        physical_kb = physical_kb.saturating_add((entry.len / 1024) as usize);
                        // Only whole pages inside a usable region may be allocated.
                        for f in usable_frames(entry.addr, entry.len) {
                            pmm.mark_free(f);
                        }
                    }
                    cur += (entry.size + 4) as u64;
                }
            }
        }

        PHYSICAL_KB.store(physical_kb, Ordering::Relaxed);
        let kend = (&raw const _kernel_end) as usize;
        let reserved_frames = (kend + PAGE_SIZE - 1) / PAGE_SIZE;
        for f in 0..reserved_frames {
            pmm.mark_used(f);
        }
    }
}

pub fn alloc_frame() -> Option<u64> {
    let mut pmm = PMM.lock();
    for w in 0..BITMAP_WORDS {
        let word = pmm.bitmap[w];
        if word != u64::MAX {
            let bit = (!word).trailing_zeros() as usize;
            pmm.bitmap[w] |= 1u64 << bit;
            pmm.used_frames += 1;
            return Some(((w * 64 + bit) * PAGE_SIZE) as u64);
        }
    }
    None
}

pub fn alloc_contiguous(count: usize) -> Option<u64> {
    if count == 0 {
        return None;
    }
    let mut pmm = PMM.lock();
    let mut run = 0usize;
    let mut start = 0usize;
    for f in 0..MAX_FRAMES {
        let w = f / 64;
        let b = f % 64;
        if (pmm.bitmap[w] & (1u64 << b)) == 0 {
            if run == 0 {
                start = f;
            }
            run += 1;
            if run == count {
                for k in start..(start + count) {
                    pmm.mark_used(k);
                }
                return Some((start * PAGE_SIZE) as u64);
            }
        } else {
            run = 0;
        }
    }
    None
}

pub fn free_frame(addr: u64) {
    let mut pmm = PMM.lock();
    pmm.mark_free((addr as usize) / PAGE_SIZE);
}

/// Достоверная картина памяти: физическая, управляемая аллокатором, свободная.
pub struct MemInfo {
    /// Сколько памяти сообщил загрузчик.
    pub physical_kb: usize,
    /// Сколько страниц реально ведёт аллокатор (ограничено PMM_MAX_MB).
    pub managed_kb: usize,
    /// Свободные страницы.
    pub free_kb: usize,
    /// Предел аллокатора из system.toml.
    pub cap_kb: usize,
}

pub fn meminfo() -> MemInfo {
    let pmm = PMM.lock();
    MemInfo {
        physical_kb: PHYSICAL_KB.load(Ordering::Relaxed),
        // Управляемая память — то, что аллокатор реально может отдать:
        // не больше физической и не больше настроенного предела.
        managed_kb: ((pmm.total_frames * PAGE_SIZE) / 1024)
            .min(PHYSICAL_KB.load(Ordering::Relaxed)),
        free_kb: ((pmm.total_frames - pmm.used_frames) * PAGE_SIZE) / 1024,
        cap_kb: crate::sysconf::PMM_MAX_MB * 1024,
    }
}

pub fn stats() -> (usize, usize) {
    let pmm = PMM.lock();
    let total_kb = (pmm.total_frames * PAGE_SIZE) / 1024;
    let free_kb = ((pmm.total_frames - pmm.used_frames) * PAGE_SIZE) / 1024;
    (total_kb, free_kb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usable_regions_exclude_partial_pages_and_clip_to_capacity() {
        assert_eq!(usable_frames(1, 8191), 1..2);
        assert!(usable_frames(1, 4095).is_empty());
        assert_eq!(usable_frames(4096, 4096), 1..2);
        assert!(usable_frames(u64::MAX - 1, 10).is_empty());
        let cap = MAX_FRAMES as u64 * PAGE_SIZE as u64;
        assert_eq!(usable_frames(cap - 4096, 8192), MAX_FRAMES - 1..MAX_FRAMES);
    }
}
