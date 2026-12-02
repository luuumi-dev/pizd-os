//! RUSTFS v2 — постоянная файловая система с каталогами.
//!
//! Раскладка (блок = 4096 байт = 8 секторов):
//!   блок 0        — суперблок
//!   блоки 1..3    — таблица inode (64 записи по 128 байт)
//!   блоки 3..     — блоки данных
//!
//! Каталог — это inode вида `Dir`, данные которого состоят из записей по 40 байт:
//!   +0 used u8, +1 kind u8, +2 name_len u16, +4 inode u32, +8 name[32]
//!
//! Свободное место вычисляется сканированием таблицы inode, поэтому отдельный
//! bitmap на диске не нужен и не может с ней рассинхронизироваться.
//!
//! Чего система не обещает: атомарности при сбое питания посреди записи и
//! журнала. Проверяется только штатное завершение работы.

use crate::drivers::virtio_blk;
use crate::fs::ramfs::FileKind;
use crate::kernel::sync::IrqSpinLock;

pub const BLOCK_SIZE: usize = 4096;
const SECTOR_SIZE: usize = 512;
const SECTORS_PER_BLOCK: u64 = (BLOCK_SIZE / SECTOR_SIZE) as u64;

const MAGIC: [u8; 8] = *b"RUSTFS04";
const VERSION: u32 = 4;
const INODE_COUNT: u32 = 64;
const INODE_SIZE: usize = 128;
const TABLE_BYTES: usize = INODE_COUNT as usize * INODE_SIZE;
const TABLE_BLOCK: u64 = 1;
const TABLE_BLOCKS: u64 = (TABLE_BYTES / BLOCK_SIZE) as u64;
const JOURNAL_BLOCK: u64 = TABLE_BLOCK + TABLE_BLOCKS;
const JOURNAL_DATA_START: u64 = JOURNAL_BLOCK + 1;
const JOURNAL_BLOCKS: u64 = 1 + TABLE_BLOCKS;
const DATA_START: u64 = JOURNAL_BLOCK + JOURNAL_BLOCKS;

const JNL_MAGIC: [u8; 4] = *b"JNL1";
const JNL_CLEAN: u32 = 0;
const JNL_COMMITTED: u32 = 1;
const ROOT_INODE: u32 = 0;
const DIRECT_BLOCKS: usize = 16;
/// Один косвенный блок: 4 КиБ / 4 байта указателя.
const INDIRECT_POINTERS: usize = BLOCK_SIZE / 4;
const MAX_BLOCKS_PER_FILE: usize = DIRECT_BLOCKS + INDIRECT_POINTERS;
const MAX_NAME: usize = 32;
const ENTRY_SIZE: usize = 40;
const ENTRIES_PER_BLOCK: usize = BLOCK_SIZE / ENTRY_SIZE;
const MAX_BLOCKS: u64 = 4096;
const MAX_DEPTH: usize = 8;

pub const MAX_FILE_SIZE: usize = MAX_BLOCKS_PER_FILE * BLOCK_SIZE;

// Суперблок.
const SB_VERSION: usize = 8;
const SB_INODES: usize = 12;
const SB_TOTAL: usize = 16;
const SB_DATA_START: usize = 24;
const SB_ROOT: usize = 32;
const SB_CHECKSUM: usize = 36;
const SB_CHECKED: usize = 36;

// Inode.
const I_USED: usize = 0;
const I_KIND: usize = 1;
const I_NAMELEN: usize = 2;
const I_NAME: usize = 4;
const I_SIZE: usize = 36;
const I_BLOCKS: usize = 40;
const I_BLOCK0: usize = 48;
/// Указатель на косвенный блок; 0 — его нет. Лежит после I_GID.
const I_INDIRECT: usize = 116;
const I_MODE: usize = 44;
const I_UID: usize = 46;
const I_GID: usize = 112;

// Запись каталога.
const E_USED: usize = 0;
const E_KIND: usize = 1;
const E_NAMELEN: usize = 2;
const E_INODE: usize = 4;
const E_NAME: usize = 8;

const KIND_TEXT: u8 = 0;
const KIND_BINARY: u8 = 1;
const KIND_DIR: u8 = 2;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    Binary,
    Dir,
}

impl Kind {
    fn from_u8(v: u8) -> Kind {
        match v {
            KIND_BINARY => Kind::Binary,
            KIND_DIR => Kind::Dir,
            _ => Kind::Text,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Kind::Text => KIND_TEXT,
            Kind::Binary => KIND_BINARY,
            Kind::Dir => KIND_DIR,
        }
    }
}

#[derive(Copy, Clone)]
pub struct Entry {
    pub name: [u8; MAX_NAME],
    pub name_len: usize,
    pub size: usize,
    pub kind: Kind,
}

