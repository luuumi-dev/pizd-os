use crate::kernel::sync::IrqSpinLock;
use core::arch::asm;

const PCI_CONFIG_ADDR: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

static CONFIG: IrqSpinLock<()> = IrqSpinLock::new(());

#[derive(Copy, Clone, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
}

#[inline]
unsafe fn inl_port(port: u16) -> u32 {
    let ret: u32;
    asm!("in eax, dx", out("eax") ret, in("dx") port, options(nomem, nostack, preserves_flags));
    ret
}

#[inline]
unsafe fn outl_port(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

#[inline]
fn config_addr(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    0x8000_0000
        | ((bus as u32) << 16)
        | ((dev as u32) << 11)
        | ((func as u32) << 8)
        | ((offset as u32) & 0xFC)
}

pub fn read32(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    let _guard = CONFIG.lock();
    unsafe {
        outl_port(PCI_CONFIG_ADDR, config_addr(bus, dev, func, offset));
        inl_port(PCI_CONFIG_DATA)
    }
}

pub fn write32(bus: u8, dev: u8, func: u8, offset: u8, val: u32) {
    let _guard = CONFIG.lock();
    unsafe {
        outl_port(PCI_CONFIG_ADDR, config_addr(bus, dev, func, offset));
        outl_port(PCI_CONFIG_DATA, val);
    }
}

pub fn read16(bus: u8, dev: u8, func: u8, offset: u8) -> u16 {
    let v = read32(bus, dev, func, offset);
    ((v >> ((offset & 2) * 8)) & 0xFFFF) as u16
}

pub fn read8(bus: u8, dev: u8, func: u8, offset: u8) -> u8 {
    let v = read32(bus, dev, func, offset);
    ((v >> ((offset & 3) * 8)) & 0xFF) as u8
}

pub fn enable_bus_master_io(dev: &PciDevice) {
    let _guard = CONFIG.lock();
    unsafe {
        outl_port(
            PCI_CONFIG_ADDR,
            config_addr(dev.bus, dev.dev, dev.func, 0x04),
        );
        let cmd = inl_port(PCI_CONFIG_DATA) as u16 | 0x05;
        // Write only Command: Status contains write-one-to-clear bits.
        asm!("out dx, ax", in("dx") PCI_CONFIG_DATA, in("ax") cmd,
            options(nomem, nostack, preserves_flags));
    }
}

pub fn bar_io_base(dev: &PciDevice, bar_idx: u8) -> Option<u16> {
    if bar_idx >= 6 {
        return None;
    }
    let bar = read32(dev.bus, dev.dev, dev.func, 0x10 + bar_idx * 4);
    let base = bar & !3;
    if (bar & 1) == 1 && base != 0 && base <= 0xFFE0 {
        Some(base as u16)
    } else {
        None
    }
}

/// Включает доступ к памяти устройства (Command bit 1). Для framebuffer нужно
/// и Memory Space, и Bus Master, поэтому биты 1 и 2 ставятся вместе.
pub fn enable_memory(dev: &PciDevice) {
    let _guard = CONFIG.lock();
    unsafe {
        outl_port(PCI_CONFIG_ADDR, config_addr(dev.bus, dev.dev, dev.func, 0x04));
        let cmd = inl_port(PCI_CONFIG_DATA) as u16 | 0x06;
        asm!("out dx, ax", in("dx") PCI_CONFIG_DATA, in("ax") cmd,
            options(nomem, nostack, preserves_flags));
    }
}

/// Базовый адрес memory BAR (64-битные BAR собираются из двух половин).
pub fn bar_mem_base(dev: &PciDevice, bar_idx: u8) -> Option<u64> {
    if bar_idx >= 6 {
        return None;
    }
    let bar = read32(dev.bus, dev.dev, dev.func, 0x10 + bar_idx * 4);
    if (bar & 1) == 1 {
        return None; // I/O BAR, не память
    }
    let kind = (bar >> 1) & 3;
    let mut base = (bar & !0xF) as u64;
    if kind == 2 && bar_idx < 5 {
        let hi = read32(dev.bus, dev.dev, dev.func, 0x10 + (bar_idx + 1) * 4) as u64;
        base |= hi << 32;
    }
    if base == 0 {
        None
    } else {
        Some(base)
    }
}

pub fn find_class(class: u8, subclass: u8) -> Option<PciDevice> {
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            let v0 = read16(bus, dev, 0, 0x00);
            if v0 == 0xFFFF {
                continue;
            }
            let hdr = read8(bus, dev, 0, 0x0E);
            let max_func = if (hdr & 0x80) != 0 { 8 } else { 1 };
            for func in 0..max_func {
                let vid = read16(bus, dev, func, 0x00);
                if vid == 0xFFFF {
                    continue;
                }
                let c = read8(bus, dev, func, 0x0B);
                let s = read8(bus, dev, func, 0x0A);
                if c == class && s == subclass {
                    return Some(PciDevice {
                        bus,
                        dev,
                        func,
                        vendor_id: vid,
                        device_id: read16(bus, dev, func, 0x02),
                        class_code: c,
                        subclass: s,
                    });
                }
            }
        }
    }
    None
}

pub fn find_device(vendor: u16, device: u16) -> Option<PciDevice> {
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            let v0 = read16(bus, dev, 0, 0x00);
            if v0 == 0xFFFF {
                continue;
            }
            let hdr = read8(bus, dev, 0, 0x0E);
            let max_func = if (hdr & 0x80) != 0 { 8 } else { 1 };
            for func in 0..max_func {
                let vid = read16(bus, dev, func, 0x00);
                if vid == 0xFFFF {
                    continue;
                }
                let did = read16(bus, dev, func, 0x02);
                if vid == vendor && did == device {
                    return Some(PciDevice {
                        bus,
                        dev,
                        func,
                        vendor_id: vid,
                        device_id: did,
                        class_code: read8(bus, dev, func, 0x0B),
                        subclass: read8(bus, dev, func, 0x0A),
                    });
                }
            }
        }
    }
    None
}

pub fn dump_devices() {
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            let v0 = read16(bus, dev, 0, 0x00);
            if v0 == 0xFFFF {
                continue;
            }
            let hdr = read8(bus, dev, 0, 0x0E);
            let max_func = if (hdr & 0x80) != 0 { 8 } else { 1 };
            for func in 0..max_func {
                let vid = read16(bus, dev, func, 0x00);
                if vid == 0xFFFF {
                    continue;
                }
                let did = read16(bus, dev, func, 0x02);
                let class = read8(bus, dev, func, 0x0B);
                let sub = read8(bus, dev, func, 0x0A);
                crate::printk!(
                    "  {:02x}:{:02x}.{} vendor={:04x} device={:04x} class={:02x}:{:02x}\n",
                    bus,
                    dev,
                    func,
                    vid,
                    did,
                    class,
                    sub
                );
            }
        }
    }
}
