//! Shared window geometry; titlebars and resize handles stay on the desktop.
use crate::gfx::Rect;
pub const WORK: Rect = Rect::new(0, 44, 1280, 714);
pub fn clamp(r: Rect) -> Rect {
    let w = r.w.clamp(320, WORK.w);
    let h = r.h.clamp(220, WORK.h);
    Rect::new(r.x.clamp(0, WORK.w - w), r.y.clamp(WORK.y, WORK.y + WORK.h - h), w, h)
}
pub fn resize(r: Rect, edges: u8, dx: i32, dy: i32) -> Rect {
    let mut left = r.x;
    let mut top = r.y;
    let mut right = r.x + r.w;
    let mut bottom = r.y + r.h;
    if edges & 1 != 0 { left = (left + dx).clamp(0, right - 320); }
    if edges & 2 != 0 { right = (right + dx).clamp(left + 320, WORK.w); }
    if edges & 4 != 0 { top = (top + dy).clamp(WORK.y, bottom - 220); }
    if edges & 8 != 0 { bottom = (bottom + dy).clamp(top + 220, WORK.y + WORK.h); }
    Rect::new(left, top, right - left, bottom - top)
}
/// Re-rank surviving windows after closes; gaps must never keep focus underneath.
pub fn raised_order(z: [u8; 8], used: [bool; 8], target: usize) -> [u8; 8] {
    let mut out = [0;8];
    let count = used.iter().filter(|v| **v).count() as u8;
    for j in 0..8 {
        if !used[j] { continue; }
        out[j] = if j==target { count } else {
            1 + (0..8).filter(|k| *k!=target && used[*k] && z[*k]<z[j]).count() as u8
        };
    }
    out
}