impl Entry {
    pub const fn empty() -> Self {
        Self {
            name: [0; MAX_NAME],
            name_len: 0,
            size: 0,
            kind: Kind::Text,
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
    journal_seq: u64,
    /// Таблица inode в памяти актуальна. Без этого флага каждый вызов
    /// перечитывал два блока с диска, хотя меняется таблица редко.
    table_valid: bool,
    table: [u8; TABLE_BYTES],
    blk: [u8; BLOCK_SIZE],
    /// Указатели косвенного блока текущего файла.
    indirect: [u32; INDIRECT_POINTERS],
}

impl DiskFsState {
    const fn new() -> Self {
        Self {
            mounted: false,
            total_blocks: 0,
            journal_seq: 0,
            table_valid: false,
            table: [0; TABLE_BYTES],
            blk: [0; BLOCK_SIZE],
            indirect: [0; INDIRECT_POINTERS],
        }
    }

    fn inode(&self, idx: u32) -> &[u8] {
        let off = idx as usize * INODE_SIZE;
        &self.table[off..off + INODE_SIZE]
    }

    fn inode_mut(&mut self, idx: u32) -> &mut [u8] {
        let off = idx as usize * INODE_SIZE;
        &mut self.table[off..off + INODE_SIZE]
    }

    /// Копирует метаданные inode, чтобы не держать заимствование таблицы
    /// во время блочного ввода-вывода.
    fn inode_meta(
        &self,
        idx: u32,
    ) -> Result<(u8, usize, u32, [u32; DIRECT_BLOCKS], u32), &'static str> {
        if idx >= INODE_COUNT {
            return Err("bad inode");
        }
        let inode = self.inode(idx);
        if inode[I_USED] == 0 {
            return Err("not found");
        }
        let total = le_u32(inode, I_BLOCKS) as usize;
        let direct = total.min(DIRECT_BLOCKS);
        let mut blocks = [0u32; DIRECT_BLOCKS];
        for (i, b) in blocks.iter_mut().take(direct).enumerate() {
            *b = le_u32(inode, I_BLOCK0 + i * 4);
        }
        Ok((
            inode[I_KIND],
            le_u32(inode, I_SIZE) as usize,
            total as u32,
            blocks,
            le_u32(inode, I_INDIRECT),
        ))
    }

    /// Права и владелец узла.
    fn inode_owner(&self, idx: u32) -> (u16, u16, u16) {
        let inode = self.inode(idx);
        (
            u16::from_le_bytes([inode[I_MODE], inode[I_MODE + 1]]),
            u16::from_le_bytes([inode[I_UID], inode[I_UID + 1]]),
            u16::from_le_bytes([inode[I_GID], inode[I_GID + 1]]),
        )
    }

    /// Записывает массив косвенных указателей в блок.
    fn store_indirect(&mut self, block: u32) -> Result<(), &'static str> {
        for i in 0..INDIRECT_POINTERS {
            put_u32(&mut self.blk, i * 4, self.indirect[i]);
        }
        self.write_block(block as u64)
    }

