//! usectest — проверяет, что опасные вызовы отклоняются для чужого процесса.
//!
//! Запускается из терминала рабочего стола. Владелец дисплея — рабочий стол,
//! поэтому FB_MAP/FB_RESTORE должны вернуть -EPERM, а гигантский SCREEN_BLIT —
//! -EINVAL, не читая память ядра.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

fn show(label: &str, v: i64) {
    print(label);
    print_i64(v);
    print("\n");
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    // count = 2^63: раньше count*2 переполнялся и ядро читало произвольную
    // физическую память как массив ячеек VGA.
    let packed = 0u64; // x=0,y=0,w=0,h=0
    let r1 = syscall4(SYS_SCREEN, SCREEN_BLIT, packed, 0x100000, 1u64 << 63);
    show("screen_blit_huge=", r1);

    // LFB можно отображать только по FB_VA и только владельцу дисплея.
    let r2 = syscall3(SYS_FB, FB_MAP, 0x5000_0000, 0);
    show("fb_map_badva=", r2);

    // Чужой процесс не должен уметь вернуть текстовый режим.
    let r3 = syscall3(SYS_FB, FB_RESTORE, 0, 0);
    show("fb_restore=", r3);

    // kill(pid, 0) — проверка существования, а не SIGTERM.
    let r4 = syscall3(SYS_KILL, 1, 0, 0);
    show("kill_probe_init=", r4);

    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
