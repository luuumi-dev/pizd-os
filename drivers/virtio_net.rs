//! Legacy VirtIO-net, опросный режим.
//!
//! Устройство QEMU `virtio-net-pci,disable-modern=on` (device id 0x1000).
//! Две очереди: 0 — приём, 1 — передача. Каждый буфер начинается с заголовка
//! virtio_net_hdr (10 байт без MRG_RXBUF), за ним идёт Ethernet-кадр.
//!
//! Прерывания не используются: RX/TX опрашиваются. Это проще и достаточно для
//! текущего этапа; переход на прерывания — отдельная задача производительности.

use crate::arch::x86_64::io::{inb, outb};
use crate::drivers::pci;
use crate::kernel::sync::IrqSpinLock;
use crate::mm::pmm;
use core::arch::asm;
use core::sync::atomic::{fence, Ordering};

const VIRTIO_VENDOR: u16 = 0x1AF4;
const VIRTIO_NET_LEGACY_DEV: u16 = 0x1000;

const REG_DEV_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDR: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0C;
const REG_QUEUE_SEL: u16 = 0x0E;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_STATUS: u16 = 0x12;
const REG_ISR: u16 = 0x13;
/// Начало device config: для legacy virtio-net здесь MAC-адрес.
const REG_MAC: u16 = 0x14;

const STATUS_ACK: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FAILED: u8 = 128;

const FEATURE_MAC: u32 = 1 << 5;

const VIRTQ_DESC_F_WRITE: u16 = 2;

const RX_QUEUE: u16 = 0;
const TX_QUEUE: u16 = 1;
pub const RX_BUFFERS: usize = 16;
const BUFFER_SIZE: usize = 2048;
/// virtio_net_hdr без MRG_RXBUF.
pub const NET_HDR: usize = 10;
pub const MAX_FRAME: usize = BUFFER_SIZE - NET_HDR;

#[repr(C)]
#[derive(Copy, Clone)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

struct Queue {
    q_phys: u64,
    q_size: u16,
    used_off: usize,
    avail_idx: u16,
    last_used: u16,
}

struct NetState {
    ready: bool,
    io_base: u16,
    mac: [u8; 6],
    rx: Queue,
    tx: Queue,
    rx_bufs: [u64; RX_BUFFERS],
    tx_buf: u64,
}

impl NetState {
    const fn new() -> Self {
        Self {
            ready: false,
            io_base: 0,
            mac: [0; 6],
            rx: Queue { q_phys: 0, q_size: 0, used_off: 0, avail_idx: 0, last_used: 0 },
            tx: Queue { q_phys: 0, q_size: 0, used_off: 0, avail_idx: 0, last_used: 0 },
            rx_bufs: [0; RX_BUFFERS],
            tx_buf: 0,
        }
    }
}

static NET: IrqSpinLock<NetState> = IrqSpinLock::new(NetState::new());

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

fn queue_layout(q_size: u16) -> Option<(usize, usize)> {
    if q_size < 3 || !q_size.is_power_of_two() {
        return None;
    }
    let desc_avail = 16 * q_size as usize + 6 + 2 * q_size as usize;
    let used_off = (desc_avail + 4095) & !4095;
    let pages = (used_off + 6 + 8 * q_size as usize + 4095) / 4096;
    Some((used_off, pages))
}

unsafe fn setup_queue(io_base: u16, index: u16, q: &mut Queue) -> bool {
    outw(io_base + REG_QUEUE_SEL, index);
    let q_size = inw(io_base + REG_QUEUE_SIZE);
    let Some((used_off, pages)) = queue_layout(q_size) else {
        return false;
    };
    let Some(q_phys) = pmm::alloc_contiguous(pages) else {
        return false;
    };
    core::ptr::write_bytes(q_phys as *mut u8, 0, pages * 4096);
    // Подавляем прерывания устройства: опрос через used ring.
    ((q_phys + 16 * q_size as u64) as *mut u16).write_volatile(1);
    fence(Ordering::SeqCst);
    outl(io_base + REG_QUEUE_ADDR, (q_phys / 4096) as u32);
    q.q_phys = q_phys;
    q.q_size = q_size;
    q.used_off = used_off;
    q.avail_idx = 0;
    q.last_used = 0;
    true
}

/// Кладёт буфер в avail ring очереди.
unsafe fn post_rx(q: &Queue, desc_index: u16) {
    let avail = (q.q_phys as usize + 16 * q.q_size as usize) as *mut u16;
    let slot = (q.avail_idx % q.q_size) as usize;
    avail.add(2 + slot).write_volatile(desc_index);
    fence(Ordering::SeqCst);
    avail.add(1).write_volatile(q.avail_idx.wrapping_add(1));
    fence(Ordering::SeqCst);
}

