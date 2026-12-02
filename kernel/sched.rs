use crate::arch::x86_64::{gdt, io, io::sti};
use core::sync::atomic::{AtomicU64, Ordering};
use crate::kernel::sync::{without_interrupts, IrqSpinLock};
use crate::kernel::kstack;
use crate::mm::{kmalloc::{kfree, kmalloc}, vmm};

const MAX_TASKS: usize = 8;
/// Метка в начале стека задачи: переполнение вниз её затирает.
const STACK_MAGIC: u64 = 0x5354_4143_4B5F_4F4B; // "STACK_OK"

unsafe fn arm_stack_guard(slot: usize) {
    (kstack::canary_addr(slot) as *mut u64).write_volatile(STACK_MAGIC);
}
const NAME_MAX: usize = 16;
// Стеки задач живут в отдельном окне ядра с защитной страницей (kernel/kstack.rs).
// Размер задаётся там: 32 КиБ, потому что сетевой путь держит несколько буферов
// по 1.5-2 КиБ вложенно.

#[derive(Copy, Clone, PartialEq)]
pub enum TaskState {
    Unused,
    Running,
    Ready,
    /// Завершилась, код выхода ждёт родителя; слот не переиспользуется.
    Zombie,
    Dead,
}

#[derive(Copy, Clone)]
pub struct TaskStruct {
    pub pid: u32,
    pub name: [u8; NAME_MAX],
    pub name_len: usize,
    pub state: TaskState,
    pub rsp: u64,
    pub cr3: u64,
    /// Виртуальная база окна стека (сторожевая метка на +4096).
    pub kstack_base: u64,
    pub kstack_top: u64,
    pub kstack_slot: usize,
    pub ticks: u64,
    /// Код завершения, читается wait_for() до освобождения слота.
    pub exit_code: i64,
    /// Учётные данные: 0 — root. Аутентификации нет, только разграничение.
    pub uid: u16,
    pub gid: u16,
    /// PID родителя: 0 — процесс создан ядром.
    pub parent: u32,
    /// Задача заблокирована на чтении консоли (оболочка в приглашении).
    pub console_wait: bool,
    /// Ожидающие сигналы и маска игнорируемых (бит = номер сигнала).
    pub pending: u32,
    pub ignored: u32,
    /// Буфер пути текущего syscall: копия из пользовательской памяти, чтобы
    /// &str пути не алиасил &mut [u8] данных в том же вызове.
    pub path_buf: [u8; 64],
}

unsafe impl Send for TaskStruct {}

impl TaskStruct {
    const fn empty() -> Self {
        Self {
            pid: 0,
            name: [0; NAME_MAX],
            name_len: 0,
            state: TaskState::Unused,
            rsp: 0,
            cr3: 0,
            kstack_base: 0,
            kstack_top: 0,
            kstack_slot: usize::MAX,
            ticks: 0,
            exit_code: 0,
            uid: 0,
            gid: 0,
            parent: 0,
            console_wait: false,
            pending: 0,
            ignored: 0,
            path_buf: [0; 64],
        }
    }
}

struct SchedState {
    tasks: [TaskStruct; MAX_TASKS],
    current: usize,
    next_pid: u32,
    enabled: bool,
    /// Стек ожидаемых pid: кто кого ждёт. Вершина — программа на переднем плане.
    fg: [u32; MAX_TASKS],
    fg_depth: usize,
}

impl SchedState {
    fn fg_push(&mut self, pid: u32) -> usize {
        let depth = self.fg_depth;
        if depth < MAX_TASKS {
            self.fg[depth] = pid;
            self.fg_depth = depth + 1;
        }
        depth
    }

    fn fg_pop(&mut self, depth: usize) {
        self.fg_depth = depth;
    }

    /// Ближайшая живая ожидаемая программа — цель Ctrl+C.
    fn fg_top(&self) -> Option<u32> {
        let mut depth = self.fg_depth;
        while depth > 0 {
            depth -= 1;
            let pid = self.fg[depth];
            if self
                .tasks
                .iter()
                .any(|t| t.pid == pid && matches!(t.state, TaskState::Running | TaskState::Ready))
            {
                return Some(pid);
            }
        }
        None
    }
}

impl SchedState {
    const fn new() -> Self {
        Self {
            tasks: [TaskStruct::empty(); MAX_TASKS],
            current: 0,
            next_pid: 1,
            enabled: false,
            fg: [0; MAX_TASKS],
            fg_depth: 0,
        }
    }
}

