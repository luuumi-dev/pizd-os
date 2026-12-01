use crate::arch::x86_64::io::{inb, outb};
use crate::drivers::pci;
use crate::kernel::sync::IrqSpinLock;
use crate::mm::pmm;
use core::arch::asm;
use core::sync::atomic::{fence, Ordering};

const VIRTIO_VENDOR: u16 = 0x1AF4;
const VIRTIO_BLK_LEGACY_DEV: u16 = 0x1001;

// Legacy VirtIO I/O register offsets
const REG_DEV_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDR: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0C;
const REG_QUEUE_SEL: u16 = 0x0E;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_STATUS: u16 = 0x12;
const REG_ISR: u16 = 0x13;
const REG_CAPACITY_LO: u16 = 0x14;
const REG_CAPACITY_HI: u16 = 0x18;

const STATUS_ACK: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FAILED: u8 = 128;
const FEATURE_RO: u32 = 1 << 5;
const FEATURE_FLUSH: u32 = 1 << 9;

const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;

#[repr(C)]
#[derive(Copy, Clone)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct VirtioBlkReq {
    req_type: u32,
    reserved: u32,
    sector: u64,
}

struct VirtioBlkState {
    initialized: bool,
    io_base: u16,
    q_size: u16,
    q_phys: u64,
    used_off: usize,
    req_phys: u64,
    data_phys: u64,
    status_phys: u64,
    last_used_idx: u16,
    capacity_sectors: u64,
    read_only: bool,
    flush_supported: bool,
}

impl VirtioBlkState {
    const fn new() -> Self {
        Self {
            initialized: false,
            io_base: 0,
            q_size: 0,
            q_phys: 0,
            used_off: 0,
            req_phys: 0,
            data_phys: 0,
            status_phys: 0,
            last_used_idx: 0,
            capacity_sectors: 0,
            read_only: false,
            flush_supported: false,
        }
    }
}

static BLK: IrqSpinLock<VirtioBlkState> = IrqSpinLock::new(VirtioBlkState::new());

#[inline]
unsafe fn inw(port: u16) -> u16 {
    let ret: u16;
    asm!("in ax, dx", out("ax") ret, in("dx") port, options(nomem, nostack, preserves_flags));
    ret
}

#[inline]
unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn inl(port: u16) -> u32 {
    let ret: u32;
    asm!("in eax, dx", out("eax") ret, in("dx") port, options(nomem, nostack, preserves_flags));
    ret
}

