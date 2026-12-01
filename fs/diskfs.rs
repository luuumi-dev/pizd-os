//! RUSTFS — минимальная постоянная файловая система на блочном устройстве.
//!
//! Раскладка (блок = 4096 байт = 8 секторов):
//!   блок 0            — суперблок
//!   блок 1            — таблица inode (32 записи по 128 байт)
//!   блоки 2..total    — блоки данных
//!
//! Один файл занимает не более 16 блоков (64 KiB) и адресуется прямым списком
//! блоков в inode. Свободное место вычисляется сканированием inode-таблицы,
//! поэтому отдельный bitmap на диске не нужен и не может рассинхронизироваться.
//!
//! Каталогов нет: пространство имён плоское. Это ограничение задокументировано
//! в STATUS.md, а не спрятано.

use crate::drivers::virtio_blk;
use crate::fs::ramfs::FileKind;
use crate::kernel::sync::IrqSpinLock;

pub const BLOCK_SIZE: usize = 4096;
const SECTOR_SIZE: usize = 512;
const SECTORS_PER_BLOCK: u64 = (BLOCK_SIZE / SECTOR_SIZE) as u64;

const MAGIC: [u8; 8] = *b"RUSTFS01";
const VERSION: u32 = 1;
const INODE_COUNT: usize = 32;
const INODE_SIZE: usize = 128;
const INODE_TABLE_BLOCK: u64 = 1;
const DATA_START_BLOCK: u64 = 2;
const DIRECT_BLOCKS: usize = 16;
const MAX_NAME: usize = 32;
/// Верхняя граница числа блоков, которую покрывает in-memory bitmap.
const MAX_BLOCKS: u64 = 4096;

pub const MAX_FILE_SIZE: usize = DIRECT_BLOCKS * BLOCK_SIZE;

// Смещения в суперблоке.
const SB_VERSION: usize = 8;
const SB_INODES: usize = 12;
const SB_TOTAL: usize = 16;
const SB_DATA_START: usize = 24;
const SB_CHECKSUM: usize = 32;
const SB_CHECKED_BYTES: usize = 32;

// Смещения в inode.
const I_USED: usize = 0;
const I_KIND: usize = 1;
const I_NAMELEN: usize = 2;
const I_NAME: usize = 4;
const I_SIZE: usize = 36;
const I_BLOCKS: usize = 40;
const I_BLOCK0: usize = 48;

#[derive(Copy, Clone)]
pub struct Entry {
    pub name: [u8; MAX_NAME],
    pub name_len: usize,
    pub size: usize,
    pub kind: FileKind,
}

impl Entry {
    pub const fn empty() -> Self {
        Self {
            name: [0; MAX_NAME],
            name_len: 0,
            size: 0,
            kind: FileKind::Text,
        }
    }

