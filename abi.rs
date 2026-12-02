// Контракт системных вызовов pizd OS.
//
// Один файл включается и ядром, и пользовательскими программами, и хостовыми
// тестами, поэтому номера не могут разойтись между ними.
//
// Это НАШ ABI, а не Linux/POSIX: номера и семантика выбраны нами. Совместимость
// с чужими ABI, если появится, будет отдельным слоем поверх этого контракта.
//
// Диапазоны: 0..=127 — ядро ABI, 128..=255 — расширения, 256+ — зарезервировано.

/// Версия контракта. Меняется при несовместимом изменении семантики вызова.
pub const ABI_VERSION: u32 = 2;

// --- Ввод-вывод ---
/// `read(fd, buf, len) -> n | -errno`
pub const SYS_READ: u64 = 0;
/// `write(fd, buf, len) -> n | -errno`
pub const SYS_WRITE: u64 = 1;
/// `open(path, path_len, flags) -> fd | -errno` (появится вместе с VFS)
pub const SYS_OPEN: u64 = 2;
/// `close(fd) -> 0 | -errno`
pub const SYS_CLOSE: u64 = 3;
/// `lseek(fd, offset, whence) -> new_offset | -errno`
pub const SYS_LSEEK: u64 = 4;
/// `stat(path, path_len, buf, len) -> 0 | -errno`
pub const SYS_STAT: u64 = 5;
/// `fstat(fd, buf, len) -> 0 | -errno`
pub const SYS_FSTAT: u64 = 6;
/// `dup(fd) -> fd | -errno`
pub const SYS_DUP: u64 = 7;

// --- Процессы ---
/// `getpid() -> pid`
pub const SYS_GETPID: u64 = 8;
/// `getppid() -> pid`
pub const SYS_GETPPID: u64 = 9;
/// `exit(code)` — не возвращается
pub const SYS_EXIT: u64 = 10;
/// `waitpid(pid, status_buf) -> pid | -errno`
pub const SYS_WAITPID: u64 = 11;
/// `spawn(path, path_len, args, args_len) -> pid | -errno`
pub const SYS_SPAWN: u64 = 12;
/// `kill(pid, sig) -> 0 | -errno`
pub const SYS_KILL: u64 = 13;
/// `fork() -> pid` (появится вместе с клонированием адресного пространства)
pub const SYS_FORK: u64 = 14;
/// `execve(path, path_len, argv, argv_len) -> -errno` при ошибке
pub const SYS_EXECVE: u64 = 15;

// --- Файловая система ---
/// `chdir(path, path_len) -> 0 | -errno`
pub const SYS_CHDIR: u64 = 16;
/// `getcwd(buf, len) -> bytes | -errno`
pub const SYS_GETCWD: u64 = 17;
/// `mkdir(path, path_len) -> 0 | -errno`
pub const SYS_MKDIR: u64 = 18;
/// `unlink(path, path_len) -> 0 | -errno`
pub const SYS_UNLINK: u64 = 19;
/// `getdents(fd, buf, len) -> bytes | -errno`
pub const SYS_GETDENTS: u64 = 20;

// --- Сигналы (номера общепринятые) ---
pub const SIGHUP: u32 = 1;
pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGKILL: u32 = 9;
pub const SIGSEGV: u32 = 11;
pub const SIGTERM: u32 = 15;

/// `signal(sig, disposition)`: 0 — по умолчанию (завершить), 1 — игнорировать.
pub const SIG_DFL: u64 = 0;
pub const SIG_IGN: u64 = 1;

// --- Флаги open ---
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_CREAT: u32 = 0o100;
pub const O_TRUNC: u32 = 0o1000;
pub const O_APPEND: u32 = 0o2000;

// --- whence для lseek ---
pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;

// --- Права ---
/// `getuid() -> uid`
pub const SYS_GETUID: u64 = 21;
/// `getgid() -> gid`
pub const SYS_GETGID: u64 = 22;
/// `setuid(uid)` — только root или смена на собственный uid
pub const SYS_SETUID: u64 = 23;
/// `setgid(gid)`
pub const SYS_SETGID: u64 = 24;
/// `chmod(path, path_len, mode)` — владелец или root
pub const SYS_CHMOD: u64 = 25;
/// `signal(sig, disposition)` — SIG_DFL или SIG_IGN
pub const SYS_SIGNAL: u64 = 26;

