//! ufb — проверка линейного framebuffer: режим, отображение, пиксели, растр.
//!
//! Программа рисует фон, точечный диск (halftone), линии с точками на концах и
//! панели, затем печатает измерения в последовательный порт и возвращает
//! текстовый режим. Это проверка графического пути, а не рабочий стол.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

const W: usize = 1280;
const H: usize = 800;

const BG: u32 = 0x000C0C0C;
const BASE: u32 = 0x00111111;
const SURFACE: u32 = 0x00181818;
const RAISED: u32 = 0x00222222;
const QUIET: u32 = 0x00383838;
const TEXT: u32 = 0x00EEEEEE;
const MUTED: u32 = 0x00999999;

#[inline(always)]
unsafe fn put(fb: *mut u32, x: usize, y: usize, c: u32) {
    if x < W && y < H {
        fb.add(y * W + x).write_volatile(c);
    }
}

unsafe fn fill(fb: *mut u32, x0: usize, y0: usize, w: usize, h: usize, c: u32) {
    for y in y0..(y0 + h).min(H) {
        let row = fb.add(y * W);
        for x in x0..(x0 + w).min(W) {
            row.add(x).write_volatile(c);
        }
    }
}

unsafe fn hline(fb: *mut u32, x0: usize, x1: usize, y: usize, c: u32) {
    if y >= H {
        return;
    }
    let row = fb.add(y * W);
    for x in x0..x1.min(W) {
        row.add(x).write_volatile(c);
    }
}

unsafe fn vline(fb: *mut u32, x: usize, y0: usize, y1: usize, c: u32) {
    if x >= W {
        return;
    }
    for y in y0..y1.min(H) {
        fb.add(y * W + x).write_volatile(c);
    }
}

unsafe fn dot(fb: *mut u32, x: usize, y: usize, r: usize, c: u32) {
    for dy in 0..=r * 2 {
        for dx in 0..=r * 2 {
            let px = x + dx;
            let py = y + dy;
            if px < W && py < H {
                fb.add(py * W + px).write_volatile(c);
            }
        }
    }
}

/// 4×4 Bayer: упорядоченный растр, дающий предсказуемые точки.
const BAYER: [[u8; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

/// Точечный диск: яркость от бокового света, средние тона — плотностью точек.
unsafe fn dithered_disc(fb: *mut u32, cx: i32, cy: i32, r: i32) {
    let x0 = (cx - r).max(0) as usize;
    let x1 = ((cx + r) as usize).min(W - 1);
    let y0 = (cy - r).max(0) as usize;
    let y1 = ((cy + r) as usize).min(H - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = x as i32 - cx;
            let dy = y as i32 - cy;
            let d2 = dx * dx + dy * dy;
            if d2 > r * r {
                continue;
            }
            let d = libm_sqrt(d2 as u32) as f32;
            let nx = dx as f32 / r as f32;
            let ny = dy as f32 / r as f32;
            // Свет слева-сверху, край темнеет к силуэту.
            let mut light = 0.72 - 0.42 * nx + 0.20 * (-ny);
            let radial = d / r as f32;
            light *= 1.0 - radial * radial * radial * 0.55;
            let v = (light.clamp(0.0, 1.0) * 255.0) as u32;
            let b = BAYER[y & 3][x & 3] as u32 * 16;
            if v > b {
                // Плотность: ярче — крупнее точка (2×2), средне — 1 пиксель.
                let c = if v > 170 { TEXT } else if v > 90 { MUTED } else { QUIET };
                put(fb, x, y, c);
                if v > 210 {
                    put(fb, x + 1, y, c);
                    put(fb, x, y + 1, c);
                    put(fb, x + 1, y + 1, c);
                }
            }
        }
    }
}

fn libm_sqrt(v: u32) -> u32 {
    if v == 0 {
        return 0;
    }
    let mut x = v;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + v / x) / 2;
    }
    x
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    if !fb_init(W as u32, H as u32) {
        print("ufb: fb_init failed\n");
        exit(1);
    }
    let Some((w, h, pitch, bpp)) = fb_info() else {
        print("ufb: no fb info\n");
        exit(1);
    };
    print("ufb: fb ");
    print_i64(w as i64);
    print("x");
    print_i64(h as i64);
    print(" pitch=");
    print_i64(pitch as i64);
    print(" bpp=");
    print_i64(bpp as i64);
    print("\n");

    let Some(fb) = fb_map() else {
        print("ufb: fb_map failed\n");
        exit(1);
    };

    let t0 = time_ms();
    unsafe {
        fill(fb, 0, 0, W, H, BG);
        // Верхняя панель и левая колонка — проверка поверхностей и границ.
        fill(fb, 0, 0, W, 40, BASE);
        hline(fb, 0, W, 40, QUIET);
        fill(fb, 48, 96, 420, 300, SURFACE);
        hline(fb, 48, 468, 96, QUIET);
        fill(fb, 72, 140, 240, 32, RAISED);
        fill(fb, 72, 188, 160, 32, RAISED);
        // Соединительные линии с точками на концах.
        hline(fb, 300, 760, 260, QUIET);
        dot(fb, 756, 256, 2, TEXT);
        hline(fb, 340, 820, 420, QUIET);
        dot(fb, 816, 416, 2, TEXT);
        dithered_disc(fb, 940, 420, 300);
    }
    let t1 = time_ms();

    print("ufb: frame drawn in ");
    print_i64((t1 - t0) as i64);
    print(" ms\n");

    // Дать время снять screendump, затем вернуть текст.
    // Ждём 4 секунды, не занимая процессор: poll спит в ядре.
    let _ = poll(&[(POLL_CONSOLE, 0)], 4000);
    fb_restore();
    print("ufb: done\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