    pub fn name_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

pub struct Info {
    pub total_blocks: u64,
    pub used_blocks: u64,
    pub files: usize,
}

struct DiskFsState {
    mounted: bool,
    total_blocks: u64,
    /// Блок под таблицу inode или данные; защищён блокировкой FS.
    scratch: [u8; BLOCK_SIZE],
}

impl DiskFsState {
    const fn new() -> Self {
        Self {
            mounted: false,
            total_blocks: 0,
            scratch: [0; BLOCK_SIZE],
        }
    }
}

static FS: IrqSpinLock<DiskFsState> = IrqSpinLock::new(DiskFsState::new());

fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn le_u64(b: &[u8], off: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(v)
}

fn put_u16(b: &mut [u8], off: usize, val: u16) {
    b[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn put_u32(b: &mut [u8], off: usize, val: u32) {
    b[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn put_u64(b: &mut [u8], off: usize, val: u64) {
    b[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

fn checksum(bytes: &[u8]) -> u32 {
    let mut sum = 0u32;
    for chunk in bytes.chunks_exact(4) {
        sum = sum.wrapping_add(le_u32(chunk, 0));
    }
    sum
}

fn read_block(block: u64, out: &mut [u8; BLOCK_SIZE]) -> Result<(), &'static str> {
    let mut sector = [0u8; SECTOR_SIZE];
    for i in 0..SECTORS_PER_BLOCK {
        virtio_blk::read_sector(block * SECTORS_PER_BLOCK + i, &mut sector)?;
        out[(i as usize) * SECTOR_SIZE..][..SECTOR_SIZE].copy_from_slice(&sector);
    }
    Ok(())
}

fn write_block(block: u64, data: &[u8; BLOCK_SIZE]) -> Result<(), &'static str> {
    let mut sector = [0u8; SECTOR_SIZE];
    for i in 0..SECTORS_PER_BLOCK {
        sector.copy_from_slice(&data[(i as usize) * SECTOR_SIZE..][..SECTOR_SIZE]);
        virtio_blk::write_sector(block * SECTORS_PER_BLOCK + i, &sector)?;
    }
    Ok(())
}

fn inode_slot(table: &[u8], idx: usize) -> &[u8] {
    let off = idx * INODE_SIZE;
    &table[off..off + INODE_SIZE]
}

fn inode_slot_mut(table: &mut [u8], idx: usize) -> &mut [u8] {
    let off = idx * INODE_SIZE;
    &mut table[off..off + INODE_SIZE]
}

fn inode_used(inode: &[u8]) -> bool {
    inode[I_USED] != 0
}

fn inode_name_matches(inode: &[u8], name: &[u8]) -> bool {
    let len = u16::from_le_bytes([inode[I_NAMELEN], inode[I_NAMELEN + 1]]) as usize;
    len == name.len() && &inode[I_NAME..I_NAME + len] == name
}

fn inode_block(inode: &[u8], i: usize) -> u32 {
    le_u32(inode, I_BLOCK0 + i * 4)
}

fn mark_blocks(table: &[u8], bitmap: &mut [u64; MAX_BLOCKS as usize / 64], skip: Option<usize>) {
    for idx in 0..INODE_COUNT {
        if Some(idx) == skip {
            continue;
        }
        let inode = inode_slot(table, idx);
        if !inode_used(inode) {
            continue;
        }
        let count = le_u32(inode, I_BLOCKS) as usize;
        for i in 0..count.min(DIRECT_BLOCKS) {
            let blk = inode_block(inode, i) as usize;
            if blk < MAX_BLOCKS as usize {
                bitmap[blk / 64] |= 1u64 << (blk % 64);
            }
        }
    }
}

fn block_free(bitmap: &[u64; MAX_BLOCKS as usize / 64], blk: u64) -> bool {
    let b = blk as usize;
    if b >= MAX_BLOCKS as usize {
        return false;
    }
    (bitmap[b / 64] & (1u64 << (b % 64))) == 0
}

fn count_files(table: &[u8]) -> usize {
    (0..INODE_COUNT)
        .filter(|&i| inode_used(inode_slot(table, i)))
        .count()
}

pub fn is_mounted() -> bool {
    FS.lock().mounted
}

/// Форматирует диск. Уничтожает все данные RUSTFS на устройстве.
pub fn format() -> Result<Info, &'static str> {
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let capacity = virtio_blk::capacity_sectors();
    let total_blocks = (capacity / SECTORS_PER_BLOCK).min(MAX_BLOCKS);
    if total_blocks <= DATA_START_BLOCK + 1 {
        return Err("disk too small for RUSTFS");
    }

    let mut fs = FS.lock();
    let mut sb = [0u8; BLOCK_SIZE];
    sb[..8].copy_from_slice(&MAGIC);
    put_u32(&mut sb, SB_VERSION, VERSION);
    put_u32(&mut sb, SB_INODES, INODE_COUNT as u32);
    put_u64(&mut sb, SB_TOTAL, total_blocks);
    put_u64(&mut sb, SB_DATA_START, DATA_START_BLOCK);
    let sum = checksum(&sb[..SB_CHECKED_BYTES]);
    put_u32(&mut sb, SB_CHECKSUM, sum);
    write_block(0, &sb)?;

    fs.scratch.fill(0);
    write_block(INODE_TABLE_BLOCK, &fs.scratch)?;
    virtio_blk::flush()?;

    fs.mounted = true;
    fs.total_blocks = total_blocks;
    Ok(Info {
        total_blocks,
        used_blocks: 0,
        files: 0,
    })
}

pub fn mount() -> Result<Info, &'static str> {
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let capacity_blocks = virtio_blk::capacity_sectors() / SECTORS_PER_BLOCK;
    let mut fs = FS.lock();
    read_block(0, &mut fs.scratch)?;
    if fs.scratch[..8] != MAGIC {
        return Err("no RUSTFS superblock (run mkfs)");
    }
    if le_u32(&fs.scratch, SB_VERSION) != VERSION {
        return Err("unsupported RUSTFS version");
    }
    if le_u32(&fs.scratch, SB_INODES) as usize != INODE_COUNT {
        return Err("inode count mismatch");
    }
    let total_blocks = le_u64(&fs.scratch, SB_TOTAL);
    if total_blocks <= DATA_START_BLOCK
        || total_blocks > capacity_blocks
        || total_blocks > MAX_BLOCKS
        || le_u64(&fs.scratch, SB_DATA_START) != DATA_START_BLOCK
    {
        return Err("corrupt RUSTFS superblock");
    }
    if checksum(&fs.scratch[..SB_CHECKED_BYTES]) != le_u32(&fs.scratch, SB_CHECKSUM) {
        return Err("RUSTFS superblock checksum mismatch");
    }

    read_block(INODE_TABLE_BLOCK, &mut fs.scratch)?;
    let mut bitmap = [0u64; MAX_BLOCKS as usize / 64];
    mark_blocks(&fs.scratch, &mut bitmap, None);
    let used_blocks = bitmap.iter().map(|w| w.count_ones() as u64).sum();
    let files = count_files(&fs.scratch);

    fs.mounted = true;
    fs.total_blocks = total_blocks;
    Ok(Info {
        total_blocks,
        used_blocks,
        files,
    })
}

/// Создаёт файл или полностью заменяет содержимое существующего.
pub fn write_file(name: &str, data: &[u8], kind: FileKind) -> Result<(), &'static str> {
    if name.is_empty() || name.len() > MAX_NAME {
        return Err("name must be 1..=32 bytes");
    }
    if name.contains('/') {
        return Err("name must not contain '/'");
    }
    if data.len() > MAX_FILE_SIZE {
        return Err("file too large for RUSTFS (max 64 KiB)");
    }
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }

    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    let total_blocks = fs.total_blocks;
    read_block(INODE_TABLE_BLOCK, &mut fs.scratch)?;

    let name_bytes = name.as_bytes();
    let mut slot = None;
    let mut free_slot = None;
    for idx in 0..INODE_COUNT {
        let inode = inode_slot(&fs.scratch, idx);
        if inode_used(inode) {
            if inode_name_matches(inode, name_bytes) {
                slot = Some(idx);
                break;
            }
        } else if free_slot.is_none() {
            free_slot = Some(idx);
        }
    }
    let slot = match slot.or(free_slot) {
        Some(s) => s,
        None => return Err("RUSTFS is full (32 files max)"),
    };

    let needed = data.len().div_ceil(BLOCK_SIZE);
    let mut bitmap = [0u64; MAX_BLOCKS as usize / 64];
    mark_blocks(&fs.scratch, &mut bitmap, Some(slot));

    let mut blocks = [0u32; DIRECT_BLOCKS];
    let mut found = 0usize;
    let mut candidate = DATA_START_BLOCK;
    while found < needed && candidate < total_blocks {
        if block_free(&bitmap, candidate) {
            blocks[found] = candidate as u32;
            found += 1;
        }
        candidate += 1;
    }
    if found < needed {
        return Err("RUSTFS: not enough free space");
    }

    let mut block_buf = [0u8; BLOCK_SIZE];
    for i in 0..needed {
        let start = i * BLOCK_SIZE;
        let end = (start + BLOCK_SIZE).min(data.len());
        block_buf[..end - start].copy_from_slice(&data[start..end]);
        block_buf[end - start..].fill(0);
        write_block(blocks[i] as u64, &block_buf)?;
    }

    let inode = inode_slot_mut(&mut fs.scratch, slot);
    inode.fill(0);
    inode[I_USED] = 1;
    inode[I_KIND] = match kind {
        FileKind::Text => 0,
        FileKind::Binary => 1,
    };
    put_u16(inode, I_NAMELEN, name_bytes.len() as u16);
    inode[I_NAME..I_NAME + name_bytes.len()].copy_from_slice(name_bytes);
    put_u32(inode, I_SIZE, data.len() as u32);
    put_u32(inode, I_BLOCKS, needed as u32);
    for i in 0..needed {
        put_u32(inode, I_BLOCK0 + i * 4, blocks[i]);
    }

    write_block(INODE_TABLE_BLOCK, &fs.scratch)?;
    virtio_blk::flush()?;
    Ok(())
}

pub fn read_file(name: &str, out: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    read_block(INODE_TABLE_BLOCK, &mut fs.scratch)?;

    let name_bytes = name.as_bytes();
    let mut found = None;
    for idx in 0..INODE_COUNT {
        let inode = inode_slot(&fs.scratch, idx);
        if inode_used(inode) && inode_name_matches(inode, name_bytes) {
            found = Some(idx);
            break;
        }
    }
    let slot = found.ok_or("not found")?;

    let inode = inode_slot(&fs.scratch, slot);
    let size = le_u32(inode, I_SIZE) as usize;
    let count = le_u32(inode, I_BLOCKS) as usize;
    if size > out.len() {
        return Err("buffer too small for file");
    }
    if count > DIRECT_BLOCKS || size > count * BLOCK_SIZE {
        return Err("corrupt RUSTFS inode");
    }
    let kind = if inode[I_KIND] == 1 {
        FileKind::Binary
    } else {
        FileKind::Text
    };
    let mut blocks = [0u32; DIRECT_BLOCKS];
    for i in 0..count {
        blocks[i] = inode_block(inode, i);
    }

    let mut block_buf = [0u8; BLOCK_SIZE];
    for i in 0..count {
        read_block(blocks[i] as u64, &mut block_buf)?;
        let start = i * BLOCK_SIZE;
        if start >= size {
            break;
        }
        let end = (start + BLOCK_SIZE).min(size);
        out[start..end].copy_from_slice(&block_buf[..end - start]);
    }
    Ok((size, kind))
}

pub fn remove_file(name: &str) -> Result<(), &'static str> {
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    read_block(INODE_TABLE_BLOCK, &mut fs.scratch)?;