    /// Читает косвенный блок файла в массив.
    fn load_indirect(&mut self, block: u32) -> Result<(), &'static str> {
        self.read_block(block as u64)?;
        for i in 0..INDIRECT_POINTERS {
            self.indirect[i] = le_u32(&self.blk, i * 4);
        }
        Ok(())
    }

    fn read_block(&mut self, block: u64) -> Result<(), &'static str> {
        virtio_blk::read_block(block * SECTORS_PER_BLOCK, &mut self.blk)
    }

    fn write_block(&mut self, block: u64) -> Result<(), &'static str> {
        virtio_blk::write_block(block * SECTORS_PER_BLOCK, &self.blk)
    }

    fn load_table(&mut self) -> Result<(), &'static str> {
        if self.table_valid {
            return Ok(());
        }
        for block in 0..TABLE_BLOCKS {
            self.read_block(TABLE_BLOCK + block)?;
            let base = block as usize * BLOCK_SIZE;
            self.table[base..base + BLOCK_SIZE].copy_from_slice(&self.blk);
        }
        self.table_valid = true;
        Ok(())
    }

    fn write_journal_header(&mut self, state: u32, seq: u64, sum: u32) -> Result<(), &'static str> {
        self.blk.fill(0);
        self.blk[..4].copy_from_slice(&JNL_MAGIC);
        put_u32(&mut self.blk, 4, state);
        put_u64(&mut self.blk, 8, seq);
        put_u32(&mut self.blk, 16, TABLE_BLOCKS as u32);
        put_u32(&mut self.blk, 20, sum);
        self.write_block(JOURNAL_BLOCK)?;
        virtio_blk::flush()
    }

    fn store_table(&mut self) -> Result<(), &'static str> {
        let next_seq = self.journal_seq + 1;
        // 1. Stage inode table blocks into journal payload slots
        for block in 0..TABLE_BLOCKS {
            let base = block as usize * BLOCK_SIZE;
            self.blk.copy_from_slice(&self.table[base..base + BLOCK_SIZE]);
            self.write_block(JOURNAL_DATA_START + block)?;
        }
        virtio_blk::flush()?;

        // 2. Commit journal header with checksum over header[0..20] + table payload
        let mut hdr = [0u8; 20];
        hdr[..4].copy_from_slice(&JNL_MAGIC);
        put_u32(&mut hdr, 4, JNL_COMMITTED);
        put_u64(&mut hdr, 8, next_seq);
        put_u32(&mut hdr, 16, TABLE_BLOCKS as u32);
        let sum = journal_checksum(&hdr, &self.table);
        self.write_journal_header(JNL_COMMITTED, next_seq, sum)?;

        // 3. Checkpoint to home inode table blocks
        for block in 0..TABLE_BLOCKS {
            let base = block as usize * BLOCK_SIZE;
            self.blk.copy_from_slice(&self.table[base..base + BLOCK_SIZE]);
            self.write_block(TABLE_BLOCK + block)?;
        }
        virtio_blk::flush()?;

        // 4. Mark journal clean
        self.write_journal_header(JNL_CLEAN, next_seq, 0)?;
        self.journal_seq = next_seq;
        Ok(())
    }

    fn replay_journal(&mut self) -> Result<bool, &'static str> {
        self.read_block(JOURNAL_BLOCK)?;
        if self.blk[..4] != JNL_MAGIC {
            return Ok(false);
        }
        let state = le_u32(&self.blk, 4);
        let seq = le_u64(&self.blk, 8);
        let count = le_u32(&self.blk, 16);
        let expected_sum = le_u32(&self.blk, 20);
        if state != JNL_COMMITTED || count != TABLE_BLOCKS as u32 {
            return Ok(false);
        }

        let mut hdr = [0u8; 20];
        hdr.copy_from_slice(&self.blk[..20]);

        for block in 0..TABLE_BLOCKS {
            self.read_block(JOURNAL_DATA_START + block)?;
            let base = block as usize * BLOCK_SIZE;
            self.table[base..base + BLOCK_SIZE].copy_from_slice(&self.blk);
        }

        let actual_sum = journal_checksum(&hdr, &self.table);
        let replayed = if actual_sum == expected_sum {
            for block in 0..TABLE_BLOCKS {
                let base = block as usize * BLOCK_SIZE;
                self.blk.copy_from_slice(&self.table[base..base + BLOCK_SIZE]);
                self.write_block(TABLE_BLOCK + block)?;
            }
            virtio_blk::flush()?;
            self.table_valid = true;
            self.journal_seq = seq;
            true
        } else {
            self.table_valid = false;
            false
        };

        self.write_journal_header(JNL_CLEAN, seq, 0)?;
        Ok(replayed)
    }

    fn used_bitmap(
        &mut self,
        skip: Option<u32>,
    ) -> Result<[u64; MAX_BLOCKS as usize / 64], &'static str> {
        let mut bitmap = [0u64; MAX_BLOCKS as usize / 64];
        for idx in 0..INODE_COUNT {
            if Some(idx) == skip {
                continue;
            }
            let mut inode = [0u8; INODE_SIZE];
            inode.copy_from_slice(self.inode(idx));
            if inode[I_USED] == 0 {
                continue;
            }
            let count = le_u32(&inode, I_BLOCKS) as usize;
            let direct = count.min(DIRECT_BLOCKS);
            for i in 0..direct {
                mark(&mut bitmap, le_u32(&inode, I_BLOCK0 + i * 4));
            }
            let indirect = le_u32(&inode, I_INDIRECT);
            if indirect != 0 {
                mark(&mut bitmap, indirect);
                let extra = count.saturating_sub(DIRECT_BLOCKS);
                if extra > 0 {
                    self.read_block(indirect as u64)?;
                    for i in 0..extra.min(INDIRECT_POINTERS) {
                        mark(&mut bitmap, le_u32(&self.blk, i * 4));
                    }
                }
            }
        }
        Ok(bitmap)
    }

    fn alloc_block(
        &mut self,
        bitmap: &mut [u64; MAX_BLOCKS as usize / 64],
        hint: &mut u64,
    ) -> Result<u32, &'static str> {
        let mut candidate = *hint;
        while candidate < self.total_blocks {
            let b = candidate as usize;
            if (bitmap[b / 64] & (1u64 << (b % 64))) == 0 {
                bitmap[b / 64] |= 1u64 << (b % 64);
                *hint = candidate + 1;
                return Ok(candidate as u32);
            }
            candidate += 1;
        }
        Err("RUSTFS: not enough free space")
    }

    fn alloc_inode(&mut self) -> Option<u32> {
        (0..INODE_COUNT).find(|&i| self.inode(i)[I_USED] == 0)
    }

    /// Ищет компонент `name` в каталоге `dir`.
    fn dir_lookup(&mut self, dir: u32, name: &str) -> Result<u32, &'static str> {
        let (kind, _, count, blocks, _) = self.inode_meta(dir)?;
        if kind != KIND_DIR {
            return Err("not a directory");
        }
        let dir_blocks = (count as usize).min(DIRECT_BLOCKS);
        let want = name.as_bytes();
        for i in 0..dir_blocks {
            self.read_block(blocks[i] as u64)?;
            for e in 0..ENTRIES_PER_BLOCK {
                let off = e * ENTRY_SIZE;
                if self.blk[off + E_USED] == 0 {
                    continue;
                }
                let len = u16::from_le_bytes([self.blk[off + E_NAMELEN], self.blk[off + E_NAMELEN + 1]])
                    as usize;
                if len == want.len() && &self.blk[off + E_NAME..off + E_NAME + len] == want {
                    return Ok(le_u32(&self.blk, off + E_INODE));
                }
            }
        }
        Err("not found")
    }

    /// Разрешает путь в номер inode. Пустая строка — корень.
    fn resolve(&mut self, path: &str) -> Result<u32, &'static str> {
        let mut inode = ROOT_INODE;
        let mut depth = 0;
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            depth += 1;
            if depth > MAX_DEPTH {
                return Err("path too deep");
            }
            inode = self.dir_lookup(inode, comp)?;
        }
        Ok(inode)
    }

    /// Добавляет запись `name -> inode` в каталог. При нехватке места выделяет
    /// новый блок каталога.
    fn dir_link(&mut self, dir: u32, name: &str, inode: u32, kind: u8) -> Result<(), &'static str> {
        let want = name.as_bytes();
        let (dk, dsize, count, mut blocks, _) = self.inode_meta(dir)?;
        if dk != KIND_DIR {
            return Err("not a directory");
        }

        let mut bitmap = self.used_bitmap(None)?;
        for i in 0..count as usize {
            self.read_block(blocks[i] as u64)?;
            for e in 0..ENTRIES_PER_BLOCK {
                let off = e * ENTRY_SIZE;
                if self.blk[off + E_USED] == 0 {
                    self.blk[off + E_USED] = 1;
                    self.blk[off + E_KIND] = kind;
                    put_u16(&mut self.blk, off + E_NAMELEN, want.len() as u16);
                    put_u32(&mut self.blk, off + E_INODE, inode);
                    self.blk[off + E_NAME..off + E_NAME + want.len()].copy_from_slice(want);
                    let block = blocks[i] as u64;
                    return self.write_block(block);
                }
            }
        }

        // Свободных записей нет — расширяем каталог.
        if count as usize >= DIRECT_BLOCKS {
            return Err("RUSTFS: directory is full");
        }
        let mut hint = DATA_START;
        let new_block = self.alloc_block(&mut bitmap, &mut hint)?;
        self.blk.fill(0);
        self.blk[E_USED] = 1;
        self.blk[E_KIND] = kind;
        put_u16(&mut self.blk, E_NAMELEN, want.len() as u16);
        put_u32(&mut self.blk, E_INODE, inode);
        self.blk[E_NAME..E_NAME + want.len()].copy_from_slice(want);
        self.write_block(new_block as u64)?;

        blocks[count as usize] = new_block;
        let new_size = dsize + BLOCK_SIZE;
        let inode_ref = self.inode_mut(dir);
        put_u32(inode_ref, I_SIZE, new_size as u32);
        put_u32(inode_ref, I_BLOCKS, count + 1);
        put_u32(inode_ref, I_BLOCK0 + count as usize * 4, new_block);
        Ok(())
    }

    /// Удаляет запись из каталога. Возвращает номер inode.
    fn dir_unlink(&mut self, dir: u32, name: &str) -> Result<u32, &'static str> {
        let want = name.as_bytes();
        let (dk, _, count, blocks, _) = self.inode_meta(dir)?;
        if dk != KIND_DIR {
            return Err("not a directory");
        }
        let dir_blocks = (count as usize).min(DIRECT_BLOCKS);
        for i in 0..dir_blocks {
            self.read_block(blocks[i] as u64)?;
            for e in 0..ENTRIES_PER_BLOCK {
                let off = e * ENTRY_SIZE;
                if self.blk[off + E_USED] == 0 {
                    continue;
                }
                let len = u16::from_le_bytes([self.blk[off + E_NAMELEN], self.blk[off + E_NAMELEN + 1]])
                    as usize;
                if len == want.len() && &self.blk[off + E_NAME..off + E_NAME + len] == want {
                    let inode = le_u32(&self.blk, off + E_INODE);
                    self.blk[off..off + ENTRY_SIZE].fill(0);
                    self.write_block(blocks[i] as u64)?;
                    return Ok(inode);
                }
            }
        }
        Err("not found")
    }
}

