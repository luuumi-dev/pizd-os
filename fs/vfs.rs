use crate::arch::x86_64::pit;
use crate::mm::{kmalloc, pmm};

pub fn list_root() {
    crate::printk!("/etc/hostname\n/proc/version\n/proc/uptime\n/proc/meminfo\n");
}

pub fn cat(path: &str) {
    match path {
        "/etc/hostname" => {
            crate::printk!("rustix\n");
        }
        "/proc/version" => {
            crate::printk!("Linux-like Rustix version 0.1.0-mvp (rustc 1.100.0) #1 SMP PREEMPT x86_64\n");
        }
        "/proc/uptime" => {
            let j = pit::jiffies();
            crate::printk!("{}.{:02} 0.00\n", j / 100, j % 100);
        }
        "/proc/meminfo" => {
            let (total_kb, free_kb) = pmm::stats();
            let (h_used, h_free) = kmalloc::stats();
            crate::printk!("MemTotal:     {:>8} kB\n", total_kb);
            crate::printk!("MemFree:      {:>8} kB\n", free_kb);
            crate::printk!("SlabUsed:     {:>8} B\n", h_used);
            crate::printk!("SlabFree:     {:>8} B\n", h_free);
        }
        _ => {
            crate::printk!("cat: {}: No such file or directory\n", path);
        }
    }
}