    let name_bytes = name.as_bytes();
    let mut found = None;
    for idx in 0..INODE_COUNT {
        let inode = inode_slot(&fs.scratch, idx);
        if inode_used(inode) && inode_name_matches(inode, name_bytes) {
            found = Some(idx);
            break;
        }
    }
    let slot = found.ok_or("not found")?;
    inode_slot_mut(&mut fs.scratch, slot).fill(0);
    write_block(INODE_TABLE_BLOCK, &fs.scratch)?;
    virtio_blk::flush()?;
    Ok(())
}

/// Заполняет `out` списком файлов и возвращает их количество.
pub fn list(out: &mut [Entry]) -> usize {
    if !virtio_blk::is_ready() {
        return 0;
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return 0;
    }
    if read_block(INODE_TABLE_BLOCK, &mut fs.scratch).is_err() {
        return 0;
    }
    let mut n = 0usize;
    for idx in 0..INODE_COUNT {
        if n >= out.len() {
            break;
        }
        let inode = inode_slot(&fs.scratch, idx);
        if !inode_used(inode) {
            continue;
        }
        let name_len = (u16::from_le_bytes([inode[I_NAMELEN], inode[I_NAMELEN + 1]]) as usize)
            .min(MAX_NAME);
        out[n].name[..name_len].copy_from_slice(&inode[I_NAME..I_NAME + name_len]);
        out[n].name_len = name_len;
        out[n].size = le_u32(inode, I_SIZE) as usize;
        out[n].kind = if inode[I_KIND] == 1 {
            FileKind::Binary
        } else {
            FileKind::Text
        };
        n += 1;
    }
    n
}

