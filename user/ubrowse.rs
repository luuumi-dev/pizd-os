//! ubrowse — HTTP-клиент и HTML→текст для браузера рабочего стола.
//!
//! Протокол: в stdin приходит одна строка URL (`host[/path]`), в stdout
//! уходит строка `@status <строка состояния>`, затем текст страницы,
//! перенесённый по 96 колонкам. Сеть — только через syscalls (resolve,
//! socket, connect, send, recv), поэтому процесс можно убить в любой момент.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

const WIDTH: usize = 96;
const OUT_CAP: usize = 12000;
const BODY_CAP: usize = 96 * 1024;

fn out_raw(bytes: &[u8]) {
    let mut off = 0usize;
    while off < bytes.len() {
        let n = write(1, &bytes[off..]);
        if n <= 0 {
            break;
        }
        off += n as usize;
    }
}

struct Page {
    // Заголовки HTTP.
    in_headers: bool,
    hdr_tail: [u8; 4],
    hdr_n: usize,
    hdr_line: [u8; 72],
    hdr_len: usize,
    hdr_done: bool,
    status: [u8; 72],
    status_len: usize,
    status_sent: bool,
    // Тело.
    in_tag: bool,
    closing: bool,
    tag_done: bool,
    tag: [u8; 12],
    tag_len: usize,
    skip: u8,
    in_entity: bool,
    entity: [u8; 10],
    entity_len: usize,
    pending_space: bool,
    line: [u8; 112],
    line_len: usize,
    last_newline: bool,
    out_total: usize,
    truncated: bool,
}

impl Page {
    fn new() -> Self {
        Self {
            in_headers: true,
            hdr_tail: [0; 4],
            hdr_n: 0,
            hdr_line: [0; 72],
            hdr_len: 0,
            hdr_done: false,
            status: [0; 72],
            status_len: 0,
            status_sent: false,
            in_tag: false,
            closing: false,
            tag_done: false,
            tag: [0; 12],
            tag_len: 0,
            skip: 0,
            in_entity: false,
            entity: [0; 10],
            entity_len: 0,
            pending_space: false,
            line: [0; 112],
            line_len: 0,
            last_newline: true,
            out_total: 0,
            truncated: false,
        }
    }

    fn out(&mut self, bytes: &[u8]) {
        if self.truncated {
            return;
        }
        if self.out_total + bytes.len() > OUT_CAP {
            self.truncated = true;
            return;
        }
        self.out_total += bytes.len();
        out_raw(bytes);
    }

    fn set_status(&mut self, s: &str) {
        let b = s.as_bytes();
        let n = b.len().min(self.status.len());
        self.status[..n].copy_from_slice(&b[..n]);
        self.status_len = n;
    }

    fn send_status(&mut self) {
        if self.status_sent {
            return;
        }
        self.status_sent = true;
        out_raw(b"@status ");
        if self.status_len == 0 {
            out_raw(b"\xd0\xbd\xd0\xb5\xd1\x82 \xd1\x81\xd1\x82\xd0\xb0\xd1\x82\xd1\x83\xd1\x81\xd0\xb0");
        } else {
            out_raw(&self.status[..self.status_len]);
        }
        out_raw(b"\n");
    }

    fn finish_status(&mut self) {
        if !self.status_sent {
            if self.status_len == 0 {
                self.set_status("нет ответа");
            }
            self.send_status();
        }
    }

    fn flush_line(&mut self) {
        let mut end = self.line_len;
        while end > 0 && (self.line[end - 1] == b' ' || self.line[end - 1] == b'\t') {
            end -= 1;
        }
        if end > 0 {
            let mut tmp = [0u8; 112];
            tmp[..end].copy_from_slice(&self.line[..end]);
            self.out(&tmp[..end]);
            self.out(b"\n");
            self.last_newline = true;
        }
        self.line_len = 0;
    }

    fn append_break(&mut self) {
        if self.in_headers || self.skip != 0 {
            return;
        }
        if self.line_len > 0 {
            self.flush_line();
        } else if !self.last_newline {
            self.out(b"\n");
            self.last_newline = true;
        }
        self.pending_space = false;
    }

    fn wrap(&mut self) {
        let len = self.line_len;
        let mut sp: Option<usize> = None;
        let mut i = len;
        while i > 0 {
            i -= 1;
            if self.line[i] == b' ' {
                sp = Some(i);
                break;
            }
        }
        let (emit_len, rest_start) = match sp {
            Some(i) if i > 0 => (i, i + 1),
            _ => (len, len),
        };
        let mut tmp = [0u8; 112];
        tmp[..emit_len].copy_from_slice(&self.line[..emit_len]);
        self.out(&tmp[..emit_len]);
        self.out(b"\n");
        self.last_newline = true;
        let rest = len - rest_start;
        for k in 0..rest {
            self.line[k] = self.line[rest_start + k];
        }
        self.line_len = rest;
    }

