#![allow(dead_code)]
// Host crash-consistency tests for RUSTFS v4 WAL journal using a RAM-backed block device
// with simulated power-loss injection mid-transaction.

use std::sync::Mutex;

#[macro_export]
macro_rules! pr_info {
    ($($arg:tt)*) => {};
}

mod kernel {
    pub mod sched {
        pub fn current_uid() -> u16 { 0 }
        pub fn current_gid() -> u16 { 0 }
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

mod fs {
    pub mod ramfs {
        #[derive(Copy, Clone, PartialEq, Eq, Debug)]
        pub enum FileKind {
            Text,
            Binary,
        }
    }
}

struct MockDisk {
    sectors: Vec<[u8; 512]>,
    writes: usize,
    fail_after_writes: Option<usize>,
}

impl MockDisk {
    fn new(blocks: usize) -> Self {
        Self {
            sectors: vec![[0u8; 512]; blocks * 8],
            writes: 0,
            fail_after_writes: None,
        }
    }
}

static DISK: Mutex<Option<MockDisk>> = Mutex::new(None);

mod drivers {
    pub mod virtio_blk {
        use super::super::DISK;

        pub fn is_ready() -> bool {
            DISK.lock().unwrap().is_some()
        }
        pub fn capacity_sectors() -> u64 {
            DISK.lock().unwrap().as_ref().map_or(0, |d| d.sectors.len() as u64)
        }
        pub fn read_sector(sector: u64, buf: &mut [u8; 512]) -> Result<(), &'static str> {
            let g = DISK.lock().unwrap();
            let d = g.as_ref().ok_or("no disk")?;
            let s = d.sectors.get(sector as usize).ok_or("oob")?;
            buf.copy_from_slice(s);
            Ok(())
        }
        pub fn write_sector(sector: u64, buf: &[u8; 512]) -> Result<(), &'static str> {
            let mut g = DISK.lock().unwrap();
            let d = g.as_mut().ok_or("no disk")?;
            if let Some(limit) = d.fail_after_writes {
                if d.writes >= limit {
                    return Err("simulated power loss");
                }
            }
            d.writes += 1;
            let s = d.sectors.get_mut(sector as usize).ok_or("oob")?;
            s.copy_from_slice(buf);
            Ok(())
        }
        pub fn read_block(sector: u64, buf: &mut [u8; 4096]) -> Result<(), &'static str> {
            let g = DISK.lock().unwrap();
            let d = g.as_ref().ok_or("no disk")?;
            let start = sector as usize;
            if start + 8 > d.sectors.len() {
                return Err("oob");
            }
            for i in 0..8 {
                buf[i * 512..(i + 1) * 512].copy_from_slice(&d.sectors[start + i]);
            }
            Ok(())
        }
        pub fn write_block(sector: u64, buf: &[u8; 4096]) -> Result<(), &'static str> {
            let mut g = DISK.lock().unwrap();
            let d = g.as_mut().ok_or("no disk")?;
            if let Some(limit) = d.fail_after_writes {
                if d.writes >= limit {
                    return Err("simulated power loss");
                }
            }
            d.writes += 1;
            let start = sector as usize;
            if start + 8 > d.sectors.len() {
                return Err("oob");
            }
            for i in 0..8 {
                d.sectors[start + i].copy_from_slice(&buf[i * 512..(i + 1) * 512]);
            }
            Ok(())
        }
        pub fn flush() -> Result<(), &'static str> {
            Ok(())
        }
    }
}

#[path = "../fs/diskfs.rs"]
mod diskfs;

fn reset_with_disk(blocks: usize) {
    *DISK.lock().unwrap() = Some(MockDisk::new(blocks));
}

#[test]
fn journal_recovers_after_crash_between_commit_and_checkpoint() {
    reset_with_disk(64);
    diskfs::format().unwrap();
    diskfs::write_file("before.txt", b"old-data", fs::ramfs::FileKind::Text).unwrap();

    // A write_file calls store_table() which does:
    //   2 block writes (stage to blocks 4, 5)
    //   1 block write (commit header to block 3)
    //   2 block writes (checkpoint to blocks 1, 2)
    //   1 block write (clear header block 3)
    // Inject power loss after 1st checkpoint write (total writes during write_file:
    // 1 data block + 2 stage + 1 commit + 1 partial checkpoint = 5 writes).
    {
        let mut g = DISK.lock().unwrap();
        let d = g.as_mut().unwrap();
        d.writes = 0;
        d.fail_after_writes = Some(5);
    }
    let res = diskfs::write_file("after.txt", b"new-data", fs::ramfs::FileKind::Text);
    assert!(res.is_err(), "expected simulated power loss during checkpoint");

    // Power restored: clear fault injection and remount
    {
        let mut g = DISK.lock().unwrap();
        let d = g.as_mut().unwrap();
        d.fail_after_writes = None;
    }
    diskfs::mount().unwrap();

    let mut buf = [0u8; 64];
    let n1 = diskfs::read_at("before.txt", 0, &mut buf).unwrap();
    assert_eq!(&buf[..n1], b"old-data");
    let n2 = diskfs::read_at("after.txt", 0, &mut buf).unwrap();
    assert_eq!(&buf[..n2], b"new-data");
}

#[test]
fn journal_discards_uncommitted_transaction_before_commit() {
    reset_with_disk(64);
    diskfs::format().unwrap();
    diskfs::write_file("keep.txt", b"intact", fs::ramfs::FileKind::Text).unwrap();

    // Inject power loss after 1st stage write (before commit header is written)
    {
        let mut g = DISK.lock().unwrap();
        let d = g.as_mut().unwrap();
        d.writes = 0;
        d.fail_after_writes = Some(2);
    }
    let res = diskfs::write_file("lost.txt", b"partial", fs::ramfs::FileKind::Text);
    assert!(res.is_err());

    {
        let mut g = DISK.lock().unwrap();
        let d = g.as_mut().unwrap();
        d.fail_after_writes = None;
    }
    diskfs::mount().unwrap();

    let mut buf = [0u8; 64];
    let n = diskfs::read_at("keep.txt", 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"intact");
    assert!(diskfs::read_at("lost.txt", 0, &mut buf).is_err());
}

#[test]
fn journal_rejects_corrupt_committed_payload() {
    reset_with_disk(64);
    diskfs::format().unwrap();
    diskfs::write_file("safe.txt", b"ok", fs::ramfs::FileKind::Text).unwrap();

    // Crash right after commit (4 writes: 1 data + 2 stage + 1 commit)
    {
        let mut g = DISK.lock().unwrap();
        let d = g.as_mut().unwrap();
        d.writes = 0;
        d.fail_after_writes = Some(4);
    }
    let _ = diskfs::write_file("bad.txt", b"bad", fs::ramfs::FileKind::Text);

    // Corrupt staged journal payload block 4 (sector 32)
    {
        let mut g = DISK.lock().unwrap();
        let d = g.as_mut().unwrap();
        d.fail_after_writes = None;
        d.sectors[4 * 8][0] ^= 0xFF;
    }
    diskfs::mount().unwrap();

    let mut buf = [0u8; 64];
    let n = diskfs::read_at("safe.txt", 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"ok");
    assert!(diskfs::read_at("bad.txt", 0, &mut buf).is_err());
}