static FS: IrqSpinLock<DiskFsState> = IrqSpinLock::new(DiskFsState::new());

fn mark(bitmap: &mut [u64; MAX_BLOCKS as usize / 64], blk: u32) {
    let b = blk as usize;
    if b < MAX_BLOCKS as usize {
        bitmap[b / 64] |= 1u64 << (b % 64);
    }
}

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

fn journal_checksum(hdr: &[u8], payload: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in hdr.iter().chain(payload.iter()) {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Нормализует путь: без ведущего '/', без пустых компонентов.
pub fn normalize(path: &str) -> Option<&str> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Some("");
    }
    if trimmed.split('/').any(|c| c.is_empty()) {
        return None;
    }
    if trimmed.split('/').any(|c| c.len() > MAX_NAME) {
        return None;
    }
    Some(trimmed)
}

pub fn is_mounted() -> bool {
    FS.lock().mounted
}

pub fn format() -> Result<Info, &'static str> {
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let total_blocks = (virtio_blk::capacity_sectors() / SECTORS_PER_BLOCK).min(MAX_BLOCKS);
    if total_blocks <= DATA_START + 1 {
        return Err("disk too small for RUSTFS");
    }

    let mut fs = FS.lock();
    fs.blk.fill(0);
    fs.blk[..8].copy_from_slice(&MAGIC);
    put_u32(&mut fs.blk, SB_VERSION, VERSION);
    put_u32(&mut fs.blk, SB_INODES, INODE_COUNT);
    put_u64(&mut fs.blk, SB_TOTAL, total_blocks);
    put_u64(&mut fs.blk, SB_DATA_START, DATA_START);
    put_u32(&mut fs.blk, SB_ROOT, ROOT_INODE);
    let sum = checksum(&fs.blk[..SB_CHECKED]);
    put_u32(&mut fs.blk, SB_CHECKSUM, sum);
    fs.write_block(0)?;

    fs.journal_seq = 0;
    fs.write_journal_header(JNL_CLEAN, 0, 0)?;
    fs.table.fill(0);
    fs.table_valid = true;
    fs.store_table()?;

    // Корневой каталог занимает первый блок данных.
    fs.blk.fill(0);
    fs.write_block(DATA_START)?;
    let root = fs.inode_mut(ROOT_INODE);
    root[I_USED] = 1;
    root[I_KIND] = KIND_DIR;
    put_u16(root, I_MODE, 0o755);
    put_u16(root, I_UID, 0);
    put_u16(root, I_GID, 0);
    put_u32(root, I_SIZE, BLOCK_SIZE as u32);
    put_u32(root, I_BLOCKS, 1);
    put_u32(root, I_BLOCK0, DATA_START as u32);
    fs.store_table()?;
    virtio_blk::flush()?;

    fs.mounted = true;
    fs.total_blocks = total_blocks;
    Ok(Info {
        total_blocks,
        used_blocks: 1,
        files: 0,
    })
}

