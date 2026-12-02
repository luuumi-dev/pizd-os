#![allow(dead_code)]
#[path = "../abi.rs"]
mod abi;
mod arch {
    pub mod x86_64 {
        pub mod io {
            pub unsafe fn inb(_: u16) -> u8 { 0 }
            pub unsafe fn outb(_: u16, _: u8) {}
        }
        pub mod pic { pub fn enable_mouse() {} }
    }
}
mod kernel {
    pub mod sync {
        pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
        impl<T> IrqSpinLock<T> {
            pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
            pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
        }
    }
}
#[path = "../drivers/mouse.rs"]
mod mouse;

#[test]
fn mouse_event_layout_is_the_wire_contract() {
    assert_eq!(std::mem::size_of::<abi::MouseEvent>(), 12);
    assert_eq!(std::mem::align_of::<abi::MouseEvent>(), 4);
}