    fn push(&mut self, b: u8) {
        if self.line_len >= WIDTH {
            self.wrap();
        }
        if self.line_len < self.line.len() {
            self.line[self.line_len] = b;
            self.line_len += 1;
            self.last_newline = false;
        }
    }

    fn append_text(&mut self, b: u8) {
        if self.skip != 0 {
            return;
        }
        if self.pending_space {
            if self.line_len > 0 {
                self.push(b' ');
            }
            self.pending_space = false;
        }
        self.push(b);
    }

    fn text_byte(&mut self, b: u8) {
        if self.skip != 0 {
            return;
        }
        if self.in_entity {
            if b == b';' {
                self.resolve_entity();
                self.in_entity = false;
                self.entity_len = 0;
                return;
            }
            if (b.is_ascii_alphanumeric() || b == b'#') && self.entity_len < self.entity.len() {
                self.entity[self.entity_len] = b;
                self.entity_len += 1;
                return;
            }
            // Не сущность: выводим как обычный текст.
            self.flush_entity_raw();
            self.in_entity = false;
            self.entity_len = 0;
            // текущий байт обрабатываем как обычный
            self.text_byte(b);
            return;
        }
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                self.pending_space = true;
            }
            b'<' => {
                self.in_tag = true;
                self.closing = false;
                self.tag_done = false;
                self.tag_len = 0;
            }
            b'&' => {
                self.in_entity = true;
                self.entity_len = 0;
            }
            b if b >= 0x20 => self.append_text(b),
            _ => {}
        }
    }

    fn flush_entity_raw(&mut self) {
        self.append_text(b'&');
        let mut tmp = [0u8; 10];
        let n = self.entity_len;
        tmp[..n].copy_from_slice(&self.entity[..n]);
        for k in 0..n {
            self.append_text(tmp[k]);
        }
    }

    fn resolve_entity(&mut self) {
        let n = self.entity_len;
        let e = &self.entity[..n];
        match e {
            b"amp" => self.append_text(b'&'),
            b"lt" => self.append_text(b'<'),
            b"gt" => self.append_text(b'>'),
            b"quot" => self.append_text(b'"'),
            b"apos" | b"#39" | b"#x27" => self.append_text(b'\''),
            b"nbsp" => self.pending_space = true,
            b"mdash" => {
                self.append_text(0xE2);
                self.append_text(0x80);
                self.append_text(0x94);
            }
            b"ndash" => {
                self.append_text(0xE2);
                self.append_text(0x80);
                self.append_text(0x93);
            }
            _ => {}
        }
    }

    fn finish_tag(&mut self) {
        let name = &self.tag[..self.tag_len];
        let is = |s: &[u8]| name == s;
        if self.closing {
            if is(b"script") && self.skip == 1 {
                self.skip = 0;
            } else if is(b"style") && self.skip == 2 {
                self.skip = 0;
            }
        } else if is(b"script") {
            self.skip = 1;
        } else if is(b"style") {
            self.skip = 2;
        }
        if is(b"p") || is(b"div") || is(b"br") || is(b"li") || is(b"tr")
            || is(b"ul") || is(b"ol") || is(b"table") || is(b"section")
            || is(b"article") || is(b"header") || is(b"footer") || is(b"pre")
            || is(b"h1") || is(b"h2") || is(b"h3") || is(b"h4") || is(b"h5") || is(b"h6")
        {
            self.append_break();
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.in_headers {
                if !self.hdr_done {
                    if b == b'\n' {
                        self.parse_status_line();
                        self.hdr_done = true;
                    } else if b != b'\r' && self.hdr_len < self.hdr_line.len() {
                        self.hdr_line[self.hdr_len] = b;
                        self.hdr_len += 1;
                    }
                }
                self.hdr_tail[self.hdr_n % 4] = b;
                self.hdr_n += 1;
                if self.hdr_n >= 4 {
                    let a = self.hdr_tail[(self.hdr_n - 4) % 4];
                    let c = self.hdr_tail[(self.hdr_n - 3) % 4];
                    let d = self.hdr_tail[(self.hdr_n - 2) % 4];
                    let e = self.hdr_tail[(self.hdr_n - 1) % 4];
                    if a == b'\r' && c == b'\n' && d == b'\r' && e == b'\n' {
                        self.in_headers = false;
                        self.finish_status();
                    }
                }
                continue;
            }
            if self.in_tag {
                if b == b'>' {
                    self.finish_tag();
                    self.in_tag = false;
                    continue;
                }
                if !self.tag_done {
                    if self.tag_len == 0 && b == b'/' {
                        self.closing = true;
                    } else if b.is_ascii_alphanumeric() {
                        if self.tag_len < self.tag.len() {
                            self.tag[self.tag_len] = b.to_ascii_lowercase();
                            self.tag_len += 1;
                        }
                    } else if self.tag_len > 0 {
                        self.tag_done = true;
                    }
                }
                continue;
            }
            if b == b'<' {
                self.in_tag = true;
                self.closing = false;
                self.tag_done = false;
                self.tag_len = 0;
                continue;
            }
            self.text_byte(b);
        }
    }

    fn parse_status_line(&mut self) {
        let mut end = self.hdr_len;
        while end > 0 && self.hdr_line[end - 1] == b'\r' {
            end -= 1;
        }
        if end > 0 {
            let b = &self.hdr_line[..end];
            let n = end.min(self.status.len());
            self.status[..n].copy_from_slice(&b[..n]);
            self.status_len = n;
        }
    }

    fn finish(&mut self) {
        self.finish_status();
        if self.in_entity {
            self.flush_entity_raw();
            self.in_entity = false;
        }
        if self.line_len > 0 {
            self.flush_line();
        } else if !self.last_newline {
            self.out(b"\n");
        }
        if self.truncated {
            out_raw(b"\n[\xd1\x81\xd1\x82\xd1\x80\xd0\xb0\xd0\xbd\xd0\xb8\xd1\x86\xd0\xb0 \xd0\xbe\xd0\xb1\xd1\x80\xd0\xb5\xd0\xb7\xd0\xb0\xd0\xbd\xd0\xb0]\n");
        }
    }
}

