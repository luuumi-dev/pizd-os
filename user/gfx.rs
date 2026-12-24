//! gfx — пиксельный холст, шрифтовые атласы, альфа-смешение и размытие.
//!
//! Холст пишет прямо в отображённый framebuffer, поэтому кадр не копируется
//! через системные вызовы. Все операции проверяют границы: ни одна координата
//! не выходит за экран. Шрифты загружаются из RamFS как ресурсы.

#![allow(dead_code)]

pub const MAX_DIM: usize = 2048;

#[derive(Copy, Clone)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn inset(&self, n: i32) -> Rect {
        Rect::new(self.x + n, self.y + n, self.w - n * 2, self.h - n * 2)
    }
}

/// Цвет 0x00RRGGBB. Палитра paper-and-ink («Greek-noir yakuza» / постерный брутализм).
pub const C_DEEP: u32 = 0x000F0C07;
pub const C_BASE: u32 = 0x0016110B;
pub const C_SURFACE: u32 = 0x001E170F;
pub const C_RAISED: u32 = 0x00261E14;
pub const C_HOVER: u32 = 0x0033291C;
pub const C_QUIET: u32 = 0x003B3022;
pub const C_CONTROL: u32 = 0x006E5E49;
pub const C_TEXT: u32 = 0x00F3EDE1;
pub const C_SECONDARY: u32 = 0x00E6DCCB;
pub const C_MUTED: u32 = 0x009E917E;
pub const C_STRONG: u32 = 0x00FAF6EE;
pub const C_GHOST: u32 = 0x00241C13;
pub const C_BRAND: u32 = 0x00E2342A;
pub const C_GOLD: u32 = 0x00D9A441;
pub const C_SHADOW: u32 = 0x00070503;
pub const C_FLAME: u32 = 0x00FF9E64;

pub fn gray(v: u32) -> u32 {
    let v = v.min(255);
    (v << 16) | (v << 8) | v
}

/// Деление на 255 без аппаратного деления: x <= 65535.
#[inline(always)]
pub fn div255(x: u32) -> u32 {
    (x + 1 + (x >> 8)) >> 8
}

