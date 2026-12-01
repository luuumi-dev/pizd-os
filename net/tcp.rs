//! Минимальный TCP-клиент: установка соединения, отправка, приём, закрытие.
//!
//! Без ретрансмиссий, без масштабирования окна и без SACK. Отправка сегментируется
//! по MSS, приём буферизуется: подтверждается только то, что действительно
//! сохранено, и данные, пришедшие вместе с ACK, не выбрасываются.

use crate::arch::x86_64::pit;
use crate::net::{recv_ip, route_mac, send_ip, OUR_IP};

const PROTO_TCP: u8 = 6;
const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;
const TIMEOUT_TICKS: u64 = 300;
const WINDOW: u16 = 64240;
/// Заголовок TCP без опций.
pub const TCP_HEADER: usize = 20;
/// Максимальный размер полезной нагрузки сегмента выводится из предела IP,
/// а не задаётся отдельно: иначе TCP и IP расходятся в ограничениях.
pub const MSS: usize = crate::net::MAX_IP_PAYLOAD - TCP_HEADER;
/// Буфер принятых, но ещё не прочитанных данных.
pub const RX_CAP: usize = 4096;

#[derive(Copy, Clone)]
pub struct Conn {
    pub dst: [u8; 4],
    pub mac: [u8; 6],
    pub local_port: u16,
    pub remote_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub rx: [u8; RX_CAP],
    pub rx_len: usize,
    pub rx_pos: usize,
    pub fin: bool,
}

impl Conn {
    pub const fn empty() -> Self {
        Self {
            dst: [0; 4],
            mac: [0; 6],
            local_port: 0,
            remote_port: 0,
            seq: 0,
            ack: 0,
            rx: [0; RX_CAP],
            rx_len: 0,
            rx_pos: 0,
            fin: false,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.local_port != 0
    }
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

/// Собирает сегмент. Возвращает 0, если он не помещается в буфер.
fn build(c: &Conn, flags: u8, payload: &[u8], out: &mut [u8]) -> usize {
    let len = 20 + payload.len();
    if len > out.len() {
        return 0;
    }
    out[..len].fill(0);
    out[0..2].copy_from_slice(&c.local_port.to_be_bytes());
    out[2..4].copy_from_slice(&c.remote_port.to_be_bytes());
    out[4..8].copy_from_slice(&c.seq.to_be_bytes());
    out[8..12].copy_from_slice(&c.ack.to_be_bytes());
    out[12] = 5 << 4;
    out[13] = flags;
    out[14..16].copy_from_slice(&WINDOW.to_be_bytes());
    out[20..20 + payload.len()].copy_from_slice(payload);
    let sum = tcp_checksum(OUR_IP, c.dst, &out[..len]);
    out[16..18].copy_from_slice(&sum.to_be_bytes());
    len
}

fn send_ack(c: &Conn) -> Result<(), &'static str> {
    let mut seg = [0u8; 64];
    let n = build(c, ACK, &[], &mut seg);
    if n == 0 {
        return Err("segment too large");
    }
    send_ip(c.mac, c.dst, PROTO_TCP, &seg[..n])
}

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

/// Кладёт принятые данные в буфер, компактируя прочитанное.
fn absorb(c: &mut Conn, data: &[u8]) -> usize {
    if c.rx_pos > 0 {
        let remaining = c.rx_len - c.rx_pos;
        c.rx.copy_within(c.rx_pos..c.rx_len, 0);
        c.rx_len = remaining;
        c.rx_pos = 0;
    }
    let space = RX_CAP - c.rx_len;
    let n = data.len().min(space);
    if n > 0 {
        c.rx[c.rx_len..c.rx_len + n].copy_from_slice(&data[..n]);
        c.rx_len += n;
    }
    n
}

/// Учитывает сегмент: данные, FIN и подтверждение в одном месте.
/// Возвращает true, если в буфер попали новые данные.
fn ingest(c: &mut Conn, s: &Segment, frame: &[u8]) -> Result<bool, &'static str> {
    let mut ack_needed = false;
    let mut stored = false;

    if s.payload_len > 0 {
        if s.seq == c.ack {
            let n = absorb(c, &frame[s.payload_at..s.payload_at + s.payload_len]);
            if n < s.payload_len {
                return Err("receive buffer full");
            }
            c.ack = c.ack.wrapping_add(s.payload_len as u32);
            stored = true;
            ack_needed = true;
        } else {
            // Повтор или сегмент не по порядку: повторяем подтверждение.
            ack_needed = true;
        }
    }

    // FIN занимает одну позицию в sequence space сразу после данных сегмента.
    if s.flags & FIN != 0 && !c.fin && s.seq.wrapping_add(s.payload_len as u32) == c.ack {
        c.ack = c.ack.wrapping_add(1);
        c.fin = true;
        ack_needed = true;
    }

    if ack_needed {
        send_ack(c)?;
    }
    Ok(stored)
}

pub fn connect(dst: [u8; 4], port: u16, local_port: u16) -> Result<Conn, &'static str> {
    let mac = route_mac(dst)?;
    let mut c = Conn {
        dst,
        mac,
        local_port,
        remote_port: port,
        seq: 0x1000_0000,
        ..Conn::empty()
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
        if s.flags & RST != 0 {
            return Err("connection refused");
        }
        if s.flags & (SYN | ACK) == (SYN | ACK) {
            c.ack = s.seq.wrapping_add(1);
            send_ack(&c)?;
            return Ok(c);
        }
    }
    Err("TCP connect timeout")
}

