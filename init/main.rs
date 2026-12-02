use crate::arch::x86_64::{gdt, idt, io, pic, pit};
use crate::drivers::{serial, vga};
use crate::init::shell;
use crate::kernel::sched;
use crate::mm::{kmalloc, pmm, vmm};

fn kworker_loop() -> ! {
    loop {
        sched::note_idle();
        unsafe { io::hlt(); }
    }
}

fn verify_vmm_selftest() {
    const TEST_VIRT: u64 = 0x4000_0000; // 1 GiB (outside 0..1GiB 2MiB identity map)
    const MAGIC: u64 = 0xDEAD_BEEF_CAFE_BABE;

    let frame = pmm::alloc_frame().expect("vmm selftest: pmm alloc_frame failed");
    vmm::map_page(
        TEST_VIRT,
        frame,
        vmm::PAGE_WRITABLE | vmm::PAGE_NO_EXECUTE,
    )
    .expect("vmm selftest: map_page failed");

    let translated = vmm::translate(TEST_VIRT).expect("vmm selftest: translate failed");
    assert!(translated == frame, "vmm selftest: translate mismatch");

    unsafe {
        let p = TEST_VIRT as *mut u64;
        p.write_volatile(MAGIC);
        assert!(p.read_volatile() == MAGIC, "vmm selftest: readback mismatch");
    }

    let unmapped = vmm::unmap_page(TEST_VIRT).expect("vmm selftest: unmap_page failed");
    assert!(unmapped == frame, "vmm selftest: unmap returned wrong frame");
    assert!(vmm::translate(TEST_VIRT).is_none(), "vmm selftest: still mapped after unmap");
    pmm::free_frame(frame);
}

#[no_mangle]
pub extern "C" fn start_kernel(mb_info_addr: u64) -> ! {
    serial::init();
    vga::init();

    crate::pr_info!(
        "pizd OS (x86_64) booting... [gen={} hash=0x{:016x} host={}]",
        crate::sysconf::GENERATION_ID,
        crate::sysconf::CONFIG_HASH,
        crate::sysconf::HOSTNAME
    );
    let mut rsp_now: u64;
    unsafe { core::arch::asm!("mov {}, rsp", out(reg) rsp_now, options(nomem, nostack)); }
    gdt::init(rsp_now);
    crate::pr_info!("arch/x86_64: GDT + TSS loaded (Ring 3 segments ready)");

    idt::init();
    crate::pr_info!("arch/x86_64: IDT loaded (exceptions + IRQ0/1/12 + int 0x80)");

    pic::init();
    pit::init();
    let mouse_ready = crate::drivers::mouse::init();
    crate::pr_info!("ps2-mouse: {}", if mouse_ready { "ready (IRQ12)" } else { "unavailable" });
    crate::pr_info!("clocksource: PIT initialized at {} Hz", pit::HZ);

    pmm::init(mb_info_addr);
    let (total_kb, free_kb) = pmm::stats();
    crate::pr_info!("mm/pmm: {} KB total, {} KB free", total_kb, free_kb);

    vmm::init();
    verify_vmm_selftest();
    crate::pr_info!(
        "mm/vmm: 4-level paging ready (NX={}, selftest PASS)",
        vmm::nx_supported()
    );

    kmalloc::init();
    let (_, h_free) = kmalloc::stats();
    crate::pr_info!("mm/heap: kmalloc ready ({} bytes)", h_free);

    crate::fs::ramfs::seed();
    crate::pr_info!("fs/ramfs: seeded temporary in-memory store");

    if crate::drivers::virtio_blk::init() {
        crate::pr_info!("virtio-blk: ready ({} sectors)", crate::drivers::virtio_blk::capacity_sectors());
        match crate::fs::diskfs::mount() {
            Ok(info) => crate::pr_info!(
                "fs/diskfs: mounted at /mnt ({} blocks, {} used, {} files)",
                info.total_blocks,
                info.used_blocks,
                info.files
            ),
            Err(e) => crate::pr_info!("fs/diskfs: not mounted: {}", e),
        }
    } else {
        crate::pr_info!("virtio-blk: unavailable; continuing without disk");
    }

    sched::init();
    let _ = sched::spawn("init", shell::run_init);
    let _ = sched::spawn("kworker/0:0", kworker_loop);
    crate::pr_info!("kernel/sched: spawned PID 1 [init] and PID 2 [kworker/0:0]");

    unsafe { io::sti(); }
    crate::pr_info!("kernel: interrupts enabled, entering swapper/0 idle loop");

    loop {
        sched::note_idle();
        unsafe { io::hlt(); }
    }
}