pub fn info() -> Option<Info> {
    if !virtio_blk::is_ready() {
        return None;
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return None;
    }
    if read_block(INODE_TABLE_BLOCK, &mut fs.scratch).is_err() {
        return None;
    }
    let mut bitmap = [0u64; MAX_BLOCKS as usize / 64];
    mark_blocks(&fs.scratch, &mut bitmap, None);
    Some(Info {
        total_blocks: fs.total_blocks,
        used_blocks: bitmap.iter().map(|w| w.count_ones() as u64).sum(),
        files: count_files(&fs.scratch),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_table() -> [u8; BLOCK_SIZE] {
        let mut table = [0u8; BLOCK_SIZE];
        let inode = inode_slot_mut(&mut table, 0);
        inode[I_USED] = 1;
        inode[I_KIND] = 1;
        put_u16(inode, I_NAMELEN, 3);
        inode[I_NAME..I_NAME + 3].copy_from_slice(b"abc");
        put_u32(inode, I_SIZE, 5000);
        put_u32(inode, I_BLOCKS, 2);
        put_u32(inode, I_BLOCK0, 2);
        put_u32(inode, I_BLOCK0 + 4, 5);
        table
    }

    #[test]
    fn inode_roundtrip_and_name_match() {
        let table = make_table();
        let inode = inode_slot(&table, 0);
        assert!(inode_used(inode));
        assert!(inode_name_matches(inode, b"abc"));
        assert!(!inode_name_matches(inode, b"abcd"));
        assert!(!inode_name_matches(inode, b"ab"));
        assert_eq!(le_u32(inode, I_SIZE), 5000);
        assert_eq!(inode_block(inode, 0), 2);
        assert_eq!(inode_block(inode, 1), 5);
    }

    #[test]
    fn block_bitmap_excludes_skipped_slot() {
        let table = make_table();
        let mut bitmap = [0u64; MAX_BLOCKS as usize / 64];
        mark_blocks(&table, &mut bitmap, None);
        assert!(!block_free(&bitmap, 2));
        assert!(!block_free(&bitmap, 5));
        assert!(block_free(&bitmap, 3));

        let mut free_again = [0u64; MAX_BLOCKS as usize / 64];
        mark_blocks(&table, &mut free_again, Some(0));
        assert!(block_free(&free_again, 2));
        assert!(block_free(&free_again, 5));
    }

    #[test]
    fn superblock_checksum_detects_damage() {
        let mut sb = [0u8; BLOCK_SIZE];
        sb[..8].copy_from_slice(&MAGIC);
        put_u32(&mut sb, SB_VERSION, VERSION);
        put_u32(&mut sb, SB_INODES, INODE_COUNT as u32);
        put_u64(&mut sb, SB_TOTAL, 256);
        put_u64(&mut sb, SB_DATA_START, DATA_START_BLOCK);
        let sum = checksum(&sb[..SB_CHECKED_BYTES]);
        put_u32(&mut sb, SB_CHECKSUM, sum);
        assert_eq!(checksum(&sb[..SB_CHECKED_BYTES]), le_u32(&sb, SB_CHECKSUM));
        sb[SB_TOTAL] ^= 0xFF;
        assert_ne!(checksum(&sb[..SB_CHECKED_BYTES]), le_u32(&sb, SB_CHECKSUM));
    }
}