static SCHED: IrqSpinLock<SchedState> = IrqSpinLock::new(SchedState::new());

/// Копирует имя задачи в фиксированный буфер: TaskStruct должен быть Copy и
/// не зависеть от времени жизни строки.
fn name_of(s: &str) -> ([u8; NAME_MAX], usize) {
    let mut buf = [0u8; NAME_MAX];
    let n = s.len().min(NAME_MAX);
    buf[..n].copy_from_slice(&s.as_bytes()[..n]);
    (buf, n)
}

fn task_name(t: &TaskStruct) -> &str {
    core::str::from_utf8(&t.name[..t.name_len]).unwrap_or("?")
}

/// Поколение запросов Ctrl+C. Счётчик, а не флаг: запрос адресован программе
/// на переднем плане, и его должен увидеть ровно один ожидающий — тот, чья
/// программа сейчас foreground. Иначе init, ждущий ush, перехватывал бы
/// прерывание, предназначенное дочерней программе оболочки.
static INTERRUPT_GEN: AtomicU64 = AtomicU64::new(0);

pub fn request_interrupt() {
    INTERRUPT_GEN.fetch_add(1, Ordering::SeqCst);
}

extern "C" {
    fn switch_to(old_rsp: *mut u64, new_rsp: u64);
    fn enter_ring3(entry_rip: u64, user_rsp: u64, argc: u64, argv: u64) -> !;
    fn fork_return() -> !;
}

/// Пользовательский контекст в момент системного вызова: из него собирается
/// кадр, в который вернётся ребёнок после fork.
#[derive(Copy, Clone)]
pub struct UserContext {
    pub rip: u64,
    pub rsp: u64,
    pub rflags: u64,
    pub cs: u64,
    pub ss: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
}

#[no_mangle]
extern "C" fn task_trampoline() -> ! {
    let entry_addr: u64;
    unsafe {
        core::arch::asm!("mov {}, r12", out(reg) entry_addr, options(nomem, nostack));
        sti();
    }
    let f: fn() -> ! = unsafe { core::mem::transmute(entry_addr) };
    f()
}

#[no_mangle]
extern "C" fn user_trampoline() -> ! {
    let entry_rip: u64;
    let user_rsp: u64;
    let argc: u64;
    let argv: u64;
    unsafe {
        core::arch::asm!(
            "mov {}, r12",
            "mov {}, r13",
            "mov {}, r14",
            "mov {}, r15",
            out(reg) entry_rip,
            out(reg) user_rsp,
            out(reg) argc,
            out(reg) argv,
            options(nomem, nostack)
        );
        enter_ring3(entry_rip, user_rsp, argc, argv);
    }
}

pub fn init() {
    let kcr3 = vmm::kernel_pml4();
    let mut s = SCHED.lock();
    s.tasks[0] = TaskStruct {
        pid: 0,
        name: name_of("swapper/0").0,
        name_len: name_of("swapper/0").1,
        state: TaskState::Running,
        rsp: 0,
        cr3: kcr3,
        kstack_base: 0,
        kstack_top: 0,
        kstack_slot: usize::MAX,
        ticks: 0,
        exit_code: 0,
        uid: 0,
        gid: 0,
        parent: 0,
        console_wait: false,
        pending: 0,
        ignored: 0,
        path_buf: [0; 64],
    };
    s.current = 0;
    s.enabled = true;
}

fn alloc_slot_and_reap(s: &mut SchedState) -> Option<(usize, usize, u64)> {
    for i in 1..MAX_TASKS {
        if s.tasks[i].state == TaskState::Dead {
            let old_slot = s.tasks[i].kstack_slot;
            let old_cr3 = s.tasks[i].cr3;
            s.tasks[i] = TaskStruct::empty();
            return Some((i, old_slot, old_cr3));
        }
    }
    for i in 1..MAX_TASKS {
        if s.tasks[i].state == TaskState::Unused {
            return Some((i, usize::MAX, 0));
        }
    }
    None
}

