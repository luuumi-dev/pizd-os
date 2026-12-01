#![allow(dead_code)]
// Хостовые тесты корневого пространства имён: /bin -> RamFS, /dev, листинги.

#[macro_export]
macro_rules! printk {
    ($($arg:tt)*) => {{
        let _ = format_args!($($arg)*);
    }};
}

mod kernel {
    pub mod sync {
        pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
        impl<T> IrqSpinLock<T> {
            pub const fn new(value: T) -> Self {
                Self(std::sync::Mutex::new(value))
            }
            pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
                self.0.lock().unwrap()
            }
        }
    }
}

mod mm {
    pub mod kmalloc {
        pub fn kmalloc(_: usize) -> *mut u8 {
            core::ptr::null_mut()
        }
        pub fn kfree(_: *mut u8) {}
    }
}

#[path = "../fs/ramfs.rs"]
pub mod ramfs_impl;
#[path = "../fs/root.rs"]
pub mod root_impl;

// Повторяет раскладку ядра, чтобы root.rs видел crate::fs::ramfs.
mod fs {
    pub use crate::ramfs_impl as ramfs;
    pub use crate::root_impl as root;
}
