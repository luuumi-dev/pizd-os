//! DNS-клиент: A-запись через UDP.
//!
//! Сервер фиксирован (10.0.2.3 в QEMU user networking). Имена сжимаются
//! указателями, поэтому разбор ответа умеет пропускать и метки, и указатели.

use crate::net::udp;

const DNS_SERVER: [u8; 4] = [10, 0, 2, 3];
const DNS_PORT: u16 = 53;
const LOCAL_PORT: u16 = 5555;
const TIMEOUT_TICKS: u64 = 200;

fn build_query(out: &mut [u8], name: &str) -> Result<usize, &'static str> {
    out[..12].fill(0);
    out[0..2].copy_from_slice(&0x1234u16.to_be_bytes());
    out[2..4].copy_from_slice(&0x0100u16.to_be_bytes()); // рекурсия желательна
    out[4..6].copy_from_slice(&1u16.to_be_bytes()); // один вопрос

    let mut pos = 12usize;
    for label in name.split('.') {
        if label.is_empty() {
            return Err("bad name");
        }
        if label.len() > 63 || pos + 1 + label.len() >= out.len() {
            return Err("name too long");
        }
        out[pos] = label.len() as u8;
        pos += 1;
        out[pos..pos + label.len()].copy_from_slice(label.as_bytes());
        pos += label.len();
    }
    out[pos] = 0;
    pos += 1;
    out[pos..pos + 2].copy_from_slice(&1u16.to_be_bytes()); // A
    out[pos + 2..pos + 4].copy_from_slice(&1u16.to_be_bytes()); // IN
    Ok(pos + 4)
}

/// Пропускает имя в ответе: метки или указатель сжатия.
fn skip_name(msg: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *msg.get(pos)?;
        if len == 0 {
            return Some(pos + 1);
        }
        if len & 0xC0 == 0xC0 {
            // Указатель: два байта, дальше имя не идёт.
            return Some(pos + 2);
        }
        pos += 1 + len as usize;
    }
}

pub fn parse_answer(msg: &[u8]) -> Result<[u8; 4], &'static str> {
    if msg.len() < 12 {
        return Err("short DNS reply");
    }
    if u16::from_be_bytes([msg[0], msg[1]]) != 0x1234 {
        return Err("DNS id mismatch");
    }
    let flags = u16::from_be_bytes([msg[2], msg[3]]);
    if flags & 0x8000 == 0 {
        return Err("not a DNS response");
    }
    if flags & 0x000F != 0 {
        return Err("DNS error code");
    }
    let questions = u16::from_be_bytes([msg[4], msg[5]]) as usize;
    let answers = u16::from_be_bytes([msg[6], msg[7]]) as usize;

    let mut pos = 12usize;
    for _ in 0..questions {
        pos = skip_name(msg, pos).ok_or("bad DNS question")?;
        pos += 4;
    }
    for _ in 0..answers {
        pos = skip_name(msg, pos).ok_or("bad DNS answer")?;
        if pos + 10 > msg.len() {
            return Err("truncated DNS answer");
        }
        let rtype = u16::from_be_bytes([msg[pos], msg[pos + 1]]);
        let rdlen = u16::from_be_bytes([msg[pos + 8], msg[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > msg.len() {
            return Err("truncated DNS rdata");
        }
        if rtype == 1 && rdlen == 4 {
            let mut ip = [0u8; 4];
            ip.copy_from_slice(&msg[pos..pos + 4]);
            return Ok(ip);
        }
        pos += rdlen;
    }
    Err("no A record")
}

pub fn resolve(name: &str) -> Result<[u8; 4], &'static str> {
    let mut query = [0u8; 256];
    let qlen = build_query(&mut query, name)?;
    udp::send(DNS_SERVER, LOCAL_PORT, DNS_PORT, &query[..qlen])?;
    let mut reply = [0u8; 1500];
    let (_, _, n) = udp::recv(LOCAL_PORT, &mut reply, TIMEOUT_TICKS).ok_or("no DNS reply")?;
    parse_answer(&reply[..n])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encodes_labels() {
        let mut buf = [0u8; 256];
        let n = build_query(&mut buf, "example.com").unwrap();
        assert_eq!(buf[12], 7);
        assert_eq!(&buf[13..20], b"example");
        assert_eq!(buf[20], 3);
        assert_eq!(&buf[21..24], b"com");
        assert_eq!(buf[24], 0);
        assert_eq!(&buf[25..29], &[0, 1, 0, 1]);
        assert_eq!(n, 29);
    }

    #[test]
    fn answer_with_compressed_name_parses() {
        let mut msg = [0u8; 64];
        msg[0..2].copy_from_slice(&0x1234u16.to_be_bytes());
        msg[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
        msg[4..6].copy_from_slice(&1u16.to_be_bytes());
        msg[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut pos = 12;
        // вопрос: example.com A IN
        msg[pos] = 7;
        msg[pos + 1..pos + 8].copy_from_slice(b"example");
        pos += 8;
        msg[pos] = 3;
        msg[pos + 1..pos + 4].copy_from_slice(b"com");
        pos += 4;
        msg[pos] = 0;
        pos += 1;
        msg[pos..pos + 4].copy_from_slice(&[0, 1, 0, 1]);
        pos += 4;
        // ответ: указатель на имя, тип A, класс IN, ttl, rdlen 4, адрес
        msg[pos..pos + 2].copy_from_slice(&[0xC0, 0x0C]);
        pos += 2;
        msg[pos..pos + 2].copy_from_slice(&1u16.to_be_bytes());
        msg[pos + 2..pos + 4].copy_from_slice(&1u16.to_be_bytes());
        msg[pos + 4..pos + 8].copy_from_slice(&60u32.to_be_bytes());
        msg[pos + 8..pos + 10].copy_from_slice(&4u16.to_be_bytes());
        msg[pos + 10..pos + 14].copy_from_slice(&[93, 184, 216, 34]);
        assert_eq!(parse_answer(&msg).unwrap(), [93, 184, 216, 34]);
    }

    #[test]
    fn error_response_is_rejected() {
        let mut msg = [0u8; 16];
        msg[0..2].copy_from_slice(&0x1234u16.to_be_bytes());
        msg[2..4].copy_from_slice(&0x8183u16.to_be_bytes()); // NXDOMAIN
        assert!(parse_answer(&msg).is_err());
    }
}
