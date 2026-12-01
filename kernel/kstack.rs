//! Стеки задач в отдельном окне ядра.
//!
//! Каждый стек живёт по своему виртуальному адресу, а страница под ним не
//! отображена. Переполнение вниз упирается в защитную страницу и даёт #PF,
//! а не тихую порчу соседних объектов кучи.

use crate::kernel::sync::IrqSpinLock;
use crate::mm::{pmm, vmm};

pub const SLOTS: usize = 16;
/// Шаг между слотами: защитная страница плюс стек.
const STRIDE: u64 = 0x10000;
const GUARD: u64 = 4096;
/// Страниц под стек: 8 × 4 КиБ = 32 КиБ.
pub const PAGES: usize = 8;
pub const SIZE: u64 = PAGES as u64 * 4096;

#[derive(Copy, Clone)]
struct Slot {
    used: bool,
    frames: [u64; PAGES],
}

struct Pool {
    slots: [Slot; SLOTS],
}

impl Pool {
    const fn new() -> Self {
        Self {
            slots: [
                Slot {
                    used: false,
                    frames: [0; PAGES],
                };
                SLOTS
            ],
        }
    }
}

static POOL: IrqSpinLock<Pool> = IrqSpinLock::new(Pool::new());

pub fn base_of(slot: usize) -> u64 {
    vmm::KSTACK_WINDOW + slot as u64 * STRIDE
}

/// Низшая отображённая страница стека: здесь стоит сторожевая метка.
pub fn canary_addr(slot: usize) -> u64 {
    base_of(slot) + GUARD
}

fn rollback(frames: &[u64], base: u64) {
    for (i, frame) in frames.iter().enumerate() {
        vmm::unmap_kernel_va(base + GUARD + i as u64 * 4096);
        pmm::free_frame(*frame);
    }
}

/// Выделяет стек. Возвращает (база виртуального окна, верх стека, слот).
pub fn alloc() -> Option<(u64, u64, usize)> {
    let mut pool = POOL.lock();
    let slot = pool.slots.iter().position(|s| !s.used)?;
    let base = base_of(slot);

    let mut frames = [0u64; PAGES];
    for i in 0..PAGES {
        let Some(frame) = pmm::alloc_frame() else {
            rollback(&frames[..i], base);
            return None;
        };
        frames[i] = frame;
        if vmm::map_kernel_va(base + GUARD + i as u64 * 4096, frame).is_err() {
            pmm::free_frame(frame);
            rollback(&frames[..i], base);
            return None;
        }
    }
    pool.slots[slot] = Slot {
        used: true,
        frames,
    };
    Some((base, base + GUARD + SIZE, slot))
}

pub fn free(slot: usize) {
    let frames = {
        let mut pool = POOL.lock();
        if slot >= SLOTS || !pool.slots[slot].used {
            return;
        }
        let frames = pool.slots[slot].frames;
        pool.slots[slot].used = false;
        frames
    };
    let base = base_of(slot);
    for (i, frame) in frames.iter().enumerate() {
        vmm::unmap_kernel_va(base + GUARD + i as u64 * 4096);
        pmm::free_frame(*frame);
    }
}