pub fn reap_dead() {
    loop {
        let reaped = {
            let mut s = SCHED.lock();
            let mut found = None;
            for i in 1..MAX_TASKS {
                let task = s.tasks[i];
                let orphan = task.state == TaskState::Zombie
                    && !s.tasks.iter().any(|p| {
                        p.pid == task.parent && matches!(p.state, TaskState::Running | TaskState::Ready)
                    });
                if task.state == TaskState::Dead || orphan {
                    let old_slot = task.kstack_slot;
                    let old_cr3 = task.cr3;
                    s.tasks[i] = TaskStruct::empty();
                    found = Some((i, old_slot, old_cr3));
                    break;
                }
            }
            found
        };
        match reaped {
            Some((slot, stack_slot, cr3)) => {
                if stack_slot != usize::MAX {
                    kstack::free(stack_slot);
                }
                if cr3 != 0 && cr3 != vmm::kernel_pml4() {
                    vmm::destroy_user_pml4(cr3);
                }
            }
            None => break,
        }
    }
}

pub fn spawn(name: &str, entry: fn() -> !) -> Option<u32> {
    let parent = current_pid();
    let Some((stack_base, kstack_top, stack_slot)) = kstack::alloc() else {
        return None;
    };
    unsafe { arm_stack_guard(stack_slot); }
    let mut sp = kstack_top - 8;

    unsafe {
        sp -= 8;
        *(sp as *mut u64) = task_trampoline as *const () as u64;

        let push = |s: &mut u64, val: u64| {
            *s -= 8;
            *(*s as *mut u64) = val;
        };
        push(&mut sp, 0);                         // rbp
        push(&mut sp, 0);                         // rbx
        push(&mut sp, entry as *const () as u64); // r12
        push(&mut sp, 0);                         // r13
        push(&mut sp, 0);                         // r14
        push(&mut sp, 0);                         // r15
    }

    let kcr3 = vmm::kernel_pml4();
    let mut old_slot = usize::MAX;
    let mut old_cr3 = 0u64;
    let mut new_slot = None;
    let pid_opt = {
        let mut s = SCHED.lock();
        if let Some((i, reap, cr3)) = alloc_slot_and_reap(&mut s) {
            old_slot = reap;
            old_cr3 = cr3;
            new_slot = Some(i);
            let pid = s.next_pid;
            s.next_pid += 1;
            s.tasks[i] = TaskStruct {
                pid,
                name: name_of(name).0,
                name_len: name_of(name).1,
                state: TaskState::Ready,
                rsp: sp,
                cr3: kcr3,
                kstack_base: stack_base,
                kstack_top,
                kstack_slot: stack_slot,
                ticks: 0,
                exit_code: 0,
                uid: 0,
                gid: 0,
                parent,
                console_wait: false,
                pending: 0,
                ignored: 0,
                path_buf: [0; 64],
            };
            Some(pid)
        } else {
            None
        }
    };
    if old_slot != usize::MAX {
        kstack::free(old_slot);
    }
    if old_cr3 != 0 && old_cr3 != kcr3 {
        vmm::destroy_user_pml4(old_cr3);
    }
    if pid_opt.is_none() {
        kstack::free(stack_slot);
    } else if let Some(slot) = new_slot {
        // Ядерные потоки получают консоль, а не stdio пользователя.
        crate::kernel::vfs::init_task(slot);
    }
    pid_opt
}

