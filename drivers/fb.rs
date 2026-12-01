//! fb — линейный framebuffer через Bochs VBE (QEMU stdvga).
//!
//! Режим выставляет ядро при старте графического рабочего стола. Пиксели
//! рисует пользовательский процесс: ему отображается та же физическая память
//! по фиксированному адресу, поэтому кадр не копируется через системные вызовы.
//! Ядро по-прежнему владеет режимом и может вернуть текстовую консоль.

use crate::arch::x86_64::io::{inw, outw};
use crate::drivers::pci;
use crate::kernel::sync::IrqSpinLock;
use crate::mm::vmm;

const VBE_INDEX: u16 = 0x1CE;
const VBE_DATA: u16 = 0x1CF;

const VBE_ID: u16 = 0;
const VBE_XRES: u16 = 1;
const VBE_YRES: u16 = 2;
const VBE_BPP: u16 = 3;
const VBE_ENABLE: u16 = 4;
const VBE_VIRT_WIDTH: u16 = 6;
const VBE_VIRT_HEIGHT: u16 = 7;

const VBE_DISABLED: u16 = 0x00;
const VBE_ENABLED: u16 = 0x01;
const VBE_LFB: u16 = 0x40;
const VBE_NOCLEARMEM: u16 = 0x80;

#[derive(Copy, Clone)]
pub struct FbInfo {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u32,
    pub phys: u64,
    pub size: u64,
}

static FB: IrqSpinLock<Option<FbInfo>> = IrqSpinLock::new(None);

unsafe fn vbe_write(index: u16, val: u16) {
    outw(VBE_INDEX, index);
    outw(VBE_DATA, val);
}

unsafe fn vbe_read(index: u16) -> u16 {
    outw(VBE_INDEX, index);
    inw(VBE_DATA)
}

/// Переключает VGA в линейный 32-битный режим `width × height`.
pub fn init(width: u32, height: u32) -> Result<FbInfo, &'static str> {
    if width == 0 || height == 0 || width > 2560 || height > 1600 {
        return Err("unsupported resolution");
    }
    let dev = pci::find_class(0x03, 0x00).ok_or("no VGA device")?;
    pci::enable_memory(&dev);
    let phys = pci::bar_mem_base(&dev, 0).ok_or("no LFB BAR")?;

    unsafe {
        let id = vbe_read(VBE_ID);
        if !(0xB0C0..=0xB0C5).contains(&id) {
            return Err("no Bochs VBE interface");
        }
        vbe_write(VBE_ENABLE, VBE_DISABLED);
        vbe_write(VBE_XRES, width as u16);
        vbe_write(VBE_YRES, height as u16);
        vbe_write(VBE_BPP, 32);
        vbe_write(VBE_VIRT_WIDTH, width as u16);
        vbe_write(VBE_VIRT_HEIGHT, height as u16);
        vbe_write(VBE_ENABLE, VBE_ENABLED | VBE_LFB | VBE_NOCLEARMEM);
        // Читаем назад: если контроллер не принял режим, честно сообщаем.
        let got_w = vbe_read(VBE_XRES);
        let got_h = vbe_read(VBE_YRES);
        if got_w != width as u16 || got_h != height as u16 {
            vbe_write(VBE_ENABLE, VBE_DISABLED);
            return Err("VBE rejected the mode");
        }
        let pitch = width * 4;
        let size = (pitch as u64) * (height as u64);
        let info = FbInfo {
            width,
            height,
            pitch,
            bpp: 32,
            phys,
            size,
        };
        *FB.lock() = Some(info);
        Ok(info)
    }
}

pub fn info() -> Option<FbInfo> {
    *FB.lock()
}

pub fn is_active() -> bool {
    FB.lock().is_some()
}

/// Отображает framebuffer в адресное пространство текущего процесса по `va`.
/// Страницы помечены `PAGE_DEVICE`, чтобы их не вернули в PMM при выходе.
pub fn map_user(va: u64) -> Result<(), &'static str> {
    let info = info().ok_or("no framebuffer")?;
    if (va & 0xFFF) != 0 {
        return Err("unaligned fb address");
    }
    let pml4 = unsafe { crate::arch::x86_64::io::read_cr3() } & 0x000F_FFFF_FFFF_F000;
    let pages = info.size.div_ceil(4096);
    let flags = vmm::PAGE_WRITABLE
        | vmm::PAGE_USER
        | vmm::PAGE_NO_EXECUTE
        | vmm::PAGE_DEVICE;
    for i in 0..pages {
        let virt = va + i * 4096;
        let phys = info.phys + i * 4096;
        vmm::map_page_in(pml4, virt, phys, flags).map_err(|_| "fb map failed")?;
    }
    Ok(())
}

/// Возвращает текстовый режим VGA. После этого ядро перерисовывает консоль.
pub fn restore_text() {
    unsafe {
        vbe_write(VBE_ENABLE, VBE_DISABLED);
    }
    *FB.lock() = None;
}

/// Диагностика: сколько байт занимает кадр и где он физически.
pub fn describe() -> Option<(u64, u64)> {
    info().map(|i| (i.phys, i.size))
}

/// Читает состояние VBE ID без изменения режима (для тестов).
pub fn vbe_id() -> u16 {
    unsafe { vbe_read(VBE_ID) }
}

/// Небольшая проверка: LFB читается и записывается через BAR.
pub fn self_test() -> bool {
    let Some(info) = info() else {
        return false;
    };
    // Проверяем доступность первых 4 байт через временное окно ядра.
    let probe = vmm::KSTACK_WINDOW + 0x0000_5000_0000;
    if vmm::map_kernel_va(probe, info.phys).is_err() {
        return false;
    }
    let ok = unsafe {
        let p = probe as *mut u32;
        let original = p.read_volatile();
        p.write_volatile(original);
        p.read_volatile() == original
    };
    vmm::unmap_kernel_va(probe);
    ok
}