pub fn mount() -> Result<Info, &'static str> {
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let capacity_blocks = virtio_blk::capacity_sectors() / SECTORS_PER_BLOCK;
    let mut fs = FS.lock();
    fs.read_block(0)?;
    if fs.blk[..8] != MAGIC {
        return Err("no RUSTFS superblock (run mkfs)");
    }
    if le_u32(&fs.blk, SB_VERSION) != VERSION {
        return Err("unsupported RUSTFS version");
    }
    if le_u32(&fs.blk, SB_INODES) != INODE_COUNT {
        return Err("inode count mismatch");
    }
    let total_blocks = le_u64(&fs.blk, SB_TOTAL);
    if total_blocks <= DATA_START
        || total_blocks > capacity_blocks
        || total_blocks > MAX_BLOCKS
        || le_u64(&fs.blk, SB_DATA_START) != DATA_START
        || le_u32(&fs.blk, SB_ROOT) != ROOT_INODE
    {
        return Err("corrupt RUSTFS superblock");
    }
    if checksum(&fs.blk[..SB_CHECKED]) != le_u32(&fs.blk, SB_CHECKSUM) {
        return Err("RUSTFS superblock checksum mismatch");
    }

    fs.table_valid = false;
    if fs.replay_journal()? {
        crate::pr_info!("diskfs: replayed committed WAL journal transaction");
    }
    fs.load_table()?;
    if fs.inode(ROOT_INODE)[I_USED] == 0 || fs.inode(ROOT_INODE)[I_KIND] != KIND_DIR {
        return Err("corrupt RUSTFS root directory");
    }
    let bitmap = fs.used_bitmap(None)?;
    let used_blocks = bitmap.iter().map(|w| w.count_ones() as u64).sum();
    // Корневой inode — не пользовательский файл, его не считаем.
    let files = (1..INODE_COUNT).filter(|&i| fs.inode(i)[I_USED] != 0).count();

    fs.mounted = true;
    fs.total_blocks = total_blocks;
    Ok(Info {
        total_blocks,
        used_blocks,
        files,
    })
}

fn split_parent(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => ("", path),
    }
}

/// Создаёт файл или полностью заменяет его содержимое.
pub fn write_file(path: &str, data: &[u8], kind: FileKind) -> Result<(), &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if path.is_empty() {
        return Err("empty path");
    }
    if data.len() > MAX_FILE_SIZE {
        return Err("file too large for RUSTFS");
    }
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }

    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;

    let (parent_path, name) = split_parent(path);
    let parent = fs.resolve(parent_path)?;
    let existing = fs.dir_lookup(parent, name).ok();
    let previous_owner = existing.map(|idx| fs.inode_owner(idx));
    let inode_idx = match existing {
        Some(idx) => idx,
        None => match fs.alloc_inode() {
            Some(idx) => idx,
            None => return Err("RUSTFS is full (64 inodes max)"),
        },
    };
    if let Some(idx) = existing {
        let kind_now = fs.inode(idx)[I_KIND];
        if kind_now == KIND_DIR {
            return Err("is a directory");
        }
    }

    let needed = data.len().div_ceil(BLOCK_SIZE);
    let mut bitmap = fs.used_bitmap(Some(inode_idx))?;
    let mut hint = DATA_START;
    let mut blocks = [0u32; DIRECT_BLOCKS];
    let direct = needed.min(DIRECT_BLOCKS);
    for slot in blocks.iter_mut().take(direct) {
        *slot = fs.alloc_block(&mut bitmap, &mut hint)?;
    }
    let mut indirect_block = 0u32;
    let mut extra = [0u32; INDIRECT_POINTERS];
    if needed > DIRECT_BLOCKS {
        indirect_block = fs.alloc_block(&mut bitmap, &mut hint)?;
        for slot in extra.iter_mut().take(needed - DIRECT_BLOCKS) {
            *slot = fs.alloc_block(&mut bitmap, &mut hint)?;
        }
    }

    for i in 0..needed {
        let start = i * BLOCK_SIZE;
        let end = (start + BLOCK_SIZE).min(data.len());
        fs.blk[..end - start].copy_from_slice(&data[start..end]);
        fs.blk[end - start..].fill(0);
        let blk = if i < DIRECT_BLOCKS {
            blocks[i]
        } else {
            extra[i - DIRECT_BLOCKS]
        };
        fs.write_block(blk as u64)?;
    }
    if indirect_block != 0 {
        fs.indirect = extra;
        fs.store_indirect(indirect_block)?;
    }

    let kind_byte = match kind {
        FileKind::Text => KIND_TEXT,
        FileKind::Binary => KIND_BINARY,
    };
    let inode = fs.inode_mut(inode_idx);
    inode.fill(0);
    inode[I_USED] = 1;
    inode[I_KIND] = kind_byte;
    // Перезапись сохраняет владельца и права: иначе запись в чужой файл
    // передавала бы его записавшему.
    match previous_owner {
        Some((mode, uid, gid)) => {
            put_u16(inode, I_MODE, mode);
            put_u16(inode, I_UID, uid);
            put_u16(inode, I_GID, gid);
        }
        None => {
            let mode = match kind {
                FileKind::Binary => 0o755,
                FileKind::Text => 0o644,
            };
            put_u16(inode, I_MODE, mode);
            put_u16(inode, I_UID, crate::kernel::sched::current_uid());
            put_u16(inode, I_GID, crate::kernel::sched::current_gid());
        }
    }
    put_u16(inode, I_NAMELEN, name.len() as u16);
    inode[I_NAME..I_NAME + name.len()].copy_from_slice(name.as_bytes());
    put_u32(inode, I_SIZE, data.len() as u32);
    put_u32(inode, I_BLOCKS, needed as u32);
    put_u32(inode, I_INDIRECT, indirect_block);
    for i in 0..direct {
        put_u32(inode, I_BLOCK0 + i * 4, blocks[i]);
    }

    if existing.is_none() {
        fs.dir_link(parent, name, inode_idx, kind_byte)?;
    }
    fs.store_table()?;
    virtio_blk::flush()?;
    Ok(())
}