pub fn spawn_user(
    name: &str,
    pml4_phys: u64,
    entry_rip: u64,
    user_rsp: u64,
    argc: u64,
    argv: u64,
) -> Option<u32> {
    let parent = current_pid();
    // Ребёнок наследует учётные данные родителя, а не становится root.
    let uid = current_uid();
    let gid = current_gid();
    let parent_slot = current_slot();
    let parent_user = parent != 0;
    let Some((stack_base, kstack_top, stack_slot)) = kstack::alloc() else {
        return None;
    };
    unsafe { arm_stack_guard(stack_slot); }
    let mut sp = kstack_top - 8;

    unsafe {
        sp -= 8;
        *(sp as *mut u64) = user_trampoline as *const () as u64;

        let push = |s: &mut u64, val: u64| {
            *s -= 8;
            *(*s as *mut u64) = val;
        };
        push(&mut sp, 0);         // rbp
        push(&mut sp, 0);         // rbx
        push(&mut sp, entry_rip); // r12
        push(&mut sp, user_rsp);  // r13
        push(&mut sp, argc);      // r14
        push(&mut sp, argv);      // r15
    }

    let mut old_slot = usize::MAX;
    let mut old_cr3 = 0u64;
    let mut new_slot = None;
    let pid_opt = {
        let mut s = SCHED.lock();
        if let Some((i, reap, cr3)) = alloc_slot_and_reap(&mut s) {
            old_slot = reap;
            old_cr3 = cr3;
            new_slot = Some(i);
            let pid = s.next_pid;
            s.next_pid += 1;
            s.tasks[i] = TaskStruct {
                pid,
                name: name_of(name).0,
                name_len: name_of(name).1,
                state: TaskState::Ready,
                rsp: sp,
                cr3: pml4_phys,
                kstack_base: stack_base,
                kstack_top,
                kstack_slot: stack_slot,
                ticks: 0,
                exit_code: 0,
                uid,
                gid,
                parent,
                console_wait: false,
                pending: 0,
                ignored: 0,
                path_buf: [0; 64],
            };
            Some(pid)
        } else {
            None
        }
    };
    if old_slot != usize::MAX {
        kstack::free(old_slot);
    }
    if old_cr3 != 0 && old_cr3 != vmm::kernel_pml4() {
        vmm::destroy_user_pml4(old_cr3);
    }
    if pid_opt.is_none() {
        kstack::free(stack_slot);
    } else if let Some(slot) = new_slot {
        if parent_user {
            crate::kernel::vfs::init_task_from(parent_slot, slot);
        } else {
            crate::kernel::vfs::init_task(slot);
        }
    }
    pid_opt
}

/// Создаёт процесс-копию: собственный kstack с кадром switch_to + iretq,
/// отдельное (уже склонированное) адресное пространство.
pub fn fork_from(
    context: UserContext,
    pml4_phys: u64,
    fx_state: &[u8; 512],
) -> Option<(u32, usize)> {
    let parent = current_pid();
    let uid = current_uid();
    let gid = current_gid();

    let Some((stack_base, kstack_top, stack_slot)) = kstack::alloc() else {
        return None;
    };
    unsafe { arm_stack_guard(stack_slot); }
    let mut sp = kstack_top;
    unsafe {
        let push = |sp: &mut u64, val: u64| {
            *sp -= 8;
            *(*sp as *mut u64) = val;
        };
        // Порядок обратен тому, что снимает код возврата:
        // switch_to снимает r15..rbp и делает ret на fork_return;
        // fork_return восстанавливает FP-состояние, затем rdi..r11 и делает iretq.
        push(&mut sp, context.ss);
        push(&mut sp, context.rsp);
        push(&mut sp, context.rflags);
        push(&mut sp, context.cs);
        push(&mut sp, context.rip);
        push(&mut sp, context.r11);
        push(&mut sp, context.r10);
        push(&mut sp, context.r9);
        push(&mut sp, context.r8);
        push(&mut sp, context.rcx);
        push(&mut sp, context.rdx);
        push(&mut sp, context.rsi);
        push(&mut sp, context.rdi);
        // 13 значений выше дают 104 байта; добавляем выравнивающее слово,
        // чтобы FP-область легла ровно на 16-байтовую границу без разрыва.
        push(&mut sp, 0);
        sp -= 512;
        core::ptr::copy_nonoverlapping(fx_state.as_ptr(), sp as *mut u8, 512);
        push(&mut sp, fork_return as *const () as u64);
        push(&mut sp, context.rbp);
        push(&mut sp, context.rbx);
        push(&mut sp, context.r12);
        push(&mut sp, context.r13);
        push(&mut sp, context.r14);
        push(&mut sp, context.r15);
    }

    let mut old_slot = usize::MAX;
    let mut old_cr3 = 0u64;
    let mut new_slot = None;
    let pid_opt = {
        let mut s = SCHED.lock();
        if let Some((i, reap, cr3)) = alloc_slot_and_reap(&mut s) {
            old_slot = reap;
            old_cr3 = cr3;
            new_slot = Some(i);
            let pid = s.next_pid;
            s.next_pid += 1;
            s.tasks[i] = TaskStruct {
                pid,
                name: name_of("fork").0,
                name_len: name_of("fork").1,
                state: TaskState::Ready,
                rsp: sp,
                cr3: pml4_phys,
                kstack_base: stack_base,
                kstack_top,
                kstack_slot: stack_slot,
                ticks: 0,
                exit_code: 0,
                uid,
                gid,
                parent,
                console_wait: false,
                pending: 0,
                ignored: 0,
                path_buf: [0; 64],
            };
            Some(pid)
        } else {
            None
        }
    };

    if old_slot != usize::MAX {
        kstack::free(old_slot);
    }
    if old_cr3 != 0 && old_cr3 != vmm::kernel_pml4() {
        vmm::destroy_user_pml4(old_cr3);
    }
    match (pid_opt, new_slot) {
        (Some(pid), Some(slot)) => Some((pid, slot)),
        _ => {
            kstack::free(stack_slot);
            None
        }
    }
}

