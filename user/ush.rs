//! ush — оболочка в Ring 3. Не имеет доступа к ядру напрямую: всё через syscalls.
//!
//! Поддерживает текущий каталог: `cd /mnt/docs`, затем `cat note` читает
//! `/mnt/docs/note`. Символ `..` намеренно не поддерживается — путь не
//! нормализуется, чтобы поведение оставалось предсказуемым.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

const LINE: usize = 128;
const FILE_BUF: usize = 4096;
const LIST_BUF: usize = 512;
const PATH_BUF: usize = 96;
const CWD_BUF: usize = 64;

fn help() {
    print("commands:\n");
    print("  help            this text\n");
    print("  ls [path]       list a directory\n");
    print("  cd [path]       change directory (default /mnt)\n");
    print("  pwd             print current directory\n");
    print("  mkdir <path>    create a directory\n  rm <path>       remove a file or empty directory\n");
    print("  cat <file>      print a file\n");
    print("  edit <file>     append lines, '.' saves\n");
    print("  run <file> [a]  start a program and wait for it\n");
    print("  echo <text>     print text\n  touch <file>    create an empty file\n");
    print("  ps              list processes\n");
    print("  kill <pid>      terminate a process\n");
    print("  id              uid and gid\n  su <uid>        change uid (root only)\n  chmod <m> <p>   change mode, octal\n  pid             this process id\n");
    print("  exit            leave the shell\n");
    print("paths: / is the root, /bin has programs, /dev has devices, /mnt is the disk\n");
}

