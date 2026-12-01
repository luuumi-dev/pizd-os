//! Минимальный сетевой стек: Ethernet, ARP, IPv4, ICMP.
//!
//! Адресация фиксирована под QEMU user-mode networking (slirp): гость получает
//! 10.0.2.15, шлюз 10.0.2.2. Настраиваемый адрес появится вместе с DHCP и
//! нормальной моделью интерфейсов.

pub mod dns;
pub mod socket;
pub mod tcp;
pub mod udp;

use crate::arch::x86_64::{io::hlt, pit};
use crate::drivers::virtio_net;

pub const OUR_IP: [u8; 4] = [10, 0, 2, 15];
pub const GATEWAY: [u8; 4] = [10, 0, 2, 2];

const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
const ETH_ARP: u16 = 0x0806;
const ETH_IPV4: u16 = 0x0800;
const IPPROTO_ICMP: u8 = 1;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;
/// Таймаут ожидания в тиках PIT (100 Гц), то есть одна секунда.
const TIMEOUT_TICKS: u64 = 100;
/// Максимум полезной нагрузки IPv4-пакета: MTU 1500 минус заголовок IP.
/// Верхние уровни обязаны выводить свой размер сегмента из этой величины.
pub const MAX_IP_PAYLOAD: usize = 1500 - 20;

pub enum Incoming {
    Arp { ip: [u8; 4], mac: [u8; 6] },
    IcmpReply { from: [u8; 4], seq: u16 },
}

/// 16-битная контрольная сумма Интернета.
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn write_eth(frame: &mut [u8], dst: [u8; 6], ethertype: u16) {
    frame[0..6].copy_from_slice(&dst);
    frame[6..12].copy_from_slice(&virtio_net::mac());
    frame[12..14].copy_from_slice(&ethertype.to_be_bytes());
}

pub fn arp_request(target: [u8; 4]) -> Result<(), &'static str> {
    let mut frame = [0u8; 64];
    write_eth(&mut frame, BROADCAST_MAC, ETH_ARP);
    let arp = &mut frame[14..];
    arp[0..2].copy_from_slice(&1u16.to_be_bytes()); // htype: Ethernet
    arp[2..4].copy_from_slice(&ETH_IPV4.to_be_bytes()); // ptype: IPv4
    arp[4] = 6;
    arp[5] = 4;
    arp[6..8].copy_from_slice(&1u16.to_be_bytes()); // request
    arp[8..14].copy_from_slice(&virtio_net::mac());
    arp[14..18].copy_from_slice(&OUR_IP);
    arp[18..24].copy_from_slice(&[0u8; 6]);
    arp[24..28].copy_from_slice(&target);
    virtio_net::send_frame(&frame[..42])
}

pub fn icmp_echo(target_mac: [u8; 6], target: [u8; 4], seq: u16) -> Result<(), &'static str> {
    let mut frame = [0u8; 128];
    write_eth(&mut frame, target_mac, ETH_IPV4);

    let payload = 4usize;
    let total = 20 + 8 + payload;
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[1] = 0;
    ip[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&1u16.to_be_bytes());
    ip[6..8].copy_from_slice(&0u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = IPPROTO_ICMP;
    ip[10..12].copy_from_slice(&0u16.to_be_bytes());
    ip[12..16].copy_from_slice(&OUR_IP);
    ip[16..20].copy_from_slice(&target);
    let header_sum = checksum(&frame[14..34]);
    frame[24..26].copy_from_slice(&header_sum.to_be_bytes());

    let icmp = &mut frame[34..34 + 8 + payload];
    icmp[0] = ICMP_ECHO_REQUEST;
    icmp[1] = 0;
    icmp[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
    icmp[6..8].copy_from_slice(&seq.to_be_bytes());
    icmp[8..12].copy_from_slice(&[1, 2, 3, 4]);
    let icmp_sum = checksum(&frame[34..34 + 8 + payload]);
    frame[36..38].copy_from_slice(&icmp_sum.to_be_bytes());

    virtio_net::send_frame(&frame[..14 + total])
}

/// Разбирает входящий кадр и возвращает то, что нам нужно.
pub fn handle(frame: &[u8]) -> Option<Incoming> {
    if frame.len() < 14 {
        return None;
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    match ethertype {
        ETH_ARP => {
            if frame.len() < 42 {
                return None;
            }
            let arp = &frame[14..];
            if u16::from_be_bytes([arp[6], arp[7]]) != 2 {
                return None; // только ответы
            }
            let mut ip = [0u8; 4];
            ip.copy_from_slice(&arp[14..18]);
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&arp[8..14]);
            Some(Incoming::Arp { ip, mac })
        }
        ETH_IPV4 => {
            if frame.len() < 34 {
                return None;
            }
            let ip = &frame[14..];
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            if ihl < 20 || ip[9] != IPPROTO_ICMP {
                return None;
            }
            let mut from = [0u8; 4];
            from.copy_from_slice(&ip[12..16]);
            let icmp = &frame[14 + ihl..];
            if icmp.len() < 8 || icmp[0] != ICMP_ECHO_REPLY {
                return None;
            }
            let seq = u16::from_be_bytes([icmp[6], icmp[7]]);
            Some(Incoming::IcmpReply { from, seq })
        }
        _ => None,
    }
}

fn wait_for_frame(deadline_start: u64) -> Option<[u8; 2048]> {
    let mut buf = [0u8; 2048];
    while pit::jiffies().wrapping_sub(deadline_start) < TIMEOUT_TICKS {
        if virtio_net::recv_frame(&mut buf).is_some() {
            return Some(buf);
        }
        unsafe { hlt(); }
    }
    None
}

/// Принимает IPv4-пакет. Возвращает (источник, протокол, смещение и длина
/// полезной нагрузки внутри `buf`).
pub fn recv_ip(buf: &mut [u8; 2048], timeout_ticks: u64) -> Option<([u8; 4], u8, usize, usize)> {
    let start = pit::jiffies();
    while pit::jiffies().wrapping_sub(start) < timeout_ticks {
        let Some(n) = virtio_net::recv_frame(buf) else {
            unsafe { hlt(); }
            continue;
        };
        if n < 34 || u16::from_be_bytes([buf[12], buf[13]]) != ETH_IPV4 {
            continue;
        }
        let ip = &buf[14..n];
        let ihl = ((ip[0] & 0x0F) as usize) * 4;
        if ihl < 20 {
            continue;
        }
        let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
        let end = (14 + total).min(n);
        if 14 + ihl > end {
            continue;
        }
        let mut src = [0u8; 4];
        src.copy_from_slice(&ip[12..16]);
        return Some((src, ip[9], 14 + ihl, end - (14 + ihl)));
    }
    None
}

/// Разрешает IPv4-адрес в MAC через ARP.
pub fn resolve_mac(target: [u8; 4]) -> Result<[u8; 6], &'static str> {
    arp_request(target)?;
    let start = pit::jiffies();
    while pit::jiffies().wrapping_sub(start) < TIMEOUT_TICKS {
        let Some(buf) = wait_for_frame(pit::jiffies()) else {
            break;
        };
        if let Some(Incoming::Arp { ip, mac }) = handle(&buf) {
            if ip == target {
                return Ok(mac);
            }
        }
    }
    Err("no ARP reply")
}

