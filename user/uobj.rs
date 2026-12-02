//! uobj — кэшированный точечный объект хаба.
//!
//! Ассет `object600.bin` — 600×600 байт (0 фон, 1 приглушённый, 2 вторичный,
//! 3 яркий), сгенерирован заранее `tools/genobject.py`. Рабочий стол только
//! блитит его: шум и растр не пересчитываются каждый кадр.

use crate::gfx::{Canvas, C_MUTED, C_SECONDARY, C_STRONG};
use crate::usys::{fread, print, print_i64};

pub const SIZE: usize = 600;
pub const BYTES: usize = SIZE * SIZE;

/// Загружает ассет в буфер. Возвращает false, если файла нет или он неполный.
pub fn load(path: &str, buf: &mut [u8]) -> bool {
    if buf.len() < BYTES {
        return false;
    }
    let n = fread(path, &mut buf[..BYTES]);
    if n == BYTES as i64 {
        true
    } else {
        print("uobj: cannot load ");
        print(path);
        print(" (");
        print_i64(n);
        print(")\n");
        false
    }
}

/// Рисует объект верхним левым углом в (x, y). Прозрачные пиксели пропускаются.
pub fn draw(cv: &Canvas, x: i32, y: i32, data: &[u8]) {
    if data.len() < BYTES {
        return;
    }
    for row in 0..SIZE {
        let py = y + row as i32;
        if py < 0 || py >= cv.h {
            continue;
        }
        let base = row * SIZE;
        for col in 0..SIZE {
            let v = data[base + col];
            if v == 0 {
                continue;
            }
            let color = match v {
                1 => C_MUTED,
                2 => C_SECONDARY,
                _ => C_STRONG,
            };
            cv.put(x + col as i32, py, color);
        }
    }
}