/// Читает строку URL из stdin (pipe) до '\n' или EOF.
fn read_url(buf: &mut [u8]) -> usize {
    let mut len = 0usize;
    let mut chunk = [0u8; 64];
    'outer: loop {
        let n = read(0, &mut chunk);
        if n <= 0 {
            break;
        }
        for &b in &chunk[..n as usize] {
            if b == b'\n' || b == b'\r' {
                break 'outer;
            }
            if len < buf.len() {
                buf[len] = b;
                len += 1;
            }
        }
    }
    len
}

fn fail_status(msg: &str) -> ! {
    out_raw(b"@status ");
    out_raw(msg.as_bytes());
    out_raw(b"\n");
    exit(1);
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let mut url_buf = [0u8; 160];
    let url_len = read_url(&mut url_buf);
    let url = match core::str::from_utf8(&url_buf[..url_len]) {
        Ok(s) => s.trim(),
        Err(_) => fail_status("ошибка: URL не в UTF-8"),
    };
    if url.is_empty() {
        fail_status("ошибка: пустой адрес");
    }
    if url.starts_with("https://") {
        fail_status("ошибка: поддерживается только http://");
    }
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let (host_raw, path_raw) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = match host_raw.find(':') {
        Some(i) if &host_raw[i..] != ":80" => fail_status("ошибка: только порт 80"),
        Some(i) => &host_raw[..i],
        None => host_raw,
    };
    if host.is_empty() {
        fail_status("ошибка: пустой хост");
    }
    let path = if path_raw.is_empty() { "/" } else { path_raw };

    let mut ip = [0u8; 4];
    let r = resolve(host, &mut ip);
    if r < 0 {
        fail_status("ошибка: DNS не разрешил имя");
    }
    let fd = socket_tcp();
    if fd < 0 {
        fail_status("ошибка: нет сокета");
    }
    let r = connect(fd as u64, ip, 80);
    if r < 0 {
        close(fd as u64);
        fail_status("ошибка: соединение не установлено");
    }

    let mut req = [0u8; 512];
    let mut qlen = 0usize;
    let mut append = |part: &[u8]| {
        let n = part.len().min(req.len() - qlen);
        req[qlen..qlen + n].copy_from_slice(&part[..n]);
        qlen += n;
    };
    append(b"GET ");
    append(path.as_bytes());
    append(b" HTTP/1.0\r\nHost: ");
    append(host.as_bytes());
    append(b"\r\nUser-Agent: pizd-os-ubrowse/1.0\r\nConnection: close\r\n\r\n");
    let r = send(fd as u64, &req[..qlen]);
    if r < 0 {
        close(fd as u64);
        fail_status("ошибка: запрос не отправлен");
    }

    let mut page = Page::new();
    let mut total = 0usize;
    let mut buf = [0u8; 1024];
    let mut err: &'static str = "";
    loop {
        let n = recv(fd as u64, &mut buf);
        if n < 0 {
            err = "ошибка приёма";
            break;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
        page.feed(&buf[..n as usize]);
        if total >= BODY_CAP || page.truncated {
            break;
        }
    }
    close(fd as u64);
    if !page.status_sent {
        // До заголовков дело не дошло — показываем причину.
        if !err.is_empty() {
            fail_status("ошибка: сервер не ответил");
        }
    }
    if !err.is_empty() {
        if page.line_len > 0 {
            page.flush_line();
        }
        page.out("\n[ошибка: сервер не ответил]\n".as_bytes());
    }
    page.finish();
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