// --- Сеть ---
/// `socket(domain, type, protocol) -> fd` (пока только AF_INET/SOCK_STREAM)
pub const SYS_SOCKET: u64 = 27;
/// `connect(fd, ip_be, port) -> 0`
pub const SYS_CONNECT: u64 = 28;
/// `send(fd, buf, len) -> n`
pub const SYS_SEND: u64 = 29;
/// `recv(fd, buf, len) -> n`
pub const SYS_RECV: u64 = 30;
/// `resolve(name, name_len, buf, len) -> 0`, в buf пишутся 4 байта IPv4
pub const SYS_RESOLVE: u64 = 31;

pub const AF_INET: u64 = 2;
pub const SOCK_STREAM: u64 = 1;

// --- Экран и ввод для терминального интерфейса ---
/// `screen(op, a, b, c)`: 0=INFO, 1=BLIT, 2=QUIET, 3=DUMP
pub const SYS_SCREEN: u64 = 32;
/// `readkey() -> код`: ASCII или 0x80+ для стрелок/спецклавиш
pub const SYS_READKEY: u64 = 33;

pub const SCREEN_INFO: u64 = 0;
pub const SCREEN_BLIT: u64 = 1;
pub const SCREEN_QUIET: u64 = 2;
pub const SCREEN_DUMP: u64 = 3;

// --- Каналы и ожидание событий ---
/// `pipe(fds_ptr, len) -> 0`: в буфер пишутся два fd, чтение и запись
pub const SYS_PIPE: u64 = 34;
/// `dup2(old, new) -> 0`
pub const SYS_DUP2: u64 = 35;
/// `poll(entries, count, timeout_ms) -> битовая маска готовых`
pub const SYS_POLL: u64 = 36;
/// `time_ms() -> миллисекунды с загрузки`
pub const SYS_TIME: u64 = 37;

pub const POLL_CONSOLE: u32 = 0;
pub const POLL_PIPE_READ: u32 = 1;
pub const POLL_MOUSE: u32 = 2;

// --- Графический framebuffer ---
/// `fb(op, a, b, c)`: 0=INFO (a=ptr на [u32;4]), 1=MAP (a=user VA), 2=RESTORE
pub const SYS_FB: u64 = 38;
pub const FB_INFO: u64 = 0;
pub const FB_MAP: u64 = 1;
pub const FB_RESTORE: u64 = 2;
/// 3=INIT (a=width, b=height): переключает VGA в линейный режим.
pub const FB_INIT: u64 = 3;
/// Фиксированный адрес окна framebuffer в адресном пространстве процесса.
/// PML4[128], поэтому это окно не наследуется через fork и не попадает в exec.
pub const FB_VA: u64 = 0x0000_4000_0000_0000;

/// `sysinfo(buf, len) -> 0`: реальные счётчики ядра, без выдуманных датчиков.
pub const SYS_SYSINFO: u64 = 39;
/// `readline(fd, buf, len) -> n`: строка до '\n' без него. Для канала читает
/// по байту (pipe отдаёт сколько пришло), для консоли — штатный редактор.
pub const SYS_READLINE: u64 = 40;
/// `spawn_stdio(path, path_len, in_fd, out_fd) -> pid`: запуск с заданными
/// stdin/stdout без клонирования адресного пространства родителя.
pub const SYS_SPAWN_STDIO: u64 = 41;
/// `mouse(buf, len) -> 1 event | 0 empty | -errno`, nonblocking; display owner only.
pub const SYS_MOUSE: u64 = 42;
/// Relative pointer motion in screen coordinates; buttons: left=1, right=2, middle=4.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct MouseEvent {
    pub dx: i32,
    pub dy: i32,
    pub buttons: u32,
}

/// Раскладка буфера `SYS_SYSINFO`: u64-поля, все значения — настоящие.
pub const SI_UPTIME_MS: usize = 0;
pub const SI_MEM_TOTAL_KB: usize = 1;
pub const SI_MEM_FREE_KB: usize = 2;
pub const SI_HEAP_USED: usize = 3;
pub const SI_HEAP_FREE: usize = 4;
pub const SI_PROCS: usize = 5;
pub const SI_IDLE_TICKS: usize = 6;
pub const SI_TOTAL_TICKS: usize = 7;
pub const SI_WORDS: usize = 8;