pub fn mix(dst: u32, src: u32, alpha: u32) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha >= 255 {
        return src;
    }
    let a = alpha;
    let ia = 255 - a;
    let r = div255(((src >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * ia);
    let g = div255(((src >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * ia);
    let b = div255((src & 0xFF) * a + (dst & 0xFF) * ia);
    (r << 16) | (g << 8) | b
}

pub struct Canvas {
    pub fb: *mut u32,
    pub w: i32,
    pub h: i32,
    pub pitch_px: i32,
    pub scratch: [u32; MAX_DIM],
    pub clip: Rect,
}

impl Canvas {
    pub const fn new(fb: *mut u32, w: i32, h: i32, pitch_px: i32) -> Self {
        Self {
            fb,
            w,
            h,
            pitch_px,
            scratch: [0; MAX_DIM],
            clip: Rect::new(0,0,w,h),
        }
    }

    #[inline(always)]
    pub fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.w && y < self.h && self.clip.contains(x,y)
    }

    #[inline(always)]
    pub fn put(&self, x: i32, y: i32, c: u32) {
        if self.in_bounds(x, y) {
            unsafe {
                self.fb
                    .add((y * self.pitch_px + x) as usize)
                    .write_volatile(c);
            }
        }
    }

    #[inline(always)]
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if self.in_bounds(x, y) {
            unsafe { self.fb.add((y * self.pitch_px + x) as usize).read_volatile() }
        } else {
            0
        }
    }

    #[inline(always)]
    pub fn blend(&self, x: i32, y: i32, c: u32, alpha: u32) {
        if !self.in_bounds(x, y) {
            return;
        }
        let d = self.get(x, y);
        self.put(x, y, mix(d, c, alpha));
    }

    pub fn clear(&self, c: u32) {
        self.fill(Rect::new(0, 0, self.w, self.h), c);
    }

    pub fn fill(&self, r: Rect, c: u32) {
        let x0 = r.x.max(0).max(self.clip.x);
        let y0 = r.y.max(0).max(self.clip.y);
        let x1 = (r.x + r.w).min(self.w).min(self.clip.x+self.clip.w);
        let y1 = (r.y + r.h).min(self.h).min(self.clip.y+self.clip.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let pair = ((c as u64) << 32) | c as u64;
        let mut count = (x1 - x0) as usize;
        let first_odd = (x0 & 1) != 0;
        for y in y0..y1 {
            let mut off = (y * self.pitch_px + x0) as usize;
            if first_odd && count > 0 {
                unsafe { self.fb.add(off).write_volatile(c) };
                off += 1;
                count -= 1;
            }
            let mut left = count;
            while left >= 2 {
                unsafe { (self.fb.add(off) as *mut u64).write_volatile(pair) };
                off += 2;
                left -= 2;
            }
            if left == 1 {
                unsafe { self.fb.add(off).write_volatile(c) };
            }
            count = (x1 - x0) as usize;
        }
    }

    /// Копирует прямоугольник из другого буфера пикселей (кэш фона).
    pub fn blit(&self, src: *const u32, src_pitch: i32, r: Rect) {
        let x0 = r.x.max(0).max(self.clip.x);
        let y0 = r.y.max(0).max(self.clip.y);
        let x1 = (r.x + r.w).min(self.w).min(self.clip.x + self.clip.w);
        let y1 = (r.y + r.h).min(self.h).min(self.clip.y + self.clip.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let odd = (x0 & 1) != 0;
        for y in y0..y1 {
            let srow = unsafe { src.add(((y - r.y) * src_pitch + (x0 - r.x)) as usize) };
            let drow = unsafe { self.fb.add((y * self.pitch_px + x0) as usize) };
            let count = (x1 - x0) as usize;
            if !odd {
                let mut k = 0usize;
                while k + 2 <= count {
                    let pair = unsafe { (srow.add(k) as *const u64).read_volatile() };
                    unsafe { (drow.add(k) as *mut u64).write_volatile(pair) };
                    k += 2;
                }
                if k < count {
                    unsafe { drow.add(k).write_volatile(srow.add(k).read_volatile()) };
                }
            } else {
                let mut k = 0usize;
                while k < count {
                    unsafe { drow.add(k).write_volatile(srow.add(k).read_volatile()) };
                    k += 1;
                }
            }
        }
    }

    pub fn fill_alpha(&self, r: Rect, c: u32, alpha: u32) {
        let x0 = r.x.max(0).max(self.clip.x);
        let y0 = r.y.max(0).max(self.clip.y);
        let x1 = (r.x + r.w).min(self.w).min(self.clip.x+self.clip.w);
        let y1 = (r.y + r.h).min(self.h).min(self.clip.y+self.clip.h);
        if x0 >= x1 || y0 >= y1 || alpha == 0 {
            return;
        }
        if alpha >= 255 {
            self.fill(Rect::new(x0, y0, x1 - x0, y1 - y0), c);
            return;
        }
        // Быстрый путь: прямоугольник целиком внутри экрана, без проверок
        // границ на каждый пиксель.
        if x0 == r.x && y0 == r.y && x1 == r.x + r.w && y1 == r.y + r.h {
            for y in y0..y1 {
                let row = unsafe { self.fb.add((y * self.pitch_px) as usize) };
                for x in x0..x1 {
                    let d = unsafe { row.add(x as usize).read_volatile() };
                    unsafe { row.add(x as usize).write_volatile(mix(d, c, alpha)) };
                }
            }
            return;
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let d = self.get(x, y);
                self.put(x, y, mix(d, c, alpha));
            }
        }
    }

    pub fn hline(&self, x0: i32, x1: i32, y: i32, c: u32) {
        if y < 0 || y >= self.h || y < self.clip.y || y >= self.clip.y+self.clip.h {
            return;
        }
        let a = x0.min(x1).max(0).max(self.clip.x);
        let b = x0.max(x1).min(self.w - 1).min(self.clip.x+self.clip.w-1);
        let row = unsafe { self.fb.add((y * self.pitch_px) as usize) };
        for x in a..=b {
            unsafe { row.add(x as usize).write_volatile(c) };
        }
    }

    pub fn vline(&self, x: i32, y0: i32, y1: i32, c: u32) {
        if x < 0 || x >= self.w {
            return;
        }
        let a = y0.min(y1).max(0);
        let b = y0.max(y1).min(self.h - 1);
        for y in a..=b {
            self.put(x, y, c);
        }
    }

    pub fn rect(&self, r: Rect, c: u32) {
        self.hline(r.x, r.x + r.w - 1, r.y, c);
        self.hline(r.x, r.x + r.w - 1, r.y + r.h - 1, c);
        self.vline(r.x, r.y, r.y + r.h - 1, c);
        self.vline(r.x + r.w - 1, r.y, r.y + r.h - 1, c);
    }

    /// Прямоугольник со скруглением 2–8 px: срезаем только углы, без «таблеток».
    pub fn round_rect(&self, r: Rect, radius: i32, c: u32) {
        let rad = radius.clamp(0, 8);
        if rad == 0 {
            self.rect(r, c);
            return;
        }
        self.hline(r.x + rad, r.x + r.w - 1 - rad, r.y, c);
        self.hline(r.x + rad, r.x + r.w - 1 - rad, r.y + r.h - 1, c);
        self.vline(r.x, r.y + rad, r.y + r.h - 1 - rad, c);
        self.vline(r.x + r.w - 1, r.y + rad, r.y + r.h - 1 - rad, c);
        for i in 0..rad {
            let inset = rad - i;
            self.put(r.x + inset, r.y + i, c);
            self.put(r.x + r.w - 1 - inset, r.y + i, c);
            self.put(r.x + inset, r.y + r.h - 1 - i, c);
            self.put(r.x + r.w - 1 - inset, r.y + r.h - 1 - i, c);
        }
    }

    pub fn fill_round(&self, r: Rect, radius: i32, c: u32) {
        let rad = radius.clamp(0, 8);
        self.fill(Rect::new(r.x, r.y + rad, r.w, r.h - rad * 2), c);
        for i in 0..rad {
            let inset = rad - i;
            self.hline(r.x + inset, r.x + r.w - 1 - inset, r.y + i, c);
            self.hline(r.x + inset, r.x + r.w - 1 - inset, r.y + r.h - 1 - i, c);
        }
    }

    pub fn line(&self, x0: i32, y0: i32, x1: i32, y1: i32, c: u32) {
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let (mut x, mut y) = (x0, y0);
        loop {
            self.put(x, y, c);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// Точка-маркер на конце линии: квадрат нечётного размера.
    pub fn dot(&self, x: i32, y: i32, size: i32, c: u32) {
        let half = size / 2;
        for dy in -half..=half {
            for dx in -half..=half {
                self.put(x + dx, y + dy, c);
            }
        }
    }

    pub fn circle_outline(&self, cx: i32, cy: i32, r: i32, c: u32) {
        let mut x = r;
        let mut y = 0;
        let mut err = 1 - r;
        while x >= y {
            for (px, py) in [
                (x, y),
                (y, x),
                (-x, y),
                (-y, x),
                (-x, -y),
                (-y, -x),
                (x, -y),
                (y, -x),
            ] {
                self.put(cx + px, cy + py, c);
            }
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }

    /// Размытие прямоугольника: две проходки box blur со скользящей суммой.
    /// Стоимость O(пикселей), а не O(пикселей·радиус), поэтому акрил не
    /// превращает кадр в секундную паузу.
    pub fn blur_rect(&mut self, r: Rect, radius: i32) {
        let x0 = r.x.max(0).max(self.clip.x);
        let y0 = r.y.max(0).max(self.clip.y);
        let x1 = (r.x + r.w).min(self.w).min(self.clip.x+self.clip.w);
        let y1 = (r.y + r.h).min(self.h).min(self.clip.y+self.clip.h);
        if x0 >= x1 || y0 >= y1 || radius <= 0 {
            return;
        }
        let rad = radius.min(48) as i32;
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        if w > MAX_DIM || h > MAX_DIM {
            return;
        }
        let n = (rad * 2 + 1) as u32;
        let inv = 65536u32 / n;
        // Горизонтальный проход.
        for y in y0..y1 {
            for x in 0..w {
                self.scratch[x] = self.get(x0 + x as i32, y);
            }
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for k in -rad..=rad {
                let i = k.clamp(0, w as i32 - 1) as usize;
                let p = self.scratch[i];
                sr += (p >> 16) & 0xFF;
                sg += (p >> 8) & 0xFF;
                sb += p & 0xFF;
            }
            for x in 0..w {
                self.put(
                    x0 + x as i32,
                    y,
                    (((sr * inv) >> 16) << 16)
                        | (((sg * inv) >> 16) << 8)
                        | ((sb * inv) >> 16),
                );
                let out = (x as i32 - rad).clamp(0, w as i32 - 1) as usize;
                let inn = (x as i32 + rad + 1).clamp(0, w as i32 - 1) as usize;
                let po = self.scratch[out];
                let pi = self.scratch[inn];
                sr = sr - ((po >> 16) & 0xFF) + ((pi >> 16) & 0xFF);
                sg = sg - ((po >> 8) & 0xFF) + ((pi >> 8) & 0xFF);
                sb = sb - (po & 0xFF) + (pi & 0xFF);
            }
        }
        // Вертикальный проход.
        for x in x0..x1 {
            for y in 0..h {
                self.scratch[y] = self.get(x, y0 + y as i32);
            }
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for k in -rad..=rad {
                let i = k.clamp(0, h as i32 - 1) as usize;
                let p = self.scratch[i];
                sr += (p >> 16) & 0xFF;
                sg += (p >> 8) & 0xFF;
                sb += p & 0xFF;
            }
            for y in 0..h {
                self.put(
                    x,
                    y0 + y as i32,
                    (((sr * inv) >> 16) << 16)
                        | (((sg * inv) >> 16) << 8)
                        | ((sb * inv) >> 16),
                );
                let out = (y as i32 - rad).clamp(0, h as i32 - 1) as usize;
                let inn = (y as i32 + rad + 1).clamp(0, h as i32 - 1) as usize;
                let po = self.scratch[out];
                let pi = self.scratch[inn];
                sr = sr - ((po >> 16) & 0xFF) + ((pi >> 16) & 0xFF);
                sg = sg - ((po >> 8) & 0xFF) + ((pi >> 8) & 0xFF);
                sb = sb - (po & 0xFF) + (pi & 0xFF);
            }
        }
    }
}

// --- Шрифты ---------------------------------------------------------------

const FNT_MAGIC: u32 = 0x3254_4E46;

#[derive(Copy, Clone)]
pub struct Glyph {
    pub advance: i32,
    pub offset: usize,
}

pub struct Font<'a> {
    data: &'a [u8],
    pub cell_h: i32,
    pub baseline: i32,
    pub max_w: i32,
    count: usize,
    table: usize,
    bitmap: usize,
    stride: usize,
}

fn rd_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

impl<'a> Font<'a> {
    pub fn load(data: &'a [u8]) -> Option<Font<'a>> {
        if data.len() < 16 || rd_u32(data, 0) != FNT_MAGIC {
            return None;
        }
        let cell_h = rd_u16(data, 4) as i32;
        let baseline = rd_u16(data, 6) as i32;
        let max_w = rd_u16(data, 8) as i32;
        let count = rd_u16(data, 10) as usize;
        let stride = rd_u32(data, 12) as usize;
        let table: usize = 16;
        let bitmap = table.checked_add(count.checked_mul(8)?)?;
        let need = bitmap
            .checked_add(
                count
                    .checked_mul(cell_h as usize)?
                    .checked_mul(stride)?,
            )?;
        // stride меньше max_w означал бы чтение за пределами глифа.
        if cell_h <= 0 || max_w <= 0 || stride == 0 || stride < max_w as usize {
            return None;
        }
        if data.len() < need {
            return None;
        }
        Some(Font {
            data,
            cell_h,
            baseline,
            max_w,
            count,
            table,
            bitmap,
            stride,
        })
    }

    fn index(&self, cp: u32) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let v = rd_u32(self.data, self.table + mid * 8);
            if v == cp {
                return Some(mid);
            } else if v < cp {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    pub fn glyph(&self, cp: u32) -> Option<Glyph> {
        let i = self.index(cp)?;
        Some(Glyph {
            advance: rd_u16(self.data, self.table + i * 8 + 4) as i32,
            offset: self.bitmap + i * self.cell_h as usize * self.stride,
        })
    }

    pub fn width(&self, text: &str) -> i32 {
        let mut w = 0;
        for ch in text.chars() {
            if let Some(g) = self.glyph(ch as u32) {
                w += g.advance;
            } else {
                w += self.max_w / 2;
            }
        }
        w
    }

    /// Рисует текст; `y` — верх ячейки. Возвращает ширину строки.
    /// Клип считается один раз на глиф, пиксели пишутся напрямую в буфер.
    pub fn draw(&self, cv: &Canvas, x: i32, y: i32, text: &str, color: u32) -> i32 {
        let cx0 = cv.clip.x.max(0);
        let cy0 = cv.clip.y.max(0);
        let cx1 = (cv.clip.x + cv.clip.w).min(cv.w);
        let cy1 = (cv.clip.y + cv.clip.h).min(cv.h);
        let mut pen = x;
        if cx0 >= cx1 || cy0 >= cy1 || x >= cx1 {
            return 0;
        }
        let data = self.data;
        let stride = self.stride;
        let max_w = self.max_w;
        let cell_h = self.cell_h;
        let pitch = cv.pitch_px;
        let fb = cv.fb;
        for ch in text.chars() {
            let Some(g) = self.glyph(ch as u32) else {
                pen = pen.saturating_add(max_w / 2);
                continue;
            };
            let gx1 = pen.saturating_add(max_w);
            if gx1 > 0 && pen < cx1 && y + cell_h > cy0 && y < cy1 {
                let c0 = (cx0 - pen).max(0).min(max_w) as usize;
                let c1 = (cx1 - pen).min(max_w).max(0) as usize;
                let r0 = (cy0 - y).max(0).min(cell_h);
                let r1 = (cy1 - y).min(cell_h).max(0);
                let xstart = pen + c0 as i32;
                for row in r0..r1 {
                    let py = y + row;
                    let base = g.offset + row as usize * stride;
                    let mut off = (py * pitch + xstart) as usize;
                    for col in c0..c1 {
                        let a = unsafe { *data.get_unchecked(base + col) } as u32;
                        if a != 0 {
                            unsafe {
                                let cell = fb.add(off);
                                if a >= 255 {
                                    cell.write(color);
                                } else {
                                    cell.write(mix(cell.read(), color, a));
                                }
                            }
                        }
                        off += 1;
                    }
                }
            }
            pen = pen.saturating_add(g.advance);
        }
        pen.saturating_sub(x)
    }

    pub fn draw_right(&self, cv: &Canvas, right: i32, y: i32, text: &str, color: u32) -> i32 {
        let w = self.width(text);
        self.draw(cv, right - w, y, text, color)
    }

    pub fn draw_center(&self, cv: &Canvas, cx: i32, y: i32, text: &str, color: u32) -> i32 {
        let w = self.width(text);
        self.draw(cv, cx - w / 2, y, text, color)
    }
}

/// Декодирует UTF-8 в codepoint; возвращает (cp, длина) или None при ошибке.
pub fn utf8_next(bytes: &[u8], i: usize) -> Option<(u32, usize)> {
    let b0 = *bytes.get(i)?;
    if b0 < 0x80 {
        return Some((b0 as u32, 1));
    }
    let (len, mut cp) = if b0 & 0xE0 == 0xC0 {
        (2, (b0 & 0x1F) as u32)
    } else if b0 & 0xF0 == 0xE0 {
        (3, (b0 & 0x0F) as u32)
    } else if b0 & 0xF8 == 0xF0 {
        (4, (b0 & 0x07) as u32)
    } else {
        return Some((0xFFFD, 1));
    };
    if i + len > bytes.len() {
        return Some((0xFFFD, 1));
    }
    for k in 1..len {
        let b = bytes[i + k];
        if b & 0xC0 != 0x80 {
            return Some((0xFFFD, 1));
        }
        cp = (cp << 6) | (b & 0x3F) as u32;
    }
    Some((cp, len))
}
