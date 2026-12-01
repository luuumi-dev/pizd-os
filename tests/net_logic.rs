#![allow(dead_code)]
// Регрессии TCP и сокетов на настоящих модулях с управляемой «сетью».
// Проверяют корректный контракт, а не воспроизводят дефект.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

mod arch {
    pub mod x86_64 {
        pub mod pit {
            // Тики должны идти вперёд, иначе таймауты не завершатся.
            pub fn jiffies() -> u64 {
                static TICKS: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(0);
                TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        }
    }
}

mod kernel {
    pub mod sync {
        pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
        impl<T> IrqSpinLock<T> {
            pub const fn new(value: T) -> Self {
                Self(std::sync::Mutex::new(value))
            }
            pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
                self.0.lock().unwrap()
            }
        }
    }
}

mod abi {
    pub const AF_INET: u64 = 2;
    pub const SOCK_STREAM: u64 = 1;
}

/// Сегменты, которые «сеть» отдаст в ответ на наши отправки.
static INCOMING: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
/// Полезная нагрузка, которую нужно приложить к следующему ACK.
static PENDING_PAYLOAD: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// Сколько сегментов мы отправили.
static SENT: AtomicU64 = AtomicU64::new(0);
/// Сколько сегментов с данными мы отправили (без служебных ACK).
static DATA_SENT: AtomicU64 = AtomicU64::new(0);
/// Ожидаемый seq сервера: после SYN-ACK он равен 1001.
static SERVER_SEQ: AtomicU64 = AtomicU64::new(1000);
/// Сколько байт данных мы отправили суммарно.
static DATA_BYTES: AtomicU64 = AtomicU64::new(0);
/// Приложить ли FIN к следующему ACK.
static PENDING_FIN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Максимум полезной нагрузки IP: совпадает с net::MAX_IP_PAYLOAD.
const IP_LIMIT: usize = 1500 - 20;

#[path = "../net/tcp.rs"]
pub mod tcp_impl;

pub mod net {
    pub const OUR_IP: [u8; 4] = [10, 0, 2, 15];
    pub const MAX_IP_PAYLOAD: usize = 1500 - 20;

    pub fn route_mac(_: [u8; 4]) -> Result<[u8; 6], &'static str> {
        Ok([0x52, 0x54, 0, 0, 0, 1])
    }

    /// Разбирает наш сегмент и кладёт в очередь правдоподобный ответ.
    pub fn send_ip(
        _mac: [u8; 6],
        _dst: [u8; 4],
        _proto: u8,
        segment: &[u8],
    ) -> Result<(), &'static str> {
        use std::sync::atomic::Ordering;
        super::SENT.fetch_add(1, Ordering::SeqCst);
        if segment.len() < 20 {
            return Ok(());
        }
        let sport = [segment[0], segment[1]];
        let dport = [segment[2], segment[3]];
        let seq = u32::from_be_bytes([segment[4], segment[5], segment[6], segment[7]]);
        // Транспорт ведёт себя как настоящий IP: слишком длинный пакет отвергается.
        if segment.len() > super::IP_LIMIT {
            return Err("payload too large");
        }
        let flags = segment[13];
        let payload_len = segment.len() - 20;
        if payload_len > 0 {
            super::DATA_SENT.fetch_add(1, Ordering::SeqCst);
            super::DATA_BYTES.fetch_add(payload_len as u64, Ordering::SeqCst);
        }

        let mut reply = vec![0u8; 20];
        reply[0..2].copy_from_slice(&dport);
        reply[2..4].copy_from_slice(&sport);
        reply[12] = 5 << 4;

        if flags & 0x02 != 0 {
            // SYN -> SYN-ACK; сервер начинает со seq 1000.
            let server_seq = super::SERVER_SEQ.load(Ordering::SeqCst) as u32;
            super::SERVER_SEQ.store(server_seq as u64 + 1, Ordering::SeqCst);
            reply[4..8].copy_from_slice(&server_seq.to_be_bytes());
            reply[8..12].copy_from_slice(&(seq.wrapping_add(1)).to_be_bytes());
            reply[13] = 0x12;
        } else if flags & 0x01 != 0 {
            // FIN -> ACK
            reply[8..12].copy_from_slice(&(seq.wrapping_add(1)).to_be_bytes());
            reply[13] = 0x10;
        } else if payload_len > 0 {
            // Данные -> ACK, возможно с полезной нагрузкой от сервера.
            let payload = {
                let mut pending = super::PENDING_PAYLOAD.lock().unwrap();
                core::mem::take(&mut *pending)
            };
            let server_seq = super::SERVER_SEQ.load(Ordering::SeqCst) as u32;
            let fin = super::PENDING_FIN.swap(false, Ordering::SeqCst);
            let advance = payload.len() as u32 + if fin { 1 } else { 0 };
            super::SERVER_SEQ.store(
                server_seq.wrapping_add(advance) as u64,
                Ordering::SeqCst,
            );
            reply[4..8].copy_from_slice(&server_seq.to_be_bytes());
            reply[8..12].copy_from_slice(&(seq.wrapping_add(payload_len as u32)).to_be_bytes());
            reply[13] = 0x10 | if fin { 0x01 } else { 0 };
            reply.extend_from_slice(&payload);
        } else {
            // Чистый ACK: ответа не требуется.
            return Ok(());
        }
        super::INCOMING.lock().unwrap().push_back(reply);
        Ok(())
    }

    pub fn recv_ip(buf: &mut [u8; 2048], _timeout: u64) -> Option<([u8; 4], u8, usize, usize)> {
        let seg = super::INCOMING.lock().unwrap().pop_front()?;
        buf[..seg.len()].copy_from_slice(&seg);
        Some(([10, 0, 2, 2], 6, 0, seg.len()))
    }

    pub use crate::tcp_impl as tcp;

    pub mod socket {
        include!("../net/socket.rs");
    }
}