pub fn mkdir(path: &str) -> Result<(), &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if path.is_empty() {
        return Err("empty path");
    }
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }

    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;

    let (parent_path, name) = split_parent(path);
    let parent = fs.resolve(parent_path)?;
    if fs.dir_lookup(parent, name).is_ok() {
        return Err("already exists");
    }
    let Some(inode_idx) = fs.alloc_inode() else {
        return Err("RUSTFS is full (64 inodes max)");
    };

    let mut bitmap = fs.used_bitmap(None)?;
    let mut hint = DATA_START;
    let block = fs.alloc_block(&mut bitmap, &mut hint)?;
    fs.blk.fill(0);
    fs.write_block(block as u64)?;

    let inode = fs.inode_mut(inode_idx);
    inode.fill(0);
    inode[I_USED] = 1;
    inode[I_KIND] = KIND_DIR;
    put_u16(inode, I_MODE, 0o755);
    put_u16(inode, I_UID, crate::kernel::sched::current_uid());
    put_u16(inode, I_GID, crate::kernel::sched::current_gid());
    put_u16(inode, I_NAMELEN, name.len() as u16);
    inode[I_NAME..I_NAME + name.len()].copy_from_slice(name.as_bytes());
    put_u32(inode, I_SIZE, BLOCK_SIZE as u32);
    put_u32(inode, I_BLOCKS, 1);
    put_u32(inode, I_BLOCK0, block);

    fs.dir_link(parent, name, inode_idx, KIND_DIR)?;
    fs.store_table()?;
    virtio_blk::flush()?;
    Ok(())
}

pub fn read_file(path: &str, out: &mut [u8]) -> Result<(usize, FileKind), &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;

    let idx = fs.resolve(path)?;
    let (kind, size, count, blocks, indirect) = fs.inode_meta(idx)?;
    if kind == KIND_DIR {
        return Err("is a directory");
    }
    if size > out.len() {
        return Err("buffer too small for file");
    }
    if count as usize > MAX_BLOCKS_PER_FILE || size > count as usize * BLOCK_SIZE {
        return Err("corrupt RUSTFS inode");
    }
    if count as usize > DIRECT_BLOCKS {
        if indirect == 0 {
            return Err("corrupt RUSTFS inode");
        }
        fs.load_indirect(indirect)?;
    }
    for i in 0..count as usize {
        let start = i * BLOCK_SIZE;
        if start >= size {
            break;
        }
        let blk = if i < DIRECT_BLOCKS {
            blocks[i]
        } else {
            fs.indirect[i - DIRECT_BLOCKS]
        };
        if blk == 0 {
            return Err("corrupt RUSTFS inode");
        }
        fs.read_block(blk as u64)?;
        let end = (start + BLOCK_SIZE).min(size);
        out[start..end].copy_from_slice(&fs.blk[..end - start]);
    }
    let file_kind = if kind == KIND_BINARY {
        FileKind::Binary
    } else {
        FileKind::Text
    };
    Ok((size, file_kind))
}

/// Метаданные узла: тип, размер, права, владелец.
pub fn stat(path: &str) -> Result<(Kind, usize, u16, u16, u16), &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;
    let idx = fs.resolve(path)?;
    let (kind, size, _, _, _) = fs.inode_meta(idx)?;
    let (mode, uid, gid) = fs.inode_owner(idx);
    Ok((Kind::from_u8(kind), size, mode, uid, gid))
}