#[inline]
unsafe fn outl(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

fn queue_layout(q_size: u16) -> Option<(usize, usize)> {
    if q_size < 3 || !q_size.is_power_of_two() {
        return None;
    }
    let desc_avail_bytes = 16 * q_size as usize + 6 + 2 * q_size as usize;
    let used_off = (desc_avail_bytes + 4095) & !4095;
    let total_pages = (used_off + 6 + 8 * q_size as usize + 4095) / 4096;
    Some((used_off, total_pages))
}

pub fn init() -> bool {
    let mut blk = BLK.lock();
    if blk.initialized {
        return true;
    }
    // Failed in-flight DMA buffers stay reserved; reinitialization requires reboot.
    if blk.q_phys != 0 {
        return false;
    }
    let Some(dev) = pci::find_device(VIRTIO_VENDOR, VIRTIO_BLK_LEGACY_DEV) else {
        return false;
    };
    let Some(io_base) = pci::bar_io_base(&dev, 0) else {
        return false;
    };
    pci::enable_bus_master_io(&dev);

    unsafe {
        outb(io_base + REG_STATUS, 0);
        if inb(io_base + REG_STATUS) != 0 {
            return false;
        }
        outb(io_base + REG_STATUS, STATUS_ACK);
        outb(io_base + REG_STATUS, STATUS_ACK | STATUS_DRIVER);

        let features = inl(io_base + REG_DEV_FEATURES);
        outl(
            io_base + REG_GUEST_FEATURES,
            features & (FEATURE_RO | FEATURE_FLUSH),
        );
        outw(io_base + REG_QUEUE_SEL, 0);
        let q_size = inw(io_base + REG_QUEUE_SIZE);
        let Some((used_off, total_pages)) = queue_layout(q_size) else {
            outb(
                io_base + REG_STATUS,
                STATUS_ACK | STATUS_DRIVER | STATUS_FAILED,
            );
            return false;
        };
        let Some(q_phys) = pmm::alloc_contiguous(total_pages) else {
            outb(
                io_base + REG_STATUS,
                STATUS_ACK | STATUS_DRIVER | STATUS_FAILED,
            );
            return false;
        };
        let Some(data_page) = pmm::alloc_frame() else {
            for page in 0..total_pages {
                pmm::free_frame(q_phys + (page * 4096) as u64);
            }
            outb(
                io_base + REG_STATUS,
                STATUS_ACK | STATUS_DRIVER | STATUS_FAILED,
            );
            return false;
        };
        let Some(dma_page) = pmm::alloc_frame() else {
            pmm::free_frame(data_page);
            for page in 0..total_pages {
                pmm::free_frame(q_phys + (page * 4096) as u64);
            }
            outb(
                io_base + REG_STATUS,
                STATUS_ACK | STATUS_DRIVER | STATUS_FAILED,
            );
            return false;
        };
        // shortcut: PMM frames are identity-mapped below 128 MiB; use DMA mappings when this changes.
        core::ptr::write_bytes(q_phys as *mut u8, 0, total_pages * 4096);
        core::ptr::write_bytes(dma_page as *mut u8, 0, 4096);
        core::ptr::write_bytes(data_page as *mut u8, 0, 4096);
        // Poll completions; suppress device interrupts rather than leaving an unhandled IRQ asserted.
        ((q_phys + 16 * q_size as u64) as *mut u16).write_volatile(1);
        fence(Ordering::SeqCst);
        outl(io_base + REG_QUEUE_ADDR, (q_phys / 4096) as u32);

        let mut cap_hi = inl(io_base + REG_CAPACITY_HI);
        let capacity_sectors = loop {
            let cap_lo = inl(io_base + REG_CAPACITY_LO);
            let next_hi = inl(io_base + REG_CAPACITY_HI);
            if cap_hi == next_hi {
                break ((cap_hi as u64) << 32) | cap_lo as u64;
            }
            cap_hi = next_hi;
        };
        outb(
            io_base + REG_STATUS,
            STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK,
        );
        blk.initialized = true;
        blk.io_base = io_base;
        blk.q_size = q_size;
        blk.q_phys = q_phys;
        blk.used_off = used_off;
        blk.req_phys = dma_page;
        // Отдельная страница под полезную нагрузку: один запрос может нести
        // целый блок файловой системы вместо одного сектора.
        blk.data_phys = data_page;
        blk.status_phys = dma_page + 64;
        blk.last_used_idx = 0;
        blk.capacity_sectors = capacity_sectors;
        blk.read_only = features & FEATURE_RO != 0;
        blk.flush_supported = features & FEATURE_FLUSH != 0;
    }
    true
}

pub fn capacity_sectors() -> u64 {
    BLK.lock().capacity_sectors
}

pub fn is_ready() -> bool {
    BLK.lock().initialized
}

/// Общая передача: работает по указателю, чтобы не копировать 4 КиБ на стек.
unsafe fn request_raw(
    sector: u64,
    ptr: *mut u8,
    len: usize,
    req_type: u32,
) -> Result<(), &'static str> {
    let write = req_type == VIRTIO_BLK_T_OUT;
    let flush = req_type == VIRTIO_BLK_T_FLUSH;
    if req_type != VIRTIO_BLK_T_FLUSH && (len == 0 || len > 4096 || len % 512 != 0) {
        return Err("invalid transfer size");
    }
    let mut blk = BLK.lock();
    if !blk.initialized {
        return Err("virtio-blk not initialized");
    }
    let write = req_type == VIRTIO_BLK_T_OUT;
    let flush = req_type == VIRTIO_BLK_T_FLUSH;
    if write && blk.read_only {
        return Err("virtio-blk is read-only");
    }
    if flush && !blk.flush_supported {
        return Err("virtio-blk flush unsupported");
    }
    if !flush && sector >= blk.capacity_sectors {
        return Err("sector out of range");
    }

    unsafe {
        (blk.req_phys as *mut VirtioBlkReq).write_volatile(VirtioBlkReq {
            req_type,
            reserved: 0,
            sector,
        });

        if write {
            core::ptr::copy_nonoverlapping(ptr as *const u8, blk.data_phys as *mut u8, len);
        }
        (blk.status_phys as *mut u8).write_volatile(0xFF);

        let descs = blk.q_phys as *mut VirtqDesc;
        // Desc 0: header
        descs.add(0).write_volatile(VirtqDesc {
            addr: blk.req_phys,
            len: core::mem::size_of::<VirtioBlkReq>() as u32,
            flags: VIRTQ_DESC_F_NEXT,
            next: if flush { 2 } else { 1 },
        });
        // Desc 1: 512B sector data
        descs.add(1).write_volatile(VirtqDesc {
            addr: blk.data_phys,
            len: len as u32,
            flags: VIRTQ_DESC_F_NEXT | if write { 0 } else { VIRTQ_DESC_F_WRITE },
            next: 2,
        });
        // Desc 2: 1B status
        descs.add(2).write_volatile(VirtqDesc {
            addr: blk.status_phys,
            len: 1,
            flags: VIRTQ_DESC_F_WRITE,
            next: 0,
        });

        let avail_base = (blk.q_phys as usize + 16 * (blk.q_size as usize)) as *mut u16;
        let avail_idx = avail_base.add(1).read_volatile();
        let ring_slot = (avail_idx % blk.q_size) as usize;
        avail_base.add(2 + ring_slot).write_volatile(0); // head desc = 0
        fence(Ordering::SeqCst);
        avail_base.add(1).write_volatile(avail_idx.wrapping_add(1));
        fence(Ordering::SeqCst);

        outw(blk.io_base + REG_QUEUE_NOTIFY, 0);

        let used_base = (blk.q_phys as usize + blk.used_off) as *const u16;
        let mut spins = 0u32;
        while used_base.add(1).read_volatile() == blk.last_used_idx {
            core::hint::spin_loop();
            spins += 1;
            // IF=0 на время ожидания, поэтому ограничиваем цикл: зависшее
            // устройство не должно блокировать систему на секунды.
            if spins > 5_000_000 {
                // Never reuse descriptors while a timed-out device may still DMA into them.
                blk.initialized = false;
                outb(
                    blk.io_base + REG_STATUS,
                    STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK | STATUS_FAILED,
                );
                return Err("virtio-blk timeout; reboot required");
            }
        }
        fence(Ordering::SeqCst);
        let new_idx = used_base.add(1).read_volatile();
        let used_slot = (blk.last_used_idx % blk.q_size) as usize;
        let used_id =
            ((used_base as *const u8).add(4 + used_slot * 8) as *const u32).read_volatile();
        if new_idx != blk.last_used_idx.wrapping_add(1) || used_id != 0 {
            blk.initialized = false;
            outb(
                blk.io_base + REG_STATUS,
                STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK | STATUS_FAILED,
            );
            return Err("virtio-blk invalid completion; reboot required");
        }
        blk.last_used_idx = new_idx;
        let _ = inb(blk.io_base + REG_ISR);
        let status = (blk.status_phys as *const u8).read_volatile();
        if status != 0 {
            return Err("virtio-blk I/O error");
        }
        if !write && !flush {
            core::ptr::copy_nonoverlapping(blk.data_phys as *const u8, ptr, len);
        }
    }
    Ok(())
}