use net::socket;
use net::tcp;

fn clear_network() {
    INCOMING.lock().unwrap().clear();
    PENDING_PAYLOAD.lock().unwrap().clear();
    SERVER_SEQ.store(1000, Ordering::SeqCst);
    DATA_BYTES.store(0, Ordering::SeqCst);
    PENDING_FIN.store(false, Ordering::SeqCst);
}

/// Кладёт в очередь сегмент от сервера.
fn push_segment(conn: &tcp::Conn, seq: u32, flags: u8, payload: &[u8]) {
    let mut seg = vec![0u8; 20 + payload.len()];
    seg[0..2].copy_from_slice(&conn.remote_port.to_be_bytes());
    seg[2..4].copy_from_slice(&conn.local_port.to_be_bytes());
    seg[4..8].copy_from_slice(&seq.to_be_bytes());
    seg[8..12].copy_from_slice(&conn.seq.to_be_bytes());
    seg[12] = 5 << 4;
    seg[13] = flags;
    seg[20..].copy_from_slice(payload);
    INCOMING.lock().unwrap().push_back(seg);
}

fn server_seq() -> u32 {
    SERVER_SEQ.load(Ordering::SeqCst) as u32
}

#[test]
fn send_segments_large_buffer_instead_of_panicking() {
    clear_network();
    SENT.store(0, Ordering::SeqCst);
    DATA_SENT.store(0, Ordering::SeqCst);
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41000).expect("handshake");
    let data = vec![7u8; tcp::MSS * 2 + 10];
    tcp::send(&mut conn, &data).expect("send must segment, not panic");
    let chunks = DATA_SENT.load(Ordering::SeqCst);
    assert_eq!(chunks, 3, "MSS*2+10 bytes must be three segments");
}

#[test]
fn partial_read_keeps_the_rest_of_the_segment() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41001).expect("handshake");
    // Сервер присылает 6 байт; читаем по 2.
    INCOMING.lock().unwrap().push_back({
        let mut seg = vec![0u8; 26];
        seg[0..2].copy_from_slice(&80u16.to_be_bytes());
        seg[2..4].copy_from_slice(&41001u16.to_be_bytes());
        seg[4..8].copy_from_slice(&(SERVER_SEQ.load(Ordering::SeqCst) as u32).to_be_bytes());
        seg[8..12].copy_from_slice(&(conn.seq).to_be_bytes());
        seg[12] = 5 << 4;
        seg[13] = 0x18; // PSH|ACK
        seg[20..26].copy_from_slice(b"abcdef");
        seg
    });

    let mut out = [0u8; 2];
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 2);
    assert_eq!(&out, b"ab");
    // Остаток уже подтверждён, но обязан быть доступен без новых сегментов.
    let mut rest = [0u8; 8];
    assert_eq!(tcp::recv(&mut conn, &mut rest).unwrap(), 4);
    assert_eq!(&rest[..4], b"cdef");
}