/// Читает диапазон файла, не меняя ничего на диске.
pub fn read_at(path: &str, offset: usize, out: &mut [u8]) -> Result<usize, &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;
    let idx = fs.resolve(path)?;
    let (kind, size, count, blocks, indirect) = fs.inode_meta(idx)?;
    if kind == KIND_DIR {
        return Err("is a directory");
    }
    if offset >= size || out.is_empty() {
        return Ok(0);
    }
    if count as usize > MAX_BLOCKS_PER_FILE || size > count as usize * BLOCK_SIZE {
        return Err("corrupt RUSTFS inode");
    }
    if count as usize > DIRECT_BLOCKS {
        if indirect == 0 {
            return Err("corrupt RUSTFS inode");
        }
        fs.load_indirect(indirect)?;
    }
    let want = (size - offset).min(out.len());
    let mut done = 0usize;
    while done < want {
        let pos = offset + done;
        let blk_idx = pos / BLOCK_SIZE;
        if blk_idx >= count as usize {
            break;
        }
        let blk = if blk_idx < DIRECT_BLOCKS {
            blocks[blk_idx]
        } else {
            fs.indirect[blk_idx - DIRECT_BLOCKS]
        };
        if blk == 0 {
            return Err("corrupt RUSTFS inode");
        }
        fs.read_block(blk as u64)?;
        let within = pos % BLOCK_SIZE;
        let chunk = (BLOCK_SIZE - within).min(want - done);
        out[done..done + chunk].copy_from_slice(&fs.blk[within..within + chunk]);
        done += chunk;
    }
    Ok(done)
}

/// Пишет диапазон, при необходимости выделяя блоки. Возвращает число байт.
pub fn write_at(path: &str, offset: usize, data: &[u8]) -> Result<usize, &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if data.is_empty() {
        return Ok(0);
    }
    let end = offset + data.len();
    if end > MAX_FILE_SIZE {
        return Err("file too large for RUSTFS");
    }
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;
    let idx = fs.resolve(path)?;
    let (kind, mut size, mut count, mut blocks, indirect) = fs.inode_meta(idx)?;
    if kind == KIND_DIR {
        return Err("is a directory");
    }

    let need = end.div_ceil(BLOCK_SIZE);
    if need > MAX_BLOCKS_PER_FILE {
        return Err("file too large for RUSTFS");
    }

    let mut indirect_block = indirect;
    let mut extra = [0u32; INDIRECT_POINTERS];
    if indirect_block != 0 {
        fs.load_indirect(indirect_block)?;
        extra = fs.indirect;
    }

    if need > count as usize {
        let mut bitmap = fs.used_bitmap(Some(idx))?;
        let mut hint = DATA_START;
        let old = count as usize;
        // Прямые блоки.
        let direct_old = old.min(DIRECT_BLOCKS);
        let direct_new = need.min(DIRECT_BLOCKS);
        for slot in blocks.iter_mut().take(direct_new).skip(direct_old) {
            let block = fs.alloc_block(&mut bitmap, &mut hint)?;
            *slot = block;
            fs.blk.fill(0);
            fs.write_block(block as u64)?;
        }
        // Косвенные блоки.
        if need > DIRECT_BLOCKS {
            if indirect_block == 0 {
                indirect_block = fs.alloc_block(&mut bitmap, &mut hint)?;
                fs.blk.fill(0);
                fs.write_block(indirect_block as u64)?;
            }
            let extra_old = old.saturating_sub(DIRECT_BLOCKS);
            let extra_new = need - DIRECT_BLOCKS;
            for slot in extra.iter_mut().take(extra_new).skip(extra_old) {
                let block = fs.alloc_block(&mut bitmap, &mut hint)?;
                *slot = block;
                fs.blk.fill(0);
                fs.write_block(block as u64)?;
            }
        }
        count = need as u32;
    }

    let mut done = 0usize;
    while done < data.len() {
        let pos = offset + done;
        let blk_idx = pos / BLOCK_SIZE;
        let blk = if blk_idx < DIRECT_BLOCKS {
            blocks[blk_idx]
        } else {
            extra[blk_idx - DIRECT_BLOCKS]
        };
        if blk == 0 {
            return Err("corrupt RUSTFS inode");
        }
        fs.read_block(blk as u64)?;
        let within = pos % BLOCK_SIZE;
        let chunk = (BLOCK_SIZE - within).min(data.len() - done);
        fs.blk[within..within + chunk].copy_from_slice(&data[done..done + chunk]);
        fs.write_block(blk as u64)?;
        done += chunk;
    }

    if indirect_block != 0 {
        fs.indirect = extra;
        fs.store_indirect(indirect_block)?;
    }

    if end > size {
        size = end;
    }
    let inode = fs.inode_mut(idx);
    put_u32(inode, I_SIZE, size as u32);
    put_u32(inode, I_BLOCKS, count);
    put_u32(inode, I_INDIRECT, indirect_block);
    let direct = (count as usize).min(DIRECT_BLOCKS);
    for i in 0..direct {
        put_u32(inode, I_BLOCK0 + i * 4, blocks[i]);
    }
    fs.store_table()?;
    virtio_blk::flush()?;
    Ok(data.len())
}

/// Меняет mode узла. Право менять проверяет вызывающий.
pub fn chmod(path: &str, mode: u16) -> Result<(), &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;
    let idx = fs.resolve(path)?;
    {
        let inode = fs.inode_mut(idx);
        put_u16(inode, I_MODE, mode & 0o7777);
    }
    fs.store_table()?;
    virtio_blk::flush()?;
    Ok(())
}