// --- Диагностика и временные расширения (128..=255) ---
/// `ps(buf, len) -> bytes`
pub const SYS_PS: u64 = 128;
/// `list(path, path_len, buf, len) -> bytes` — временно, до getdents
pub const SYS_LIST: u64 = 129;
/// `fread(path, path_len, buf, len) -> n` — временно, до open/read
pub const SYS_FREAD: u64 = 130;
/// `fwrite(path, path_len, buf, len) -> n` — временно, до open/write
pub const SYS_FWRITE: u64 = 131;

pub struct SyscallSpec {
    pub num: u64,
    pub name: &'static str,
    /// Сколько аргументов читает обработчик (0..=4).
    pub argc: usize,
    /// Реализован ли вызов в текущем ядре.
    pub implemented: bool,
    /// Номер зарезервирован под будущую реализацию и не должен переиспользоваться.
    pub reserved: bool,
}

pub const SYSCALLS: &[SyscallSpec] = &[
    SyscallSpec { num: SYS_READ, name: "read", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_WRITE, name: "write", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_OPEN, name: "open", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_CLOSE, name: "close", argc: 1, implemented: true, reserved: false },
    SyscallSpec { num: SYS_LSEEK, name: "lseek", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_STAT, name: "stat", argc: 4, implemented: false, reserved: true },
    SyscallSpec { num: SYS_FSTAT, name: "fstat", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_DUP, name: "dup", argc: 1, implemented: false, reserved: true },
    SyscallSpec { num: SYS_GETPID, name: "getpid", argc: 0, implemented: true, reserved: false },
    SyscallSpec { num: SYS_GETPPID, name: "getppid", argc: 0, implemented: false, reserved: true },
    SyscallSpec { num: SYS_EXIT, name: "exit", argc: 1, implemented: true, reserved: false },
    SyscallSpec { num: SYS_WAITPID, name: "waitpid", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SPAWN, name: "spawn", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_KILL, name: "kill", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_FORK, name: "fork", argc: 0, implemented: true, reserved: false },
    SyscallSpec { num: SYS_EXECVE, name: "execve", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_CHDIR, name: "chdir", argc: 2, implemented: false, reserved: true },
    SyscallSpec { num: SYS_GETCWD, name: "getcwd", argc: 2, implemented: false, reserved: true },
    SyscallSpec { num: SYS_MKDIR, name: "mkdir", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_UNLINK, name: "unlink", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_GETDENTS, name: "getdents", argc: 3, implemented: false, reserved: true },
    SyscallSpec { num: SYS_GETUID, name: "getuid", argc: 0, implemented: true, reserved: false },
    SyscallSpec { num: SYS_GETGID, name: "getgid", argc: 0, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SETUID, name: "setuid", argc: 1, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SETGID, name: "setgid", argc: 1, implemented: true, reserved: false },
    SyscallSpec { num: SYS_CHMOD, name: "chmod", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SIGNAL, name: "signal", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SOCKET, name: "socket", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_CONNECT, name: "connect", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SEND, name: "send", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_RECV, name: "recv", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_RESOLVE, name: "resolve", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_PIPE, name: "pipe", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_DUP2, name: "dup2", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_POLL, name: "poll", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_TIME, name: "time_ms", argc: 0, implemented: true, reserved: false },
    SyscallSpec { num: SYS_FB, name: "fb", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SYSINFO, name: "sysinfo", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_READLINE, name: "readline", argc: 3, implemented: true, reserved: false },
    SyscallSpec { num: SYS_MOUSE, name: "mouse", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SPAWN_STDIO, name: "spawn_stdio", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_SCREEN, name: "screen", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_READKEY, name: "readkey", argc: 0, implemented: true, reserved: false },
    SyscallSpec { num: SYS_PS, name: "ps", argc: 2, implemented: true, reserved: false },
    SyscallSpec { num: SYS_LIST, name: "list", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_FREAD, name: "fread", argc: 4, implemented: true, reserved: false },
    SyscallSpec { num: SYS_FWRITE, name: "fwrite", argc: 4, implemented: true, reserved: false },
];