pub fn read_sector(sector: u64, buf: &mut [u8; 512]) -> Result<(), &'static str> {
    unsafe { request_raw(sector, buf.as_mut_ptr(), buf.len(), VIRTIO_BLK_T_IN) }
}

pub fn write_sector(sector: u64, buf: &[u8; 512]) -> Result<(), &'static str> {
    unsafe { request_raw(sector, buf.as_ptr() as *mut u8, buf.len(), VIRTIO_BLK_T_OUT) }
}

/// Читает целый блок файловой системы одним запросом (8 секторов).
pub fn read_block(sector: u64, buf: &mut [u8; 4096]) -> Result<(), &'static str> {
    unsafe { request_raw(sector, buf.as_mut_ptr(), buf.len(), VIRTIO_BLK_T_IN) }
}

pub fn write_block(sector: u64, buf: &[u8; 4096]) -> Result<(), &'static str> {
    unsafe { request_raw(sector, buf.as_ptr() as *mut u8, buf.len(), VIRTIO_BLK_T_OUT) }
}

/// Complete writes to stable storage when the device advertises VIRTIO_BLK_F_FLUSH.
pub fn flush() -> Result<(), &'static str> {
    let mut unused = [0u8; 512];
    unsafe { request_raw(0, unused.as_mut_ptr(), unused.len(), VIRTIO_BLK_T_FLUSH) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_queue_layout_is_page_aligned_and_covers_all_rings() {
        assert_eq!(queue_layout(0), None);
        assert_eq!(queue_layout(2), None);
        assert_eq!(queue_layout(3), None);
        for size in [4, 8, 128, 256, 1024, 32768] {
            let (used, pages) = queue_layout(size).unwrap();
            assert_eq!(used % 4096, 0);
            assert!(used >= 16 * size as usize + 6 + 2 * size as usize);
            assert!(pages * 4096 >= used + 6 + 8 * size as usize);
        }
        assert_eq!(queue_layout(256), Some((8192, 3)));
        assert_eq!(core::mem::size_of::<VirtqDesc>(), 16);
        assert_eq!(core::mem::size_of::<VirtioBlkReq>(), 16);
    }
}