/// Находится ли адрес в нашей подсети (10.0.2.0/24).
fn on_link(ip: [u8; 4]) -> bool {
    ip[0] == OUR_IP[0] && ip[1] == OUR_IP[1] && ip[2] == OUR_IP[2]
}

/// MAC для следующего шага: сам адресат, если он в нашей подсети, иначе шлюз.
pub fn route_mac(dst: [u8; 4]) -> Result<[u8; 6], &'static str> {
    if on_link(dst) {
        resolve_mac(dst)
    } else {
        resolve_mac(GATEWAY)
    }
}

/// Собирает и отправляет IPv4-пакет с заданным протоколом.
pub fn send_ip(
    dst_mac: [u8; 6],
    dst_ip: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> Result<(), &'static str> {
    if payload.len() > MAX_IP_PAYLOAD {
        return Err("payload too large");
    }
    let mut frame = [0u8; 1600];
    write_eth(&mut frame, dst_mac, ETH_IPV4);
    let total = 20 + payload.len();
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[1] = 0;
    ip[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&2u16.to_be_bytes());
    ip[6..8].copy_from_slice(&0u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = proto;
    ip[10..12].copy_from_slice(&0u16.to_be_bytes());
    ip[12..16].copy_from_slice(&OUR_IP);
    ip[16..20].copy_from_slice(&dst_ip);
    let sum = checksum(&frame[14..34]);
    frame[24..26].copy_from_slice(&sum.to_be_bytes());
    frame[34..34 + payload.len()].copy_from_slice(payload);
    virtio_net::send_frame(&frame[..14 + total])
}

/// Ждёт кадр до истечения таймаута, начиная с `start`.
pub fn recv_until(start: u64, buf: &mut [u8; 2048]) -> Option<usize> {
    while pit::jiffies().wrapping_sub(start) < TIMEOUT_TICKS {
        if let Some(n) = virtio_net::recv_frame(buf) {
            return Some(n);
        }
        unsafe { hlt(); }
    }
    None
}

/// Отправляет ICMP echo и ждёт ответ. Возвращает время в тиках PIT.
pub fn ping(target: [u8; 4]) -> Result<u64, &'static str> {
    if !virtio_net::is_ready() {
        return Err("no network device");
    }

    let mac = route_mac(target)?;

    icmp_echo(mac, target, 1)?;
    let sent = pit::jiffies();
    while pit::jiffies().wrapping_sub(sent) < TIMEOUT_TICKS {
        let Some(buf) = wait_for_frame(pit::jiffies()) else {
            break;
        };
        if let Some(Incoming::IcmpReply { from, seq }) = handle(&buf) {
            if from == target && seq == 1 {
                return Ok(pit::jiffies().wrapping_sub(sent));
            }
        }
    }
    Err("no ICMP reply")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_of_valid_header_is_zero() {
        // Заголовок с уже посчитанной суммой должен давать 0 при пересчёте.
        let mut header = [0u8; 20];
        header[0] = 0x45;
        header[2..4].copy_from_slice(&40u16.to_be_bytes());
        header[8] = 64;
        header[9] = IPPROTO_ICMP;
        header[12..16].copy_from_slice(&OUR_IP);
        header[16..20].copy_from_slice(&GATEWAY);
        let sum = checksum(&header);
        header[10..12].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(checksum(&header), 0);
    }

    #[test]
    fn icmp_checksum_roundtrip() {
        let mut data = [0u8; 12];
        data[0] = ICMP_ECHO_REQUEST;
        data[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
        data[6..8].copy_from_slice(&1u16.to_be_bytes());
        data[8..12].copy_from_slice(&[1, 2, 3, 4]);
        let sum = checksum(&data);
        data[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(checksum(&data), 0);
    }
}
