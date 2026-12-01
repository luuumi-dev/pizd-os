//! Минимальный TCP-клиент: установка соединения, отправка, приём, закрытие.
//!
//! Без ретрансмиссий, без масштабирования окна и без SACK: предполагается
//! локальная сеть без потерь (QEMU slirp). Этого достаточно для HTTP-запроса;
//! полноценный TCP — отдельная задача.

use crate::arch::x86_64::pit;
use crate::net::{recv_ip, route_mac, send_ip, OUR_IP};

const PROTO_TCP: u8 = 6;
const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;
const TIMEOUT_TICKS: u64 = 300;
const WINDOW: u16 = 64240;

pub struct Conn {
    dst: [u8; 4],
    mac: [u8; 6],
    local_port: u16,
    remote_port: u16,
    seq: u32,
    ack: u32,
}

fn tcp_checksum(src: [u8; 4], dst: [u8; 4], segment: &[u8]) -> u16 {
    let mut sum = 0u32;
    sum += u16::from_be_bytes([src[0], src[1]]) as u32;
    sum += u16::from_be_bytes([src[2], src[3]]) as u32;
    sum += u16::from_be_bytes([dst[0], dst[1]]) as u32;
    sum += u16::from_be_bytes([dst[2], dst[3]]) as u32;
    sum += PROTO_TCP as u32;
    sum += segment.len() as u32;
    let mut i = 0;
    while i + 1 < segment.len() {
        sum += u16::from_be_bytes([segment[i], segment[i + 1]]) as u32;
        i += 2;
    }
    if i < segment.len() {
        sum += (segment[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn build(c: &Conn, flags: u8, payload: &[u8], out: &mut [u8]) -> usize {
    let len = 20 + payload.len();
    out[..len].fill(0);
    out[0..2].copy_from_slice(&c.local_port.to_be_bytes());
    out[2..4].copy_from_slice(&c.remote_port.to_be_bytes());
    out[4..8].copy_from_slice(&c.seq.to_be_bytes());
    out[8..12].copy_from_slice(&c.ack.to_be_bytes());
    out[12] = 5 << 4; // data offset: 5 слов
    out[13] = flags;
    out[14..16].copy_from_slice(&WINDOW.to_be_bytes());
    out[20..20 + payload.len()].copy_from_slice(payload);
    let sum = tcp_checksum(OUR_IP, c.dst, &out[..len]);
    out[16..18].copy_from_slice(&sum.to_be_bytes());
    len
}

/// Разбирает TCP-сегмент для нашего соединения.
struct Segment {
    flags: u8,
    seq: u32,
    ack: u32,
    payload_at: usize,
    payload_len: usize,
}

fn parse(c: &Conn, frame: &[u8], offset: usize, len: usize) -> Option<Segment> {
    let t = frame.get(offset..offset + len)?;
    if t.len() < 20 {
        return None;
    }
    let sport = u16::from_be_bytes([t[0], t[1]]);
    let dport = u16::from_be_bytes([t[2], t[3]]);
    if sport != c.remote_port || dport != c.local_port {
        return None;
    }
    let data_off = ((t[12] >> 4) as usize) * 4;
    if data_off < 20 || data_off > t.len() {
        return None;
    }
    Some(Segment {
        flags: t[13],
        seq: u32::from_be_bytes([t[4], t[5], t[6], t[7]]),
        ack: u32::from_be_bytes([t[8], t[9], t[10], t[11]]),
        payload_at: offset + data_off,
        payload_len: t.len() - data_off,
    })
}

fn wait_segment(c: &Conn, buf: &mut [u8; 2048], timeout: u64) -> Option<Segment> {
    let start = pit::jiffies();
    while pit::jiffies().wrapping_sub(start) < timeout {
        let (src, proto, off, len) = recv_ip(buf, timeout)?;
        if proto != PROTO_TCP || src != c.dst {
            continue;
        }
        if let Some(seg) = parse(c, buf, off, len) {
            return Some(seg);
        }
    }
    None
}

pub fn connect(dst: [u8; 4], port: u16, local_port: u16) -> Result<Conn, &'static str> {
    let mac = route_mac(dst)?;
    let mut c = Conn {
        dst,
        mac,
        local_port,
        remote_port: port,
        seq: 0x1000_0000,
        ack: 0,
    };
    let mut seg = [0u8; 64];
    let n = build(&c, SYN, &[], &mut seg);
    send_ip(mac, dst, PROTO_TCP, &seg[..n])?;
    c.seq = c.seq.wrapping_add(1);

    let mut buf = [0u8; 2048];
    let start = pit::jiffies();
    while pit::jiffies().wrapping_sub(start) < TIMEOUT_TICKS {
        let Some(s) = wait_segment(&c, &mut buf, TIMEOUT_TICKS) else {
            break;
        };
        if s.flags & (SYN | ACK) == (SYN | ACK) {
            c.ack = s.seq.wrapping_add(1);
            let n = build(&c, ACK, &[], &mut seg);
            send_ip(mac, dst, PROTO_TCP, &seg[..n])?;
            return Ok(c);
        }
        if s.flags & 0x04 != 0 {
            return Err("connection refused");
        }
    }
    Err("TCP connect timeout")
}

pub fn send(c: &mut Conn, data: &[u8]) -> Result<(), &'static str> {
    if data.is_empty() {
        return Ok(());
    }
    let mut seg = [0u8; 1500];
    let n = build(c, ACK | PSH, data, &mut seg);
    send_ip(c.mac, c.dst, PROTO_TCP, &seg[..n])?;
    c.seq = c.seq.wrapping_add(data.len() as u32);

    let mut buf = [0u8; 2048];
    let start = pit::jiffies();
    while pit::jiffies().wrapping_sub(start) < TIMEOUT_TICKS {
        let Some(s) = wait_segment(c, &mut buf, TIMEOUT_TICKS) else {
            break;
        };
        if s.flags & ACK != 0 && s.ack == c.seq {
            return Ok(());
        }
    }
    Err("TCP ack timeout")
}

/// Читает данные. Возвращает 0, когда соединение закрыто.
pub fn recv(c: &mut Conn, out: &mut [u8]) -> Result<usize, &'static str> {
    let mut buf = [0u8; 2048];
    loop {
        let Some(s) = wait_segment(c, &mut buf, TIMEOUT_TICKS) else {
            return Err("TCP receive timeout");
        };
        if s.flags & 0x04 != 0 {
            return Err("connection reset");
        }
        if s.payload_len > 0 {
            let n = s.payload_len.min(out.len());
            out[..n].copy_from_slice(&buf[s.payload_at..s.payload_at + n]);
            c.ack = s.seq.wrapping_add(s.payload_len as u32);
            let mut ack = [0u8; 64];
            let m = build(c, ACK, &[], &mut ack);
            send_ip(c.mac, c.dst, PROTO_TCP, &ack[..m])?;
            return Ok(n);
        }
        if s.flags & FIN != 0 {
            c.ack = s.seq.wrapping_add(1);
            let mut ack = [0u8; 64];
            let m = build(c, ACK, &[], &mut ack);
            send_ip(c.mac, c.dst, PROTO_TCP, &ack[..m])?;
            return Ok(0);
        }
        // Чистый ACK — игнорируем.
    }
}

pub fn close(c: &mut Conn) -> Result<(), &'static str> {
    let mut seg = [0u8; 64];
    let n = build(c, FIN | ACK, &[], &mut seg);
    send_ip(c.mac, c.dst, PROTO_TCP, &seg[..n])?;
    c.seq = c.seq.wrapping_add(1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_over_pseudo_header_is_stable() {
        let seg = [0u8; 20];
        let a = tcp_checksum([10, 0, 2, 15], [10, 0, 2, 2], &seg);
        let b = tcp_checksum([10, 0, 2, 15], [10, 0, 2, 2], &seg);
        assert_eq!(a, b);
        // Сумма с уже вписанной контрольной суммой даёт ноль.
        let mut seg2 = [0u8; 20];
        seg2[16..18].copy_from_slice(&a.to_be_bytes());
        let check = tcp_checksum([10, 0, 2, 15], [10, 0, 2, 2], &seg2);
        assert_eq!(check, 0);
    }

    #[test]
    fn segment_parse_rejects_other_ports() {
        let c = Conn {
            dst: [10, 0, 2, 2],
            mac: [0; 6],
            local_port: 40000,
            remote_port: 80,
            seq: 0,
            ack: 0,
        };
        let mut t = [0u8; 20];
        t[0..2].copy_from_slice(&80u16.to_be_bytes());
        t[2..4].copy_from_slice(&40000u16.to_be_bytes());
        t[12] = 5 << 4;
        t[13] = ACK;
        assert!(parse(&c, &t, 0, 20).is_some());

        let mut wrong = t;
        wrong[2..4].copy_from_slice(&1234u16.to_be_bytes());
        assert!(parse(&c, &wrong, 0, 20).is_none());
    }
}
