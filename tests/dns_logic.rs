#![allow(dead_code)]
// Хостовые тесты кодирования запроса и разбора ответа DNS.
// Сеть заменена заглушкой: проверяется только логика протокола.

mod arch {
    pub mod x86_64 {
        pub mod io {
            pub unsafe fn hlt() {}
        }
        pub mod pit {
            pub fn jiffies() -> u64 {
                0
            }
        }
    }
}

mod drivers {
    pub mod virtio_net {
        pub fn is_ready() -> bool {
            false
        }
        pub fn mac() -> [u8; 6] {
            [0; 6]
        }
        pub fn send_frame(_: &[u8]) -> Result<(), &'static str> {
            Err("stub")
        }
        pub fn recv_frame(_: &mut [u8]) -> Option<usize> {
            None
        }
    }
}

#[path = "../net/dns.rs"]
pub mod dns_impl;

mod net {
    pub mod udp {
        pub fn send(_: [u8; 4], _: u16, _: u16, _: &[u8]) -> Result<(), &'static str> {
            Err("stub")
        }
        pub fn recv(_: u16, _: &mut [u8], _: u64) -> Option<([u8; 4], u16, usize)> {
            None
        }
    }
    pub use crate::dns_impl as dns;
}
