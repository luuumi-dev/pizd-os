#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());
static FRAMES: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
static SENT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

mod arch {
    pub mod x86_64 {
        pub mod pit {
            pub fn jiffies() -> u64 {
                static TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        }
    }
}

mod net {
    pub const MAX_IP_PAYLOAD: usize = 1500 - 20;
    pub fn route_mac(_: [u8; 4]) -> Result<[u8; 6], &'static str> { Ok([0; 6]) }
    pub fn send_ip(_: [u8; 6], _: [u8; 4], proto: u8, data: &[u8]) -> Result<(), &'static str> {
        assert_eq!(proto, 17);
        assert!(data.len() <= MAX_IP_PAYLOAD);
        *super::SENT.lock().unwrap() = data.to_vec();
        Ok(())
    }
    pub fn recv_until(_: u64, buf: &mut [u8; 2048]) -> Option<usize> {
        let data = super::FRAMES.lock().unwrap().pop_front()?;
        buf[..data.len()].copy_from_slice(&data);
        Some(data.len())
    }
}

#[path = "../net/udp.rs"] mod udp;

fn frame(payload: &[u8]) -> Vec<u8> {
    let total = 20 + 8 + payload.len();
    let mut data = vec![0; 14 + total];
    data[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    data[14] = 0x45;
    data[16..18].copy_from_slice(&(total as u16).to_be_bytes());
    data[23] = 17;
    data[26..30].copy_from_slice(&[10, 0, 2, 2]);
    data[34..36].copy_from_slice(&53u16.to_be_bytes());
    data[36..38].copy_from_slice(&1234u16.to_be_bytes());
    data[38..40].copy_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    data[42..].copy_from_slice(payload);
    data
}

#[test]
fn send_accepts_ip_limit_and_rejects_larger_payloads_without_panicking() {
    let _guard = SERIAL.lock().unwrap();
    SENT.lock().unwrap().clear();
    assert_eq!(udp::send([10, 0, 2, 2], 1234, 53, &[7; net::MAX_IP_PAYLOAD - 8]), Ok(()));
    let sent = SENT.lock().unwrap().clone();
    assert_eq!(sent.len(), net::MAX_IP_PAYLOAD);
    assert_eq!(&sent[4..6], &(net::MAX_IP_PAYLOAD as u16).to_be_bytes());
    for len in [net::MAX_IP_PAYLOAD - 7, 1500, 65536] {
        assert!(udp::send([10, 0, 2, 2], 1234, 53, &vec![0; len]).is_err());
        assert_eq!(*SENT.lock().unwrap(), sent);
    }
}

#[test]
fn receive_copies_only_udp_payload_and_obeys_output_capacity() {
    let _guard = SERIAL.lock().unwrap();
    let mut packet = frame(b"answer");
    packet.extend_from_slice(b"ethernet padding");
    *FRAMES.lock().unwrap() = VecDeque::from([packet]);
    let mut out = [0; 3];
    assert_eq!(udp::recv(1234, &mut out, 100), Some(([10, 0, 2, 2], 53, 3)));
    assert_eq!(&out, b"ans");
}

#[test]
fn receive_rejects_truncated_headers_and_payloads_before_valid_packet() {
    let _guard = SERIAL.lock().unwrap();
    let good = frame(b"answer");
    let mut packets = VecDeque::new();
    for len in [0, 13, 14, 33, 34, 41, good.len() - 1] {
        packets.push_back(good[..len].to_vec());
    }
    // Bytes after the declared IPv4 packet cannot satisfy a UDP length.
    let mut short_ip = good.clone();
    short_ip[16..18].copy_from_slice(&28u16.to_be_bytes());
    packets.push_back(short_ip);
    let mut long_udp = good.clone();
    long_udp[38..40].copy_from_slice(&65535u16.to_be_bytes());
    packets.push_back(long_udp);
    let mut short_udp = good.clone();
    short_udp[38..40].copy_from_slice(&7u16.to_be_bytes());
    packets.push_back(short_udp);
    let mut impossible_header = good.clone();
    impossible_header[14] = 0x4f;
    packets.push_back(impossible_header);
    packets.push_back(good);
    *FRAMES.lock().unwrap() = packets;
    let mut out = [0; 64];
    assert_eq!(udp::recv(1234, &mut out, 100), Some(([10, 0, 2, 2], 53, 6)));
    assert_eq!(&out[..6], b"answer");
}

#[test]
fn receive_rejects_invalid_ipv4_version_and_total_length() {
    let _guard = SERIAL.lock().unwrap();
    let mut wrong_version = frame(b"bad");
    wrong_version[14] = 0x65;
    let mut short_total = frame(b"bad");
    short_total[16..18].copy_from_slice(&19u16.to_be_bytes());
    *FRAMES.lock().unwrap() = VecDeque::from([wrong_version, short_total]);
    assert_eq!(udp::recv(1234, &mut [0; 64], 100), None);
}