/// Отмечает, что текущая задача ждёт ввод с консоли. Пока это так, Ctrl+C
/// должен отменять строку, а не убивать процесс.
pub fn set_console_wait(waiting: bool) {
    let mut s = SCHED.lock();
    let cur = s.current;
    s.tasks[cur].console_wait = waiting;
}

/// Читает ли программа на переднем плане консоль.
fn foreground_reads_console() -> bool {
    let s = SCHED.lock();
    match s.fg_top() {
        Some(pid) => s
            .tasks
            .iter()
            .any(|t| t.pid == pid && t.console_wait),
        None => false,
    }
}

/// Отправляет сигнал задаче. SIGKILL игнорировать нельзя.
pub fn send_signal(pid: u32, sig: u32) -> bool {
    if sig == 0 || sig >= 32 {
        return false;
    }
    let mut s = SCHED.lock();
    let Some(task) = s.tasks.iter_mut().find(|t| t.pid == pid) else {
        return false;
    };
    if !matches!(task.state, TaskState::Running | TaskState::Ready) {
        return false;
    }
    task.pending |= 1 << sig;
    true
}

/// Забирает один ожидающий сигнал, который не игнорируется.
pub fn take_signal() -> Option<u32> {
    let mut s = SCHED.lock();
    let cur = s.current;
    let task = &mut s.tasks[cur];
    // SIGKILL не блокируется и не игнорируется.
    if (task.pending & (1 << crate::abi::SIGKILL)) != 0 {
        task.pending &= !(1 << crate::abi::SIGKILL);
        return Some(crate::abi::SIGKILL);
    }
    let deliverable = task.pending & !task.ignored;
    if deliverable == 0 {
        return None;
    }
    let sig = deliverable.trailing_zeros();
    task.pending &= !(1 << sig);
    Some(sig)
}

/// Устанавливает диспозицию сигнала для текущей задачи.
pub fn set_signal_disposition(sig: u32, ignore: bool) -> bool {
    if sig == 0 || sig >= 32 || sig == crate::abi::SIGKILL {
        return false;
    }
    let mut s = SCHED.lock();
    let cur = s.current;
    if ignore {
        s.tasks[cur].ignored |= 1 << sig;
    } else {
        s.tasks[cur].ignored &= !(1 << sig);
    }
    true
}

/// Если у задачи есть необработанный сигнал — завершает её.
pub fn deliver_pending_signal() {
    if let Some(sig) = take_signal() {
        crate::printk!("[signal] PID {} terminated by signal {}\n", current_pid(), sig);
        exit_current(-(sig as i64));
    }
}

pub fn current_uid() -> u16 {
    let s = SCHED.lock();
    s.tasks[s.current].uid
}

pub fn current_gid() -> u16 {
    let s = SCHED.lock();
    s.tasks[s.current].gid
}

/// Меняет учётные данные текущего процесса. Право менять uid проверяет вызывающий.
/// Обновляет CR3 текущей задачи после execve.
pub fn set_current_cr3(cr3: u64) {
    let mut s = SCHED.lock();
    let cur = s.current;
    s.tasks[cur].cr3 = cr3;
}

pub fn set_current_uid(uid: u16) {
    let mut s = SCHED.lock();
    let cur = s.current;
    s.tasks[cur].uid = uid;
}

pub fn set_current_gid(gid: u16) {
    let mut s = SCHED.lock();
    let cur = s.current;
    s.tasks[cur].gid = gid;
}

/// Проверяет метки стеков всех задач. Возвращает число проверенных или PID
/// задачи, чей стек переполнен.
pub fn check_stacks() -> Result<usize, u32> {
    let s = SCHED.lock();
    let mut checked = 0usize;
    for task in s.tasks.iter() {
        if task.kstack_slot == usize::MAX || task.state == TaskState::Unused {
            continue;
        }
        checked += 1;
        let magic =
            unsafe { (kstack::canary_addr(task.kstack_slot) as *const u64).read_volatile() };
        if magic != STACK_MAGIC {
            return Err(task.pid);
        }
    }
    Ok(checked)
}