#[test]
fn payload_arriving_with_ack_is_not_discarded() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41002).expect("handshake");
    // Сервер прикладывает данные к подтверждению нашей отправки.
    *PENDING_PAYLOAD.lock().unwrap() = b"hi".to_vec();
    tcp::send(&mut conn, b"x").expect("send");
    let mut out = [0u8; 8];
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 2);
    assert_eq!(&out[..2], b"hi");
}

#[test]
fn reused_socket_slot_has_no_stale_connection() {
    clear_network();
    let id = socket::create(2, 1).expect("create");
    socket::connect(id, [10, 0, 2, 2], 80).expect("connect");
    socket::close(id);

    let again = socket::create(2, 1).expect("create");
    assert_eq!(id, again, "slot is expected to be reused");
    // Без connect отправка обязана сообщать отсутствие соединения.
    let err = socket::send(again, b"").err();
    assert_eq!(err, Some("socket not connected"));
}

#[test]
fn payload_with_fin_yields_data_then_eof() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41010).expect("handshake");
    let seq = server_seq();
    push_segment(&conn, seq, 0x19, b"abc"); // FIN|PSH|ACK
    let mut out = [0u8; 8];
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 3);
    assert_eq!(&out[..3], b"abc");
    // Следующее чтение — EOF, а не таймаут.
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 0);
}

#[test]
fn clean_fin_returns_eof() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41011).expect("handshake");
    let seq = server_seq();
    push_segment(&conn, seq, 0x11, b""); // FIN|ACK
    let mut out = [0u8; 8];
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 0);
    // Повторное чтение после EOF тоже 0, без ожидания.
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 0);
}

#[test]
fn duplicate_segment_does_not_duplicate_data() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41012).expect("handshake");
    let seq = server_seq();
    push_segment(&conn, seq, 0x18, b"abc");
    push_segment(&conn, seq, 0x18, b"abc"); // повтор
    push_segment(&conn, seq + 3, 0x11, b""); // FIN
    let mut out = [0u8; 8];
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 3);
    assert_eq!(&out[..3], b"abc");
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 0);
}

#[test]
fn small_buffers_drain_all_data_before_eof() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41013).expect("handshake");
    let seq = server_seq();
    push_segment(&conn, seq, 0x19, b"abcdef");
    let mut collected = [0u8; 6];
    let mut got = 0usize;
    loop {
        let mut out = [0u8; 2];
        let n = tcp::recv(&mut conn, &mut out).unwrap();
        if n == 0 {
            break;
        }
        collected[got..got + n].copy_from_slice(&out[..n]);
        got += n;
    }
    assert_eq!(got, 6);
    assert_eq!(&collected, b"abcdef");
}

#[test]
fn ack_with_payload_and_fin_during_send() {
    clear_network();
    let mut conn = tcp::connect([10, 0, 2, 2], 80, 41014).expect("handshake");
    *PENDING_PAYLOAD.lock().unwrap() = b"hi".to_vec();
    PENDING_FIN.store(true, Ordering::SeqCst);
    tcp::send(&mut conn, b"x").expect("send");
    let mut out = [0u8; 8];
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 2);
    assert_eq!(&out[..2], b"hi");
    assert_eq!(tcp::recv(&mut conn, &mut out).unwrap(), 0);
}

#[test]
fn tcp_segments_respect_the_ip_payload_limit() {
    for size in [0usize, 1, 1380, 1381, 1460, 1461, 3000] {
        clear_network();
        let mut conn = tcp::connect([10, 0, 2, 2], 80, 41015).expect("handshake");
        let data = vec![9u8; size];
        tcp::send(&mut conn, &data).expect("send must stay within the IP limit");
        assert_eq!(
            DATA_BYTES.load(Ordering::SeqCst) as usize,
            size,
            "all bytes must be sent for size {}",
            size
        );
    }
}
