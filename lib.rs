#![no_std]
#![allow(dead_code)]

use core::panic::PanicInfo;

pub mod abi {
    include!("abi.rs");
}

pub mod perm {
    include!("perm.rs");
}

pub mod sysconf {
    include!("build/sysconf_gen.rs");
}

pub mod arch {
    pub mod x86_64 {
        pub mod gdt;
        pub mod idt;
        pub mod io;
        pub mod pic;
        pub mod pit;
    }
}

pub mod drivers {
    pub mod keyboard;
    pub mod mouse;
    pub mod fb;
    pub mod pci;
    pub mod virtio_blk;
    pub mod virtio_net;
    pub mod serial;
    pub mod tty;
    pub mod vga;
}

pub mod fs {
    pub mod diskfs;
    pub mod mount;
    pub mod path;
    pub mod ramfs;
    pub mod root;
}

pub mod init {
    pub mod main;
    pub mod shell;
}

pub mod kernel {
    pub mod elf;
    pub mod exec;
    pub mod kstack;
    pub mod pipe;
    pub mod printk;
    pub mod sched;
    pub mod sync;
    pub mod vfs;
}

pub mod net;

pub mod mm {
    pub mod kmalloc;
    pub mod mem;
    pub mod pmm;
    pub mod vmm;
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    unsafe {
        arch::x86_64::io::cli();
        // Если рабочий стол владел экраном, паника должна быть видна в тексте.
        drivers::fb::force_restore_text();
    }
    eprintk!("\n[KERNEL PANIC] {}\n", info);
    loop {
        unsafe {
            arch::x86_64::io::cli();
            arch::x86_64::io::hlt();
        }
    }
}