pub fn current_slot() -> usize {
    let s = SCHED.lock();
    s.current
}

/// Сколько раз swapper/0 просыпался в простое. Сравнение приращений с тиками
/// PIT даёт настоящую долю простоя, без выдуманных процентов.
static IDLE_WAKEUPS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn note_idle() {
    IDLE_WAKEUPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

pub fn idle_wakeups() -> u64 {
    IDLE_WAKEUPS.load(core::sync::atomic::Ordering::Relaxed)
}

/// Является ли `pid` потомком `ancestor` (включая прямого ребёнка).
pub fn is_descendant(ancestor: u32, pid: u32) -> bool {
    let mut cur = pid;
    for _ in 0..MAX_TASKS {
        match parent_of(cur) {
            Some(p) if p == ancestor => return true,
            Some(p) if p != 0 => cur = p,
            _ => return false,
        }
    }
    false
}

/// Есть ли у текущей задачи ожидающий сигнал. Блокирующиеся syscall'ы
/// проверяют это, чтобы SIGKILL/SIGTERM прерывали hlt-ожидание.
pub fn signal_pending() -> bool {
    let s = SCHED.lock();
    s.tasks[s.current].pending != 0
}

/// Родитель процесса, если он известен.
pub fn parent_of(pid: u32) -> Option<u32> {
    let s = SCHED.lock();
    s.tasks
        .iter()
        .find(|t| t.pid == pid && !matches!(t.state, TaskState::Unused))
        .map(|t| t.parent)
}

/// Жив ли процесс с таким pid (не зомби и не мёртвый).
pub fn pid_alive(pid: u32) -> bool {
    let s = SCHED.lock();
    s.tasks.iter().any(|t| {
        t.pid == pid && !matches!(t.state, TaskState::Unused | TaskState::Zombie | TaskState::Dead)
    })
}

/// Число живых задач, включая swapper/0.
pub fn process_count() -> usize {
    let s = SCHED.lock();
    s.tasks
        .iter()
        .filter(|t| !matches!(t.state, TaskState::Unused))
        .count()
}

/// Копирует путь в буфер текущей задачи. Возвращённый &str указывает на
/// статический массив задач, а не на пользовательскую память, поэтому не
/// алиасит буфер данных в том же syscall.
pub fn store_path(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() > 64 {
        return None;
    }
    let (ptr, len) = {
        let mut s = SCHED.lock();
        let cur = s.current;
        let buf = &mut s.tasks[cur].path_buf;
        buf[..bytes.len()].copy_from_slice(bytes);
        (buf.as_ptr(), bytes.len())
    };
    Some(unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr, len)) })
}

pub fn slot_of(pid: u32) -> Option<usize> {
    let s = SCHED.lock();
    s.tasks
        .iter()
        .position(|t| t.pid == pid && !matches!(t.state, TaskState::Unused))
}

pub fn current_pid() -> u32 {
    let s = SCHED.lock();
    s.tasks[s.current].pid
}

pub fn is_pid_alive(pid: u32) -> bool {
    let s = SCHED.lock();
    s.tasks
        .iter()
        .any(|t| t.pid == pid && (t.state == TaskState::Running || t.state == TaskState::Ready))
}

/// Помечает задачу мёртвой. Текущую задачу убить нельзя: она должна вызвать exit_current().
pub fn kill(pid: u32) -> bool {
    let slot = {
        let mut s = SCHED.lock();
        let current = s.current;
        let mut found = None;
        for i in 0..MAX_TASKS {
            if i == current || s.tasks[i].pid != pid {
                continue;
            }
            if matches!(s.tasks[i].state, TaskState::Running | TaskState::Ready) {
                s.tasks[i].state = TaskState::Dead;
                s.tasks[i].exit_code = -4; // -EINTR
                found = Some(i);
                break;
            }
        }
        found
    };
    match slot {
        Some(i) => {
            // Ресурсы освобождаются сразу: завершённая задача больше не исполняется.
            crate::kernel::vfs::close_all(i);
            true
        }
        None => false,
    }
}

