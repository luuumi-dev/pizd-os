// Exercise the real driver's queue layout without executing privileged I/O.
#[macro_export]
macro_rules! printk { ($($arg:tt)*) => { let _ = format_args!($($arg)*); }; }
#[path = "../drivers/pci.rs"]
pub mod pci;
#[path = "../arch/x86_64/io.rs"]
pub mod io;
#[path = "../kernel/sync.rs"]
pub mod sync;
pub mod arch { pub mod x86_64 { pub use crate::io; } }
pub mod kernel { pub use crate::sync; }
pub mod drivers { pub use crate::pci; }
pub mod mm {
    pub mod pmm {
        pub fn alloc_contiguous(_: usize) -> Option<u64> { panic!("hardware-only path") }
        pub fn alloc_frame() -> Option<u64> { panic!("hardware-only path") }
        pub fn free_frame(_: u64) { panic!("hardware-only path") }
    }
}
#[path = "../drivers/virtio_blk.rs"]
pub mod virtio_blk;
