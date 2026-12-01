//! uedit — построчный редактор в Ring 3, сохраняющий файл через системные вызовы.
//!
//! Работает и с `/mnt/<name>` (постоянный диск), и с RamFS. Показывает текущее
//! содержимое, добавляет строки, сохраняет по '.'.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

#[no_mangle]
pub extern "C" fn _start(argc: u64, argv: *const *const u8) -> ! {
    let mut path_buf = [0u8; 64];
    // Аргумент из оболочки, иначе спрашиваем путь интерактивно.
    let n = match unsafe { arg(argc, argv, 1, &mut path_buf) } {
        Some(n) => n,
        None => {
            print("edit file: ");
            let r = read_line(&mut path_buf);
            if r < 0 {
                print_errno("read", r);
                exit(1);
            }
            r as usize
        }
    };
    let path = match core::str::from_utf8(&path_buf[..n]) {
        Ok(p) => p.trim(),
        Err(_) => {
            print("uedit: path is not valid UTF-8\n");
            exit(1);
        }
    };
    if path.is_empty() {
        print("uedit: empty path\n");
        exit(1);
    }

    let mut doc = [0u8; 4096];
    let mut len = 0usize;
    let r = fread(path, &mut doc);
    if r > 0 {
        len = r as usize;
        print("--- current content ---\n");
        write(1, &doc[..len]);
        print("--- end ---\n");
    } else if r != -2 {
        // -ENOENT означает новый файл; любую другую ошибку показываем.
        print_errno(path, r);
        exit(1);
    }

    print("type lines, '.' saves and exits, Ctrl+C aborts\n");
    let mut line = [0u8; 128];
    loop {
        print("> ");
        let got = read_line(&mut line);
        if got < 0 {
            print("\naborted, nothing saved\n");
            exit(1);
        }
        let s = &line[..got as usize];
        if s == b"." {
            break;
        }
        if len + s.len() + 1 > doc.len() {
            print("uedit: buffer full (4096 bytes), save what you have\n");
            continue;
        }
        doc[len..len + s.len()].copy_from_slice(s);
        len += s.len();
        doc[len] = b'\n';
        len += 1;
    }

    let w = fwrite(path, &doc[..len]);
    if w < 0 {
        print_errno("save", w);
        exit(1);
    }
    print("saved ");
    print_i64(len as i64);
    print(" bytes to ");
    print(path);
    print("\n");
    exit(0);
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
