#![allow(dead_code)]
// Хостовые тесты логики RUSTFS: путь, разбор inode, контрольная сумма суперблока.
// Блочное устройство заменено заглушкой, поэтому здесь проверяется только чистая логика.
#[macro_export]
macro_rules! pr_info {
    ($($arg:tt)*) => {};
}

mod kernel {
    pub mod sched {
        // Файловая система берёт владельца нового узла у текущего процесса.
        pub fn current_uid() -> u16 {
            0
        }
        pub fn current_gid() -> u16 {
            0
        }
    }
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

mod drivers {
    pub mod virtio_blk {
        pub fn is_ready() -> bool {
            false
        }
        pub fn capacity_sectors() -> u64 {
            0
        }
        pub fn read_sector(_: u64, _: &mut [u8; 512]) -> Result<(), &'static str> {
            Err("no device")
        }
        pub fn write_sector(_: u64, _: &[u8; 512]) -> Result<(), &'static str> {
            Err("no device")
        }
        pub fn read_block(_: u64, _: &mut [u8; 4096]) -> Result<(), &'static str> {
            Err("no device")
        }
        pub fn write_block(_: u64, _: &[u8; 4096]) -> Result<(), &'static str> {
            Err("no device")
        }
        pub fn flush() -> Result<(), &'static str> {
            Err("no device")
        }
    }
}

mod fs {
    pub mod ramfs {
        #[derive(Copy, Clone, PartialEq, Eq, Debug)]
        pub enum FileKind {
            Text,
            Binary,
        }
    }
}

#[path = "../fs/diskfs.rs"]
mod diskfs;