/// Отправляет произвольный буфер, разбивая его по MSS.
pub fn send(c: &mut Conn, data: &[u8]) -> Result<(), &'static str> {
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + MSS).min(data.len());
        let chunk = &data[offset..end];
        let mut seg = [0u8; 1500];
        let n = build(c, ACK | PSH, chunk, &mut seg);
        if n == 0 {
            return Err("segment too large");
        }
        send_ip(c.mac, c.dst, PROTO_TCP, &seg[..n])?;
        c.seq = c.seq.wrapping_add(chunk.len() as u32);
        wait_ack(c)?;
        offset = end;
    }
    Ok(())
}

fn wait_ack(c: &mut Conn) -> Result<(), &'static str> {
    let mut buf = [0u8; 2048];
    let start = pit::jiffies();
    while pit::jiffies().wrapping_sub(start) < TIMEOUT_TICKS {
        let Some(s) = wait_segment(c, &mut buf, TIMEOUT_TICKS) else {
            break;
        };
        if s.flags & RST != 0 {
            return Err("connection reset");
        }
        ingest(c, &s, &buf)?;
        if s.flags & ACK != 0 && s.ack == c.seq {
            return Ok(());
        }
    }
    Err("TCP ack timeout")
}

/// Читает данные. Возвращает 0, когда соединение закрыто.
pub fn recv(c: &mut Conn, out: &mut [u8]) -> Result<usize, &'static str> {
    if c.rx_pos < c.rx_len {
        let n = (c.rx_len - c.rx_pos).min(out.len());
        out[..n].copy_from_slice(&c.rx[c.rx_pos..c.rx_pos + n]);
        c.rx_pos += n;
        return Ok(n);
    }
    if c.fin {
        return Ok(0);
    }

    let mut buf = [0u8; 2048];
    loop {
        let Some(s) = wait_segment(c, &mut buf, TIMEOUT_TICKS) else {
            return Err("TCP receive timeout");
        };
        if s.flags & RST != 0 {
            return Err("connection reset");
        }
        let stored = ingest(c, &s, &buf)?;
        if stored {
            let n = (c.rx_len - c.rx_pos).min(out.len());
            out[..n].copy_from_slice(&c.rx[c.rx_pos..c.rx_pos + n]);
            c.rx_pos += n;
            return Ok(n);
        }
        if c.fin {
            // Данных больше нет: сначала отдаём накопленное, потом EOF.
            if c.rx_pos < c.rx_len {
                let n = (c.rx_len - c.rx_pos).min(out.len());
                out[..n].copy_from_slice(&c.rx[c.rx_pos..c.rx_pos + n]);
                c.rx_pos += n;
                return Ok(n);
            }
            return Ok(0);
        }
    }
}

pub fn close(c: &mut Conn) -> Result<(), &'static str> {
    let mut seg = [0u8; 64];
    let n = build(c, FIN | ACK, &[], &mut seg);
    if n == 0 {
        return Err("segment too large");
    }
    send_ip(c.mac, c.dst, PROTO_TCP, &seg[..n])?;
    c.seq = c.seq.wrapping_add(1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Conn {
        Conn {
            local_port: 40000,
            remote_port: 80,
            dst: [10, 0, 2, 2],
            ..Conn::empty()
        }
    }

    #[test]
    fn build_rejects_oversized_payload() {
        let c = conn();
        let mut small = [0u8; 32];
        assert_eq!(build(&c, ACK, &[0u8; 64], &mut small), 0);

        let mut big = [0u8; 1500];
        assert_eq!(build(&c, ACK | PSH, &[0u8; MSS], &mut big), 20 + MSS);
    }

    #[test]
    fn absorb_keeps_all_bytes_and_compacts() {
        let mut c = conn();
        assert_eq!(absorb(&mut c, b"abcdef"), 6);
        // Прочитали два байта — остаток должен сохраниться при следующей вставке.
        c.rx_pos = 2;
        assert_eq!(absorb(&mut c, b"gh"), 2);
        assert_eq!(&c.rx[..c.rx_len], b"cdefgh");
    }

    #[test]
    fn absorb_reports_overflow_instead_of_dropping() {
        let mut c = conn();
        let chunk = [7u8; RX_CAP];
        assert_eq!(absorb(&mut c, &chunk), RX_CAP);
        assert_eq!(absorb(&mut c, b"more"), 0);
    }

    #[test]
    fn partial_read_does_not_consume_acknowledged_data() {
        let mut c = conn();
        // Сегмент на 6 байт, читаем 2: остаток обязан остаться в буфере.
        absorb(&mut c, b"abcdef");
        c.ack = 6;
        let mut out = [0u8; 2];
        let n = (c.rx_len - c.rx_pos).min(out.len());
        out[..n].copy_from_slice(&c.rx[c.rx_pos..c.rx_pos + n]);
        c.rx_pos += n;
        assert_eq!(&out[..n], b"ab");
        let mut out2 = [0u8; 8];
        let n2 = (c.rx_len - c.rx_pos).min(out2.len());
        out2[..n2].copy_from_slice(&c.rx[c.rx_pos..c.rx_pos + n2]);
        assert_eq!(&out2[..n2], b"cdef");
    }

    #[test]
    fn segment_parse_rejects_other_ports() {
        let c = conn();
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
