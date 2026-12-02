//! ufb — проверка пиксельного пути: framebuffer, точечный объект, шрифты.
//!
//! Это тестовая сцена, а не рабочий стол: она рисует фон, halftone-объект,
//! крупную типографику и моноширинные подписи, измеряет время кадра и
//! возвращает текстовый режим.

#![no_std]
#![no_main]

mod gfx;
mod uobj;
mod usys;

use core::panic::PanicInfo;
use gfx::*;
use usys::*;

const W: i32 = 1280;
const H: i32 = 800;

static mut MONO_BUF: [u8; 32768] = [0; 32768];
static mut SANS_BUF: [u8; 80000] = [0; 80000];
static mut SANS30_BUF: [u8; 210000] = [0; 210000];
static mut DISPLAY_BUF: [u8; 700000] = [0; 700000];

unsafe fn load_font(path: &str, buf: *mut u8, len: usize) -> Option<usize> {
    let dst = core::slice::from_raw_parts_mut(buf, len);
    let n = fread(path, dst);
    if n < 0 {
        None
    } else {
        Some(n as usize)
    }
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
    let Some(fb) = fb_map() else {
        print("ufb: fb_map failed\n");
        exit(1);
    };
    let mut cv = Canvas::new(fb, w as i32, h as i32, (pitch / 4) as i32);

    let m_len = unsafe { load_font("/bin/mono13.fnt", core::ptr::addr_of_mut!(MONO_BUF) as *mut u8, 32768) };
    let s_len = unsafe { load_font("/bin/sans18.fnt", core::ptr::addr_of_mut!(SANS_BUF) as *mut u8, 80000) };
    let s30_len = unsafe { load_font("/bin/sans30.fnt", core::ptr::addr_of_mut!(SANS30_BUF) as *mut u8, 210000) };
    let d_len = unsafe { load_font("/bin/display64.fnt", core::ptr::addr_of_mut!(DISPLAY_BUF) as *mut u8, 700000) };

    print("ufb: fb ");
    print_i64(w as i64);
    print("x");
    print_i64(h as i64);
    print(" pitch=");
    print_i64(pitch as i64);
    print(" bpp=");
    print_i64(bpp as i64);
    print(" fonts=");
    print_i64(m_len.unwrap_or(0) as i64);
    print(",");
    print_i64(s_len.unwrap_or(0) as i64);
    print(",");
    print_i64(s30_len.unwrap_or(0) as i64);
    print(",");
    print_i64(d_len.unwrap_or(0) as i64);
    print("\n");

    let mono = unsafe {
        core::slice::from_raw_parts(core::ptr::addr_of!(MONO_BUF) as *const u8, m_len.unwrap_or(0))
    };
    let sans = unsafe {
        core::slice::from_raw_parts(core::ptr::addr_of!(SANS_BUF) as *const u8, s_len.unwrap_or(0))
    };
    let sans30 = unsafe {
        core::slice::from_raw_parts(core::ptr::addr_of!(SANS30_BUF) as *const u8, s30_len.unwrap_or(0))
    };
    let display = unsafe {
        core::slice::from_raw_parts(core::ptr::addr_of!(DISPLAY_BUF) as *const u8, d_len.unwrap_or(0))
    };

    let fm = Font::load(mono);
    let fs = Font::load(sans);
    let f30 = Font::load(sans30);
    let fd = Font::load(display);

    let t0 = time_ms();
    cv.clear(C_DEEP);
    // Верхняя панель.
    cv.fill(Rect::new(0, 0, W, 44), C_BASE);
    cv.hline(0, W, 44, C_QUIET);
    if let Some(f) = fm.as_ref() {
        f.draw(&cv, 48, 14, "pizd OS  •  СИСТЕМА", C_SECONDARY);
        f.draw_right(&cv, W - 48, 14, "F1 СПРАВКА   F2 МЕНЮ", C_MUTED);
    }

    // Огромное призрачное слово за сценой.
    if let Some(f) = fd.as_ref() {
        f.draw(&cv, 40, 60, "СИСТЕМА", C_GHOST);
    }

    // Крупное имя.
    if let Some(f) = fd.as_ref() {
        f.draw(&cv, 56, 120, "pizd", C_STRONG);
    }
    if let Some(f) = f30.as_ref() {
        f.draw(&cv, 58, 230, "рабочая станция", C_SECONDARY);
    }
    if let Some(f) = fs.as_ref() {
        f.draw(&cv, 58, 280, "Монохромный точечный рабочий стол.", C_MUTED);
        f.draw(&cv, 58, 304, "Реальные процессы, файлы и измерения.", C_MUTED);
    }

    // Колонка телеметрии (реальные значения).
    let info = sysinfo();
    let mut line = [0u8; 96];
    let mut n = 0usize;
    push_str(&mut line, &mut n, "ПАМЯТЬ ");
    let free_mb = info[SI_MEM_FREE_KB] / 1024;
    let total_mb = info[SI_MEM_TOTAL_KB] / 1024;
    push_num(&mut line, &mut n, free_mb as i64);
    push_str(&mut line, &mut n, "/");
    push_num(&mut line, &mut n, total_mb as i64);
    push_str(&mut line, &mut n, " МБ");
    if let Some(f) = fm.as_ref() {
        f.draw(&cv, 58, 380, core::str::from_utf8(&line[..n]).unwrap_or(""), C_TEXT);
    }

    let mut l2 = [0u8; 64];
    let mut k = 0usize;
    push_str(&mut l2, &mut k, "КУЧА ");
    push_num(&mut l2, &mut k, info[SI_HEAP_USED] as i64);
    push_str(&mut l2, &mut k, " Б");
    if let Some(f) = fm.as_ref() {
        f.draw(&cv, 58, 404, core::str::from_utf8(&l2[..k]).unwrap_or(""), C_TEXT);
    }

    // Поверхность с акриловым размытием.
    let panel = Rect::new(58, 460, 420, 200);
    cv.blur_rect(panel, 10);
    cv.fill_alpha(panel, C_SURFACE, 210);
    cv.round_rect(panel, 6, C_QUIET);
    if let Some(f) = fs.as_ref() {
        f.draw(&cv, panel.x + 20, panel.y + 18, "Акрил: фон размыт под панелью", C_TEXT);
        f.draw(&cv, panel.x + 20, panel.y + 48, "alpha 0.82  •  blur 10 px", C_MUTED);
    }

    // Точечный объект справа.
    dithered_object(&cv, 930, 430, 300);
    // Соединительная линия с точками на концах.
    cv.line(480, 540, 720, 520, C_QUIET);
    cv.dot(720, 520, 5, C_TEXT);

    let t1 = time_ms();
    print("ufb: frame drawn in ");
    print_i64((t1 - t0) as i64);
    print(" ms\n");

    let _ = poll(&[(POLL_CONSOLE, 0)], 4000);
    fb_restore();
    print("ufb: done\n");
    exit(0);
}

