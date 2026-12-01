use crate::kernel::sync::IrqSpinLock;

const HEAP_SIZE: usize = crate::sysconf::HEAP_KB * 1024;

const BLOCK_MAGIC: u32 = 0x4B42_4C4B; // "KBLK"

#[repr(C, align(16))]
struct Block {
    magic: u32,
    free: bool,
    size: usize,
    next: *mut Block,
}

#[repr(C, align(16))]
struct HeapState {
    mem: [u8; HEAP_SIZE],
    head: *mut Block,
}

unsafe impl Send for HeapState {}

impl HeapState {
    const fn new() -> Self {
        Self {
            mem: [0; HEAP_SIZE],
            head: core::ptr::null_mut(),
        }
    }
}

static HEAP: IrqSpinLock<HeapState> = IrqSpinLock::new(HeapState::new());

pub fn init() {
    let mut h = HEAP.lock();
    unsafe {
        let base = h.mem.as_mut_ptr() as *mut Block;
        (*base).magic = BLOCK_MAGIC;
        (*base).size = HEAP_SIZE - core::mem::size_of::<Block>();
        (*base).free = true;
        (*base).next = core::ptr::null_mut();
        h.head = base;
    }
}

pub fn kmalloc(req: usize) -> *mut u8 {
    if req == 0 {
        return core::ptr::null_mut();
    }
    let Some(size) = req.checked_add(15).map(|n| n & !15) else {
        return core::ptr::null_mut();
    };
    if size > HEAP_SIZE {
        return core::ptr::null_mut();
    }
    let h = HEAP.lock();
    unsafe {
        let mut cur = h.head;
        while !cur.is_null() {
            if (*cur).free && (*cur).size >= size {
                let hdr_sz = core::mem::size_of::<Block>();
                if (*cur).size >= size + hdr_sz + 16 {
                    let next_blk = (cur as *mut u8).add(hdr_sz + size) as *mut Block;
                    (*next_blk).magic = BLOCK_MAGIC;
                    (*next_blk).size = (*cur).size - size - hdr_sz;
                    (*next_blk).free = true;
                    (*next_blk).next = (*cur).next;
                    (*cur).size = size;
                    (*cur).next = next_blk;
                }
                (*cur).free = false;
                return (cur as *mut u8).add(hdr_sz);
            }
            cur = (*cur).next;
        }
    }
    core::ptr::null_mut()
}

pub fn kfree(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let h = HEAP.lock();
    let hdr_sz = core::mem::size_of::<Block>();
    let base = h.mem.as_ptr() as usize;
    let addr = ptr as usize;
    // Указатель вне кучи или на заголовок без метки не освобождаем: это ошибка
    // вызывающего, а не повод испортить список блоков.
    if addr < base + hdr_sz || addr >= base + HEAP_SIZE {
        return;
    }
    unsafe {
        let blk = ptr.sub(hdr_sz) as *mut Block;
        if (*blk).magic != BLOCK_MAGIC || (*blk).free {
            return;
        }
        (*blk).free = true;
        let mut cur = h.head;
        while !cur.is_null() && !(*cur).next.is_null() {
            let nxt = (*cur).next;
            if (*cur).free && (*nxt).free {
                (*cur).size += core::mem::size_of::<Block>() + (*nxt).size;
                (*cur).next = (*nxt).next;
            } else {
                cur = nxt;
            }
        }
    }
}

pub fn stats() -> (usize, usize) {
    let h = HEAP.lock();
    unsafe {
        let mut used = 0usize;
        let mut free = 0usize;
        let mut cur = h.head;
        while !cur.is_null() {
            if (*cur).free {
                free += (*cur).size;
            } else {
                used += (*cur).size;
            }
            cur = (*cur).next;
        }
        (used, free)
    }
}
