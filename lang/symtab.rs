use crate::arch::x86_64::{io, pit};
use crate::drivers::vga;
use crate::fs::ramfs;
use crate::kernel::sched;
use crate::mm::{kmalloc, pmm};

const MAX_SYMS: usize = 64;
const MAX_SYM_NAME: usize = 32;

#[derive(Copy, Clone)]
pub struct Symbol {
    used: bool,
    name: [u8; MAX_SYM_NAME],
    name_len: usize,
    pub addr: u64,
}

impl Symbol {
    const fn empty() -> Self {
        Self {
            used: false,
            name: [0; MAX_SYM_NAME],
            name_len: 0,
            addr: 0,
        }
    }
}

static mut SYMTAB: [Symbol; MAX_SYMS] = [Symbol::empty(); MAX_SYMS];

pub fn register(name: &str, addr: u64) {
    let nb = name.as_bytes();
    if nb.is_empty() || nb.len() > MAX_SYM_NAME {
        return;
    }
    unsafe {
        // Update if exists
        for s in SYMTAB.iter_mut() {
            if s.used && s.name_len == nb.len() && &s.name[..s.name_len] == nb {
                s.addr = addr;
                return;
            }
        }
        for s in SYMTAB.iter_mut() {
            if !s.used {
                s.used = true;
                s.name[..nb.len()].copy_from_slice(nb);
                s.name_len = nb.len();
                s.addr = addr;
                return;
            }
        }
    }
}

pub fn lookup(name: &str) -> Option<u64> {
    let nb = name.as_bytes();
    unsafe {
        for s in SYMTAB.iter() {
            if s.used && s.name_len == nb.len() && &s.name[..s.name_len] == nb {
                return Some(s.addr);
            }
        }
    }
    None
}

// Kernel API functions exposed to SparkC JIT & binaries
extern "C" fn api_print(val: i64) -> i64 {
    crate::printk!("{}\n", val);
    0
}

extern "C" fn api_putc(ch: i64) -> i64 {
    crate::printk!("{}", (ch as u8) as char);
    0
}

extern "C" fn api_ticks() -> i64 {
    pit::jiffies() as i64
}

extern "C" fn api_sleep(ms: i64) -> i64 {
    let target = pit::jiffies() + ((ms.max(0) as u64) / 10);
    while pit::jiffies() < target {
        unsafe { io::hlt(); }
    }
    0
}

extern "C" fn api_clear() -> i64 {
    vga::clear();
    0
}

extern "C" fn api_ls() -> i64 {
    ramfs::list_files();
    0
}

extern "C" fn api_tasks() -> i64 {
    sched::ps_dump();
    0
}

extern "C" fn api_mem() -> i64 {
    let (total_kb, free_kb) = pmm::stats();
    let (h_used, h_free) = kmalloc::stats();
    crate::printk!(
        "PMM: {} KB free / {} KB total | Heap: {} B used / {} B free\n",
        free_kb, total_kb, h_used, h_free
    );
    0
}

extern "C" fn api_reboot() -> i64 {
    unsafe { io::reboot_8042(); }
}

pub fn init() {
    register("print", api_print as *const () as u64);
    register("putc", api_putc as *const () as u64);
    register("ticks", api_ticks as *const () as u64);
    register("sleep", api_sleep as *const () as u64);
    register("clear", api_clear as *const () as u64);
    register("ls", api_ls as *const () as u64);
    register("tasks", api_tasks as *const () as u64);
    register("mem", api_mem as *const () as u64);
    register("reboot", api_reboot as *const () as u64);
}
