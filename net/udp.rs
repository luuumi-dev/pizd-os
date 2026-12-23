//! UDP поверх IPv4: отправка и приём дейтаграмм.

use crate::arch::x86_64::pit;
use crate::net::{recv_until, route_mac, send_ip, MAX_IP_PAYLOAD};

pub const PROTO_UDP: u8 = 17;

/// Отправляет UDP-дейтаграмму. Контрольная сумма не считается (поле 0).
pub fn send(
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    if payload.len() > MAX_IP_PAYLOAD - 8 {
        return Err("payload too large");
    }
    let mac = route_mac(dst_ip)?;
    let mut packet = [0u8; MAX_IP_PAYLOAD];
    let len = 8 + payload.len();
    packet[0..2].copy_from_slice(&src_port.to_be_bytes());
    packet[2..4].copy_from_slice(&dst_port.to_be_bytes());
    packet[4..6].copy_from_slice(&(len as u16).to_be_bytes());
    packet[6..8].copy_from_slice(&0u16.to_be_bytes());
    packet[8..8 + payload.len()].copy_from_slice(payload);
    send_ip(mac, dst_ip, PROTO_UDP, &packet[..len])
}

/// Ждёт UDP-дейтаграмму на порт `port`. Возвращает (источник, порт, длина).
pub fn recv(
    port: u16,
    out: &mut [u8],
    timeout_ticks: u64,
) -> Option<([u8; 4], u16, usize)> {
    let start = pit::jiffies();
    let mut frame = [0u8; 2048];
    while pit::jiffies().wrapping_sub(start) < timeout_ticks {
        let n = recv_until(pit::jiffies(), &mut frame)?;
        let data = &frame[..n];
        // Разбираем IPv4/UDP вручную: нужен адрес источника и полезная нагрузка.
        if data.len() < 34 {
            continue;
        }
        let ethertype = u16::from_be_bytes([data[12], data[13]]);
        if ethertype != 0x0800 {
            continue;
        }
        let ip = &data[14..];
        let ihl = ((ip[0] & 0x0F) as usize) * 4;
        let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
        if ip[0] >> 4 != 4 || ihl < 20 || ip[9] != PROTO_UDP
            || total < ihl + 8 || total > ip.len() {
            continue;
        }
        let udp = &ip[ihl..total];
        let dst = u16::from_be_bytes([udp[2], udp[3]]);
        if dst != port {
            continue;
        }
        let src_port = u16::from_be_bytes([udp[0], udp[1]]);
        let ulen = u16::from_be_bytes([udp[4], udp[5]]) as usize;
        if ulen < 8 || ulen > udp.len() {
            continue;
        }
        let payload_len = (ulen - 8).min(out.len());
        out[..payload_len].copy_from_slice(&udp[8..8 + payload_len]);
        let mut from = [0u8; 4];
        from.copy_from_slice(&ip[12..16]);
        return Some((from, src_port, payload_len));
    }
    None
}
