use crate::kernel::sync::IrqSpinLock;

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
pub const USER_DS: u16 = 0x18 | 3; // 0x1B
pub const USER_CS: u16 = 0x20 | 3; // 0x23
pub const TSS_SEL: u16 = 0x28;

#[repr(C, packed)]
struct Tss64 {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iopb_offset: u16,
}

impl Tss64 {
    const fn new() -> Self {
        Self {
            reserved0: 0,
            rsp0: 0,
            rsp1: 0,
            rsp2: 0,
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iopb_offset: core::mem::size_of::<Tss64>() as u16,
        }
    }
}

#[repr(C, packed)]
struct Gdtr {
    limit: u16,
    base: u64,
}

#[repr(C, align(16))]
struct GdtTable {
    entries: [u64; 7],
}

static mut GDT: GdtTable = GdtTable {
    entries: [
        0x0000_0000_0000_0000, // 0x00: Null
        0x00AF_9A00_0000_FFFF, // 0x08: Kernel Code (64-bit, DPL=0)
        0x00CF_9200_0000_FFFF, // 0x10: Kernel Data (DPL=0)
        0x00CF_F200_0000_FFFF, // 0x18: User Data (DPL=3)
        0x00AF_FA00_0000_FFFF, // 0x20: User Code (64-bit, DPL=3)
        0,                     // 0x28: TSS low
        0,                     // 0x30: TSS high
    ],
};

static TSS: IrqSpinLock<Tss64> = IrqSpinLock::new(Tss64::new());

extern "C" {
    fn load_gdt_and_tss(gdtr: *const Gdtr, tss_sel: u16);
}

/// Стек для double fault: отдельная статическая область, потому что обычный
/// стек задачи к этому моменту может быть уже испорчен.
#[repr(C, align(16))]
struct DfStack([u8; 8192]);

static mut DOUBLE_FAULT_STACK: DfStack = DfStack([0; 8192]);

pub fn double_fault_stack_top() -> u64 {
    unsafe {
        let base = (&raw mut DOUBLE_FAULT_STACK.0) as *mut u8;
        (base as u64 + 8192) & !0xF
    }
}

/// Задаёт стек IST (индекс 0..6 соответствует IST1..IST7).
pub fn set_ist(index: usize, top: u64) {
    if index < 7 {
        unsafe {
            TSS.force_get_unchecked().ist[index] = top;
        }
    }
}

pub fn init(initial_rsp0: u64) {
    unsafe {
        let tss_ptr = TSS.force_get_unchecked();
        tss_ptr.rsp0 = initial_rsp0;
        tss_ptr.ist[0] = double_fault_stack_top();
        let base = tss_ptr as *const Tss64 as u64;
        let limit = (core::mem::size_of::<Tss64>() - 1) as u64;

        let low = (limit & 0xFFFF)
            | ((base & 0xFFFF) << 16)
            | (((base >> 16) & 0xFF) << 32)
            | (0x89u64 << 40) // Present, DPL=0, Type=0x9 (64-bit TSS available)
            | (((limit >> 16) & 0xF) << 48)
            | (((base >> 24) & 0xFF) << 56);
        let high = base >> 32;

        GDT.entries[5] = low;
        GDT.entries[6] = high;

        let gdtr = Gdtr {
            limit: (core::mem::size_of::<GdtTable>() - 1) as u16,
            base: (&raw const GDT) as u64,
        };
        load_gdt_and_tss(&gdtr, TSS_SEL);
    }
}

pub fn set_rsp0(rsp0: u64) {
    unsafe {
        TSS.force_get_unchecked().rsp0 = rsp0;
    }
}
