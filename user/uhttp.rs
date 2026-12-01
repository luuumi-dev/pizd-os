//! uhttp — HTTP-клиент в Ring 3. Сеть доступна только через системные вызовы:
//! resolve, socket, connect, send, recv.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(argc: u64, argv: *const *const u8) -> ! {
    let mut host_buf = [0u8; 64];
    let host_len = match unsafe { arg(argc, argv, 1, &mut host_buf) } {
        Some(n) => n,
        None => {
            print("usage: uhttp <host> [path]\n");
            exit(1);
        }
    };
    let host = match core::str::from_utf8(&host_buf[..host_len]) {
        Ok(s) => s,
        Err(_) => {
            print("uhttp: bad host\n");
            exit(1);
        }
    };

    let mut path_buf = [0u8; 64];
    let path = match unsafe { arg(argc, argv, 2, &mut path_buf) } {
        Some(n) => core::str::from_utf8(&path_buf[..n]).unwrap_or("/"),
        None => "/",
    };

    let mut ip = [0u8; 4];
    let r = resolve(host, &mut ip);
    if r < 0 {
        print_errno("resolve", r);
        exit(1);
    }
    print("uhttp: ");
    print(host);
    print(" -> ");
    print_i64(ip[0] as i64);
    print(".");
    print_i64(ip[1] as i64);
    print(".");
    print_i64(ip[2] as i64);
    print(".");
    print_i64(ip[3] as i64);
    print(":80\n");

    let fd = socket_tcp();
    if fd < 0 {
        print_errno("socket", fd);
        exit(1);
    }
    let r = connect(fd as u64, ip, 80);
    if r < 0 {
        print_errno("connect", r);
        exit(1);
    }

    let mut request = [0u8; 256];
    let mut len = 0usize;
    for part in [
        "GET ",
        path,
        " HTTP/1.0\r\nHost: ",
        host,
        "\r\nConnection: close\r\n\r\n",
    ] {
        let bytes = part.as_bytes();
        let n = bytes.len().min(request.len() - len);
        request[len..len + n].copy_from_slice(&bytes[..n]);
        len += n;
    }
    let r = send(fd as u64, &request[..len]);
    if r < 0 {
        print_errno("send", r);
        exit(1);
    }

    let mut total = 0usize;
    let mut shown = 0usize;
    loop {
        let mut buf = [0u8; 512];
        let n = recv(fd as u64, &mut buf);
        if n < 0 {
            print_errno("recv", n);
            break;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
        if shown < 320 {
            let take = (n as usize).min(320 - shown);
            if let Ok(text) = core::str::from_utf8(&buf[..take]) {
                print(text);
            }
            shown += take;
        }
        if total > 8192 {
            break;
        }
    }
    close(fd as u64);
    print("\nuhttp: received ");
    print_i64(total as i64);
    print(" bytes\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
