//! ush — оболочка в Ring 3. Не имеет доступа к ядру напрямую: всё через syscalls.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

const LINE: usize = 128;
const FILE_BUF: usize = 4096;
const LIST_BUF: usize = 512;

fn help() {
    print("commands:\n");
    print("  help            this text\n");
    print("  ls [path]       list /mnt (or a subdirectory)\n");
    print("  mkdir <path>    create a directory on /mnt\n  cat <file>      print a file\n");
    print("  edit <file>     append lines, '.' saves\n");
    print("  run <file> [a]  start a program and wait for it\n");
    print("  ps              list processes\n  kill <pid>      terminate a process\n  pid             this process id\n");
    print("  exit            leave the shell\n");
    print("paths: /mnt/<name> lives on the disk, other names in RamFS\n");
}

fn cmd_edit(path: &str) {
    let mut doc = [0u8; FILE_BUF];
    let mut len = 0usize;
    let r = fread(path, &mut doc);
    if r > 0 {
        len = r as usize;
        print("--- current content ---\n");
        write(1, &doc[..len]);
        print("--- end ---\n");
    } else if r != -2 {
        print_errno(path, r);
        return;
    }

    print("type lines, '.' saves and exits, Ctrl+C aborts\n");
    let mut line = [0u8; LINE];
    loop {
        print("> ");
        let got = read_line(&mut line);
        if got < 0 {
            print("\naborted, nothing saved\n");
            return;
        }
        let s = &line[..got as usize];
        if s == b"." {
            break;
        }
        if len + s.len() + 1 > doc.len() {
            print("ush: buffer full (4096 bytes)\n");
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
    } else {
        print("saved ");
        print_i64(len as i64);
        print(" bytes to ");
        print(path);
        print("\n");
    }
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    print("ush: ring 3 shell, type 'help'\n");
    let mut line = [0u8; LINE];
    loop {
        print("ush$ ");
        let n = read_line(&mut line);
        if n < 0 {
            // Ctrl+C отменяет текущую строку, но не завершает оболочку.
            print("\n");
            continue;
        }
        let cmd = match core::str::from_utf8(&line[..n as usize]) {
            Ok(s) => s.trim(),
            Err(_) => {
                print("ush: input is not valid UTF-8\n");
                continue;
            }
        };
        if cmd.is_empty() {
            continue;
        }
        let (word, rest) = match cmd.split_once(' ') {
            Some((w, r)) => (w, r.trim()),
            None => (cmd, ""),
        };
        match word {
            "help" => help(),
            "exit" => {
                print("bye\n");
                exit(0);
            }
            "pid" => {
                print("pid ");
                print_i64(getpid() as i64);
                print("\n");
            }
            "ls" => {
                let path = if rest.is_empty() { "/mnt" } else { rest };
                let mut buf = [0u8; LIST_BUF];
                let r = list(path, &mut buf);
                if r < 0 {
                    print_errno("ls", r);
                } else if r == 0 {
                    print("(empty)\n");
                } else {
                    write(1, &buf[..r as usize]);
                }
            }
            "mkdir" => {
                if rest.is_empty() {
                    print("usage: mkdir /mnt/<dir>\n");
                    continue;
                }
                let r = mkdir(rest);
                if r < 0 {
                    print_errno(rest, r);
                } else {
                    print("created ");
                    print(rest);
                    print("\n");
                }
            }
            "ps" => {
                let mut buf = [0u8; 512];
                let r = ps(&mut buf);
                if r < 0 {
                    print_errno("ps", r);
                } else {
                    write(1, &buf[..r as usize]);
                }
            }
            "kill" => {
                if rest.is_empty() {
                    print("usage: kill <pid>\n");
                    continue;
                }
                match rest.parse::<u64>() {
                    Ok(pid) => {
                        let r = kill(pid);
                        if r < 0 {
                            print_errno("kill", r);
                        } else {
                            print("killed ");
                            print_i64(pid as i64);
                            print("\n");
                        }
                    }
                    Err(_) => {
                        print("kill: bad pid\n");
                    }
                }
            }
            "cat" => {
                if rest.is_empty() {
                    print("usage: cat <file>\n");
                    continue;
                }
                let mut buf = [0u8; FILE_BUF];
                let r = fread(rest, &mut buf);
                if r < 0 {
                    print_errno(rest, r);
                } else {
                    write(1, &buf[..r as usize]);
                }
            }
            "edit" => {
                if rest.is_empty() {
                    print("usage: edit <file>\n");
                    continue;
                }
                cmd_edit(rest);
            }
            "run" => {
                if rest.is_empty() {
                    print("usage: run <file> [args]\n");
                    continue;
                }
                let path = rest.split_whitespace().next().unwrap_or("");
                let args = rest[path.len()..].trim();
                let pid = spawn(path, args);
                if pid < 0 {
                    print_errno(path, pid);
                    continue;
                }
                let code = waitpid(pid as u64);
                if code == -4 {
                    print("^C\n");
                } else {
                    print("[exit ");
                    print_i64(code);
                    print("]\n");
                }
            }
            _ => {
                print("ush: ");
                print(word);
                print(": unknown command\n");
            }
        }
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