/// Собирает полный путь: абсолютный берётся как есть, относительный — от cwd.
fn join<'a>(cwd: &str, path: &str, buf: &'a mut [u8; PATH_BUF]) -> Option<&'a str> {
    if path.is_empty() {
        return None;
    }
    let n = if path.starts_with('/') {
        if path.len() > buf.len() {
            return None;
        }
        buf[..path.len()].copy_from_slice(path.as_bytes());
        path.len()
    } else {
        if cwd.len() + 1 + path.len() > buf.len() {
            return None;
        }
        buf[..cwd.len()].copy_from_slice(cwd.as_bytes());
        let mut n = cwd.len();
        buf[n] = b'/';
        n += 1;
        buf[n..n + path.len()].copy_from_slice(path.as_bytes());
        n + path.len()
    };
    core::str::from_utf8(&buf[..n]).ok()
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
        let got = readline(&mut line);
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
    let mut cwd = [0u8; CWD_BUF];
    cwd[..4].copy_from_slice(b"/mnt");
    let mut cwd_len = 4usize;
    let mut line = [0u8; LINE];

    loop {
        print("ush$ ");
        let n = readline(&mut line);
        if n == -61 {
            // EOF канала: терминал закрыт, оболочке больше нечего читать.
            print("\n");
            exit(0);
        }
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
        let cwd_str = core::str::from_utf8(&cwd[..cwd_len]).unwrap_or("/mnt");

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
            "echo" => {
                print(rest);
                print("\n");
            }
            "touch" => {
                if rest.is_empty() {
                    print("usage: touch <file>\n");
                    continue;
                }
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, rest, &mut pbuf) else {
                    print("touch: bad path\n");
                    continue;
                };
                let r = fwrite(full, b"");
                if r < 0 {
                    print_errno(full, r);
                } else {
                    print("touched ");
                    print(full);
                    print("\n");
                }
            }
            "pwd" => {
                print(cwd_str);
                print("\n");
            }
            "id" => {
                print("uid=");
                print_i64(getuid() as i64);
                print(" gid=");
                print_i64(getgid() as i64);
                print("\n");
            }
            "su" => {
                if rest.is_empty() {
                    print("usage: su <uid>\n");
                    continue;
                }
                match rest.parse::<u64>() {
                    Ok(uid) => {
                        let r = setuid(uid);
                        if r < 0 {
                            print_errno("su", r);
                        } else {
                            print("uid=");
                            print_i64(uid as i64);
                            print("\n");
                        }
                    }
                    Err(_) => {
                        print("su: bad uid\n");
                    }
                }
            }
            "chmod" => {
                let mut it = rest.split_whitespace();
                let (Some(mode), Some(target)) = (it.next(), it.next()) else {
                    print("usage: chmod <octal> <path>\n");
                    continue;
                };
                let Ok(mode) = u32::from_str_radix(mode, 8) else {
                    print("chmod: bad mode\n");
                    continue;
                };
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, target, &mut pbuf) else {
                    print("chmod: bad path\n");
                    continue;
                };
                let r = chmod(full, mode);
                if r < 0 {
                    print_errno(full, r);
                }
            }
            "ps" => {
                let mut buf = [0u8; LIST_BUF];
                let r = ps(&mut buf);
                if r < 0 {
                    print_errno("ps", r);
                } else {
                    write(1, &buf[..r as usize]);
                }
            }
            "cd" => {
                let target = if rest.is_empty() { "/mnt" } else { rest };
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, target, &mut pbuf) else {
                    print("cd: bad path\n");
                    continue;
                };
                let mut probe = [0u8; 8];
                let r = list(full, &mut probe);
                if r < 0 {
                    print_errno("cd", r);
                    continue;
                }
                if full.len() > CWD_BUF {
                    print("cd: path too long\n");
                    continue;
                }
                cwd[..full.len()].copy_from_slice(full.as_bytes());
                cwd_len = full.len();
            }
            "ls" => {
                let mut pbuf = [0u8; PATH_BUF];
                let target = if rest.is_empty() { cwd_str } else { rest };
                let Some(full) = join(cwd_str, target, &mut pbuf) else {
                    print("ls: bad path\n");
                    continue;
                };
                let mut buf = [0u8; LIST_BUF];
                let r = list(full, &mut buf);
                if r < 0 {
                    print_errno("ls", r);
                } else if r == 0 {
                    print("(empty)\n");
                } else {
                    write(1, &buf[..r as usize]);
                }
            }
            "mkdir" => {
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, rest, &mut pbuf) else {
                    print("mkdir: bad path\n");
                    continue;
                };
                let r = mkdir(full);
                if r < 0 {
                    print_errno(full, r);
                } else {
                    print("created ");
                    print(full);
                    print("\n");
                }
            }
            "rm" => {
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, rest, &mut pbuf) else {
                    print("rm: bad path\n");
                    continue;
                };
                let r = unlink(full);
                if r < 0 {
                    print_errno(full, r);
                } else {
                    print("removed ");
                    print(full);
                    print("\n");
                }
            }
            "kill" => {
                if rest.is_empty() {
                    print("usage: kill <pid> [signal]\n");
                    continue;
                }
                let mut parts = rest.split_whitespace();
                let pid_arg = parts.next().unwrap_or("");
                let sig = parts
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(SIGTERM as u64);
                match pid_arg.parse::<u64>() {
                    Ok(pid) => {
                        let r = kill(pid, sig);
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
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, rest, &mut pbuf) else {
                    print("cat: bad path\n");
                    continue;
                };
                // Читаем порциями через дескриптор: так проверяются смещения.
                let fd = open(full, O_RDONLY);
                if fd < 0 {
                    print_errno(full, fd);
                    continue;
                }
                let mut buf = [0u8; 512];
                loop {
                    let n = read(fd as u64, &mut buf);
                    if n < 0 {
                        print_errno(full, n);
                        break;
                    }
                    if n == 0 {
                        break;
                    }
                    write(1, &buf[..n as usize]);
                }
                close(fd as u64);
            }
            "edit" => {
                let mut pbuf = [0u8; PATH_BUF];
                let Some(full) = join(cwd_str, rest, &mut pbuf) else {
                    print("edit: bad path\n");
                    continue;
                };
                cmd_edit(full);
            }
            "run" => {
                if rest.is_empty() {
                    print("usage: run <file> [args]\n");
                    continue;
                }
                let mut pbuf = [0u8; PATH_BUF];
                let prog = rest.split_whitespace().next().unwrap_or("");
                let args = rest[prog.len()..].trim();
                // Имя без '/' ищется в PATH (/bin), иначе трактуется как путь.
                let base = if prog.contains('/') { cwd_str } else { "/bin" };
                let Some(full) = join(base, prog, &mut pbuf) else {
                    print("run: bad path\n");
                    continue;
                };
                let mut pid = spawn(full, args);
                if pid < 0 {
                    print_errno(full, pid);
                    continue;
                }
                let code = waitpid(pid as u64);
                if code == -4 || code == -(SIGINT as i64) {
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