pub fn init() -> bool {
    let mut net = NET.lock();
    if net.ready {
        return true;
    }
    let Some(dev) = pci::find_device(VIRTIO_VENDOR, VIRTIO_NET_LEGACY_DEV) else {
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
        // Берём только MAC: остальное (checksum offload, mergeable RX) не нужно.
        outl(io_base + REG_GUEST_FEATURES, features & FEATURE_MAC);

        if !setup_queue(io_base, RX_QUEUE, &mut net.rx) {
            outb(io_base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_FAILED);
            return false;
        }
        if !setup_queue(io_base, TX_QUEUE, &mut net.tx) {
            outb(io_base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_FAILED);
            return false;
        }

        if features & FEATURE_MAC != 0 {
            for (i, byte) in net.mac.iter_mut().enumerate() {
                *byte = inb(io_base + REG_MAC + i as u16);
            }
        }

        let Some(tx_buf) = pmm::alloc_frame() else {
            outb(io_base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_FAILED);
            return false;
        };
        core::ptr::write_bytes(tx_buf as *mut u8, 0, 4096);
        net.tx_buf = tx_buf;

        // Готовим RX: по одному дескриптору на буфер, все с флагом WRITE.
        // Счётчик avail обязан расти на каждом буфере: иначе все дескрипторы
        // попадут в один слот кольца и после первых кадров принимать будет некуда.
        net.rx.avail_idx = 0;
        let descs = net.rx.q_phys as *mut VirtqDesc;
        for i in 0..RX_BUFFERS {
            let Some(buf) = pmm::alloc_frame() else {
                outb(io_base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_FAILED);
                return false;
            };
            core::ptr::write_bytes(buf as *mut u8, 0, 4096);
            net.rx_bufs[i] = buf;
            descs.add(i).write_volatile(VirtqDesc {
                addr: buf,
                len: BUFFER_SIZE as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            });
            post_rx(&net.rx, i as u16);
            net.rx.avail_idx = net.rx.avail_idx.wrapping_add(1);
        }

        outb(io_base + REG_STATUS, STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK);
        net.io_base = io_base;
        net.ready = true;
    }
    true
}

pub fn is_ready() -> bool {
    NET.lock().ready
}

pub fn mac() -> [u8; 6] {
    NET.lock().mac
}

/// Отправляет один Ethernet-кадр (без заголовка virtio).
pub fn send_frame(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() > MAX_FRAME {
        return Err("frame too large");
    }
    let mut net = NET.lock();
    if !net.ready {
        return Err("no network device");
    }
    let len = NET_HDR + frame.len();
    unsafe {
        let buf = net.tx_buf as *mut u8;
        // Заголовок virtio_net_hdr: без offload-ов все поля нулевые.
        core::ptr::write_bytes(buf, 0, NET_HDR);
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buf.add(NET_HDR), frame.len());

        let descs = net.tx.q_phys as *mut VirtqDesc;
        descs.write_volatile(VirtqDesc {
            addr: net.tx_buf,
            len: len as u32,
            flags: 0,
            next: 0,
        });

        let avail = (net.tx.q_phys as usize + 16 * net.tx.q_size as usize) as *mut u16;
        let slot = (net.tx.avail_idx % net.tx.q_size) as usize;
        avail.add(2 + slot).write_volatile(0);
        fence(Ordering::SeqCst);
        avail.add(1).write_volatile(net.tx.avail_idx.wrapping_add(1));
        fence(Ordering::SeqCst);
        net.tx.avail_idx = net.tx.avail_idx.wrapping_add(1);

        outw(net.io_base + REG_QUEUE_NOTIFY, TX_QUEUE);

        let used = (net.tx.q_phys as usize + net.tx.used_off) as *const u16;
        let mut spins = 0u32;
        while used.add(1).read_volatile() == net.tx.last_used {
            core::hint::spin_loop();
            spins += 1;
            if spins > 5_000_000 {
                return Err("network transmit timeout");
            }
        }
        fence(Ordering::SeqCst);
        // Ровно одно завершение: сдвигаем счётчик на единицу, а не «догоняем»
        // used.idx, иначе при двух завершениях между опросами теряется запись.
        net.tx.last_used = net.tx.last_used.wrapping_add(1);
        let _ = inb(net.io_base + REG_ISR);
    }
    Ok(())
}

/// Забирает один принятый кадр, если он есть. Возвращает длину кадра.
pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut net = NET.lock();
    if !net.ready {
        return None;
    }
    unsafe {
        let used = (net.rx.q_phys as usize + net.rx.used_off) as *const u16;
        let idx = used.add(1).read_volatile();
        if idx == net.rx.last_used {
            return None;
        }
        fence(Ordering::SeqCst);
        let slot = (net.rx.last_used % net.rx.q_size) as usize;
        let id = ((used as *const u8).add(4 + slot * 8) as *const u32).read_volatile();
        let written = ((used as *const u8).add(4 + slot * 8 + 4) as *const u32).read_volatile()
            as usize;
        // Обрабатываем ровно одно завершение. Если устройство успело добавить
        // несколько, следующие заберём в следующих вызовах: иначе пропущенные
        // дескрипторы не вернутся в кольцо и приём деградирует.
        net.rx.last_used = net.rx.last_used.wrapping_add(1);
        let _ = inb(net.io_base + REG_ISR);

        if (id as usize) >= RX_BUFFERS || written <= NET_HDR {
            // Буфер всё равно возвращаем в очередь.
            post_rx(&net.rx, id as u16);
            net.rx.avail_idx = net.rx.avail_idx.wrapping_add(1);
            outw(net.io_base + REG_QUEUE_NOTIFY, RX_QUEUE);
            return None;
        }

        let frame_len = (written - NET_HDR).min(out.len());
        let src = (net.rx_bufs[id as usize] + NET_HDR as u64) as *const u8;
        core::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), frame_len);

        post_rx(&net.rx, id as u16);
        net.rx.avail_idx = net.rx.avail_idx.wrapping_add(1);
        outw(net.io_base + REG_QUEUE_NOTIFY, RX_QUEUE);
        Some(frame_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_layout_matches_legacy_requirements() {
        assert_eq!(queue_layout(0), None);
        assert_eq!(queue_layout(3), None);
        for size in [8u16, 64, 256] {
            let (used, pages) = queue_layout(size).unwrap();
            assert_eq!(used % 4096, 0);
            assert!(pages * 4096 >= used + 6 + 8 * size as usize);
        }
        assert_eq!(core::mem::size_of::<VirtqDesc>(), 16);
        assert_eq!(NET_HDR, 10);
    }
}