/// Ожидание без регистрации на переднем плане: используется PID 1, который
/// запускает оболочку, и ядерной оболочкой. Иначе Ctrl+C в приглашении убивал
/// бы саму оболочку.
pub fn wait_for_quiet(pid: u32) -> Option<i64> {
    let irq_was_on = crate::kernel::sync::irqs_enabled();
    let code = loop {
        let state = {
            let s = SCHED.lock();
            s.tasks
                .iter()
                .find(|t| t.pid == pid && t.state != TaskState::Unused)
                .map(|t| (t.state, t.exit_code))
        };
        match state {
            None => return None,
            Some((TaskState::Dead, code)) | Some((TaskState::Zombie, code)) => break code,
            Some(_) => {}
        }
        deliver_pending_signal();
        unsafe {
            io::sti();
            io::hlt();
            if !irq_was_on {
                io::cli();
            }
        }
    };
    // Код выхода забран — зомби собран, слот можно освобождать.
    {
        let mut s = SCHED.lock();
        if let Some(t) = s.tasks.iter_mut().find(|t| t.pid == pid) {
            if t.state == TaskState::Zombie {
                t.state = TaskState::Dead;
            }
        }
    }
    if irq_was_on {
        unsafe { io::sti(); }
    }
    Some(code)
}

/// Блокируется до завершения задачи, регистрируя её на переднем плане.
/// Ctrl+C адресуется именно ей; повторное нажатие эскалируется до SIGKILL.
pub fn wait_for(pid: u32) -> Option<i64> {
    let irq_was_on = crate::kernel::sync::irqs_enabled();
    let (depth, mut gen) = {
        let mut s = SCHED.lock();
        (s.fg_push(pid), INTERRUPT_GEN.load(Ordering::SeqCst))
    };

    let mut interrupts = 0u32;
    let code = loop {
        let now = INTERRUPT_GEN.load(Ordering::SeqCst);
        if now != gen {
            gen = now;
            let target = {
                let s = SCHED.lock();
                s.fg_top()
            };
            if target == Some(pid) {
                interrupts += 1;
                let sig = if interrupts == 1 {
                    crate::abi::SIGINT
                } else {
                    crate::abi::SIGKILL
                };
                send_signal(pid, sig);
            }
        }

        let state = {
            let s = SCHED.lock();
            s.tasks
                .iter()
                .find(|t| t.pid == pid && t.state != TaskState::Unused)
                .map(|t| (t.state, t.exit_code))
        };
        match state {
            None => {
                let mut s = SCHED.lock();
                s.fg_pop(depth);
                if irq_was_on {
                    unsafe { io::sti(); }
                }
                return None;
            }
            Some((TaskState::Dead, code)) | Some((TaskState::Zombie, code)) => break code,
            Some(_) => {}
        }
        deliver_pending_signal();
        unsafe {
            io::sti();
            io::hlt();
            if !irq_was_on {
                io::cli();
            }
        }
    };

    {
        let mut s = SCHED.lock();
        s.fg_pop(depth);
        if let Some(t) = s.tasks.iter_mut().find(|t| t.pid == pid) {
            if t.state == TaskState::Zombie {
                t.state = TaskState::Dead;
            }
        }
    }
    if irq_was_on {
        unsafe { io::sti(); }
    }
    Some(code)
}

pub fn ticks_of(pid: u32) -> Option<u64> {
    let s = SCHED.lock();
    s.tasks.iter().find(|t| t.pid == pid).map(|t| t.ticks)
}

pub fn exit_current(code: i64) -> ! {
    // Дескрипторы закрываются при завершении: иначе читатель канала не увидит
    // конец потока, пока родитель не соберёт зомби, и получится взаимная блокировка.
    crate::kernel::vfs::close_all(current_slot());
    // Если завершился владелец дисплея, вернуть текстовую консоль.
    crate::drivers::fb::on_process_exit(current_pid());
    without_interrupts(|| {
        let mut s = SCHED.lock();
        let cur = s.current;
        s.tasks[cur].state = TaskState::Zombie;
        s.tasks[cur].exit_code = code;
    });
    // schedule() возвращает управление, если готовых задач нет. Завершающаяся
    // задача не должна уснуть с IF=0 навсегда, поэтому ждём прерывания с
    // включёнными прерываниями и пробуем снова.
    loop {
        schedule();
        unsafe {
            io::sti();
            io::hlt();
            io::cli();
        }
    }
}