fn push_str(buf: &mut [u8], n: &mut usize, s: &str) {
    for b in s.bytes() {
        if *n < buf.len() {
            buf[*n] = b;
            *n += 1;
        }
    }
}

fn push_num(buf: &mut [u8], n: &mut usize, mut v: i64) {
    let mut tmp = [0u8; 24];
    let mut i = tmp.len();
    if v == 0 {
        i -= 1;
        tmp[i] = b'0';
    }
    while v > 0 && i > 0 {
        i -= 1;
        tmp[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    for b in &tmp[i..] {
        if *n < buf.len() {
            buf[*n] = *b;
            *n += 1;
        }
    }
}

fn num_into(buf: &mut [u8], v: i64) -> usize {
    let mut tmp = [0u8; 24];
    let mut i = tmp.len();
    let mut x = v;
    if x == 0 {
        i -= 1;
        tmp[i] = b'0';
    }
    while x > 0 && i > 0 {
        i -= 1;
        tmp[i] = b'0' + (x % 10) as u8;
        x /= 10;
    }
    let s = &tmp[i..];
    let n = s.len().min(buf.len());
    buf[..n].copy_from_slice(&s[..n]);
    n
}

/// Точечная сфера: упорядоченный растр, свет сверху-слева, край растворяется.
fn dithered_object(cv: &Canvas, cx: i32, cy: i32, r: i32) {
    const BAYER: [[u32; 4]; 4] = [
        [0, 8, 2, 10],
        [12, 4, 14, 6],
        [3, 11, 1, 9],
        [15, 7, 13, 5],
    ];
    let x0 = (cx - r).max(0);
    let x1 = (cx + r).min(cv.w - 1);
    let y0 = (cy - r).max(0);
    let y1 = (cy + r).min(cv.h - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = x - cx;
            let dy = y - cy;
            let d2 = dx * dx + dy * dy;
            if d2 > r * r {
                continue;
            }
            let d = isqrt(d2 as u32) as i32;
            let nx = dx as f32 / r as f32;
            let ny = dy as f32 / r as f32;
            let mut light = 0.70 - 0.40 * nx + 0.22 * (-ny);
            let radial = d as f32 / r as f32;
            light *= 1.0 - radial * radial * radial * 0.6;
            // Края сферы растворяются в фоне: нет прямоугольной рамки.
            if radial > 0.93 {
                light *= (1.0 - radial) / 0.07;
            }
            let v = (light.clamp(0.0, 1.0) * 255.0) as u32;
            let b = BAYER[(y & 3) as usize][(x & 3) as usize] * 16;
            if v > b {
                let c = if v > 175 {
                    C_STRONG
                } else if v > 90 {
                    C_SECONDARY
                } else {
                    C_MUTED
                };
                cv.put(x, y, c);
                if v > 215 {
                    cv.put(x + 1, y, c);
                    cv.put(x, y + 1, c);
                }
            }
        }
    }
}

fn isqrt(v: u32) -> u32 {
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

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
