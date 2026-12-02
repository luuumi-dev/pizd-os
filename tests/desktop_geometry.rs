#[path = "../user/gfx.rs"] mod gfx;
#[path = "../user/desktop_geom.rs"] mod desktop_geom;
use gfx::Rect;
#[test]
fn keeps_windows_in_work_area() {
    let r = desktop_geom::clamp(Rect::new(-900, 2000, 5000, 2));
    assert_eq!((r.x,r.y,r.w,r.h), (0,538,1280,220));
}
#[test]
fn resize_preserves_opposite_edge_and_minimum() {
    let r = Rect::new(100,100,500,400);
    let s = desktop_geom::resize(r, 1|4, 1000,1000);
    assert_eq!((s.x,s.y,s.w,s.h), (280,280,320,220));
    let s = desktop_geom::resize(r, 2|8, 9999,9999);
    assert_eq!((s.x,s.y,s.w,s.h), (100,100,1180,658));
}
#[test]
fn client_clip_contains_all_raster_writes() {
    let mut pixels=[0u32;64];
    let mut cv=gfx::Canvas::new(pixels.as_mut_ptr(),8,8,8);
    cv.clip=Rect::new(2,2,3,3);
    cv.fill(Rect::new(-1,-1,20,20),0xeeeeee);
    cv.hline(-30,30,1,1);
    cv.hline(-30,30,3,1);
    cv.fill_alpha(Rect::new(0,0,8,8),0xffffff,128);
    cv.put(7,7,1);
    for y in 0..8 { for x in 0..8 {
        assert_eq!(pixels[y*8+x]!=0,(2..5).contains(&x)&&(2..5).contains(&y));
    } }
}
#[test]
fn raising_after_closes_compacts_gaps() {
    let used=[true,true,true,false,false,false,false,false];
    let z=[1,4,5,0,0,0,0,0];
    assert_eq!(desktop_geom::raised_order(z,used,2),[1,2,3,0,0,0,0,0]);
    assert_eq!(desktop_geom::raised_order(z,used,0),[3,1,2,0,0,0,0,0]);
}