pub fn remove(path: &str) -> Result<(), &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if path.is_empty() {
        return Err("cannot remove root");
    }
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;

    let (parent_path, name) = split_parent(path);
    let parent = fs.resolve(parent_path)?;
    let idx = fs.dir_lookup(parent, name)?;

    let (kind, _, count, blocks, _) = fs.inode_meta(idx)?;
    if kind == KIND_DIR {
        let dir_blocks = (count as usize).min(DIRECT_BLOCKS);
        for i in 0..dir_blocks {
            fs.read_block(blocks[i] as u64)?;
            for e in 0..ENTRIES_PER_BLOCK {
                if fs.blk[e * ENTRY_SIZE + E_USED] != 0 {
                    return Err("directory not empty");
                }
            }
        }
    }

    fs.dir_unlink(parent, name)?;
    fs.inode_mut(idx).fill(0);
    fs.store_table()?;
    virtio_blk::flush()?;
    Ok(())
}

/// Читает каталог. Пустой путь — корень.
pub fn list_dir(path: &str, out: &mut [Entry]) -> Result<usize, &'static str> {
    let Some(path) = normalize(path) else {
        return Err("invalid path");
    };
    if !virtio_blk::is_ready() {
        return Err("no block device");
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return Err("not mounted");
    }
    fs.load_table()?;

    let idx = fs.resolve(path)?;
    let (kind, _, count, blocks, _) = fs.inode_meta(idx)?;
    if kind != KIND_DIR {
        return Err("not a directory");
    }

    let dir_blocks = (count as usize).min(DIRECT_BLOCKS);
    let mut n = 0usize;
    for i in 0..dir_blocks {
        fs.read_block(blocks[i] as u64)?;
        for e in 0..ENTRIES_PER_BLOCK {
            if n >= out.len() {
                return Ok(n);
            }
            let off = e * ENTRY_SIZE;
            if fs.blk[off + E_USED] == 0 {
                continue;
            }
            let len = u16::from_le_bytes([fs.blk[off + E_NAMELEN], fs.blk[off + E_NAMELEN + 1]])
                as usize;
            let len = len.min(MAX_NAME);
            let entry_inode = le_u32(&fs.blk, off + E_INODE);
            out[n].name[..len].copy_from_slice(&fs.blk[off + E_NAME..off + E_NAME + len]);
            out[n].name_len = len;
            out[n].kind = Kind::from_u8(fs.blk[off + E_KIND]);
            out[n].size = fs
                .inode_meta(entry_inode)
                .map(|(_, size, _, _, _)| size)
                .unwrap_or(0);
            n += 1;
        }
    }
    Ok(n)
}

pub fn info() -> Option<Info> {
    if !virtio_blk::is_ready() {
        return None;
    }
    let mut fs = FS.lock();
    if !fs.mounted {
        return None;
    }
    fs.load_table().ok()?;
    let bitmap = fs.used_bitmap(None).ok()?;
    Some(Info {
        total_blocks: fs.total_blocks,
        used_blocks: bitmap.iter().map(|w| w.count_ones() as u64).sum(),
        files: (1..INODE_COUNT).filter(|&i| fs.inode(i)[I_USED] != 0).count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_normalization_rejects_bad_input() {
        assert_eq!(normalize("note"), Some("note"));
        assert_eq!(normalize("docs/readme"), Some("docs/readme"));
        assert_eq!(normalize("/docs/readme/"), Some("docs/readme"));
        assert_eq!(normalize(""), Some(""));
        assert_eq!(normalize("a//b"), None);
        assert_eq!(normalize(&"x".repeat(33)), None);
        assert_eq!(normalize("a/".repeat(1).as_str()), Some("a"));
    }

    #[test]
    fn parent_split_handles_root_and_nested() {
        assert_eq!(split_parent("note"), ("", "note"));
        assert_eq!(split_parent("docs/readme"), ("docs", "readme"));
        assert_eq!(split_parent("a/b/c"), ("a/b", "c"));
    }

    #[test]
    fn dir_entries_fit_the_block() {
        assert!(ENTRIES_PER_BLOCK * ENTRY_SIZE <= BLOCK_SIZE);
        assert_eq!(ENTRY_SIZE, 40);
        assert_eq!(TABLE_BYTES % BLOCK_SIZE, 0);
        assert_eq!(DATA_START, TABLE_BLOCK + TABLE_BLOCKS + JOURNAL_BLOCKS);
    }

    #[test]
    fn superblock_checksum_detects_damage() {
        let mut sb = [0u8; BLOCK_SIZE];
        sb[..8].copy_from_slice(&MAGIC);
        put_u32(&mut sb, SB_VERSION, VERSION);
        put_u32(&mut sb, SB_INODES, INODE_COUNT);
        put_u64(&mut sb, SB_TOTAL, 512);
        put_u64(&mut sb, SB_DATA_START, DATA_START);
        let sum = checksum(&sb[..SB_CHECKED]);
        put_u32(&mut sb, SB_CHECKSUM, sum);
        assert_eq!(checksum(&sb[..SB_CHECKED]), le_u32(&sb, SB_CHECKSUM));
        sb[SB_TOTAL] ^= 0xFF;
        assert_ne!(checksum(&sb[..SB_CHECKED]), le_u32(&sb, SB_CHECKSUM));
    }
}