pub fn schedule() {
    without_interrupts(|| {
        let switch_info: Option<(*mut u64, u64, u64, u64, u64)> = {
            let mut s = SCHED.lock();
            if !s.enabled {
                None
            } else {
                let prev = s.current;
                let mut next = (prev + 1) % MAX_TASKS;
                while next != prev {
                    if s.tasks[next].state == TaskState::Ready {
                        break;
                    }
                    next = (next + 1) % MAX_TASKS;
                }
                if next == prev || s.tasks[next].state != TaskState::Ready {
                    None
                } else {
                    if s.tasks[prev].state == TaskState::Running {
                        s.tasks[prev].state = TaskState::Ready;
                    }
                    s.tasks[next].state = TaskState::Running;
                    s.current = next;
                    Some((
                        &raw mut s.tasks[prev].rsp,
                        s.tasks[next].rsp,
                        s.tasks[prev].cr3,
                        s.tasks[next].cr3,
                        s.tasks[next].kstack_top,
                    ))
                }
            }
        };

        if let Some((old_rsp_ptr, new_rsp, prev_cr3, next_cr3, next_kstack_top)) = switch_info {
            if next_kstack_top != 0 {
                gdt::set_rsp0(next_kstack_top);
            }
            if next_cr3 != 0 && next_cr3 != prev_cr3 {
                unsafe { io::write_cr3(next_cr3); }
            }
            unsafe {
                switch_to(old_rsp_ptr, new_rsp);
            }
        }
    });
}

pub fn on_timer_tick() {
    // Забираем байты из UART в буфер: иначе Ctrl+C останется в FIFO и не
    // подействует, пока программа не начнёт читать консоль.
    while let Some(b) = crate::drivers::serial::read_raw() {
        let foreground = {
            let s = SCHED.lock();
            s.fg_top().is_some()
        };
        // Байт всегда попадает в буфер ввода: иначе при пакетной вставке
        // Ctrl+C обрабатывался бы раньше, чем оболочка успела войти в чтение,
        // и символ терялся бы вместе со строкой.
        crate::drivers::serial::push_pending(b);
        // Дополнительно просим прерывание, если на переднем плане работает
        // программа, которая консоль сейчас не читает.
        if b == 0x03 && foreground && !foreground_reads_console() {
            request_interrupt();
        }
    }

    let should_sched = {
        let mut s = SCHED.lock();
        if !s.enabled {
            false
        } else {
            let cur = s.current;
            s.tasks[cur].ticks += 1;
            s.tasks[cur].ticks % 5 == 0
        }
    };
    if should_sched {
        schedule();
    }
}

/// Форматирует таблицу задач в буфер. Возвращает длину текста.
pub fn ps_lines(out: &mut [u8]) -> usize {
    use core::fmt::Write;

    struct W<'a> {
        buf: &'a mut [u8],
        len: usize,
    }

    impl Write for W<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let space = self.buf.len().saturating_sub(self.len);
            let n = s.len().min(space);
            self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }

    let snapshot = {
        let s = SCHED.lock();
        s.tasks
    };
    let mut w = W { buf: out, len: 0 };
    let _ = writeln!(w, "  PID  STATE    TICKS  CMD");
    for t in snapshot.iter() {
        if t.state == TaskState::Unused {
            continue;
        }
        let st = match t.state {
            TaskState::Running => "R",
            TaskState::Ready => "S",
            TaskState::Zombie => "Z",
            TaskState::Dead => "X",
            TaskState::Unused => "?",
        };
        let _ = writeln!(w, "  {:>3}  {:<6}  {:>5}  [{}]", t.pid, st, t.ticks, task_name(t));
    }
    w.len
}

pub fn ps_dump() {
    let s = SCHED.lock();
    let snapshot = s.tasks;
    drop(s);
    crate::printk!("  PID  STATE    TICKS  CMD\n");
    for t in snapshot.iter() {
        if t.state != TaskState::Unused {
            let st = match t.state {
                TaskState::Running => "R      ",
                TaskState::Ready => "S/Ready",
                TaskState::Zombie => "Z/Zombie",
                TaskState::Dead => "Z/Dead ",
                TaskState::Unused => "",
            };
            crate::printk!("  {:>3}  {}  {:>5}  [{}]\n", t.pid, st, t.ticks, task_name(t));
        }
    }
}
