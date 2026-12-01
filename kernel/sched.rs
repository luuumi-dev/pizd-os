use crate::arch::x86_64::{gdt, io, io::sti};
use crate::kernel::sync::{without_interrupts, IrqSpinLock};
use crate::mm::{kmalloc::{kfree, kmalloc}, vmm};

const MAX_TASKS: usize = 8;
const STACK_SIZE: usize = 16384;

#[derive(Copy, Clone, PartialEq)]
pub enum TaskState {
    Unused,
    Running,
    Ready,
    Dead,
}

#[derive(Copy, Clone)]
pub struct TaskStruct {
    pub pid: u32,
    pub name: &'static str,
    pub state: TaskState,
    pub rsp: u64,
    pub cr3: u64,
    pub kstack_base: *mut u8,
    pub kstack_top: u64,
    pub ticks: u64,
    /// Код завершения, читается wait_for() до освобождения слота.
    pub exit_code: i64,
}

unsafe impl Send for TaskStruct {}

impl TaskStruct {
    const fn empty() -> Self {
        Self {
            pid: 0,
            name: "",
            state: TaskState::Unused,
            rsp: 0,
            cr3: 0,
            kstack_base: core::ptr::null_mut(),
            kstack_top: 0,
            ticks: 0,
            exit_code: 0,
        }
    }
}

struct SchedState {
    tasks: [TaskStruct; MAX_TASKS],
    current: usize,
    next_pid: u32,
    enabled: bool,
}

impl SchedState {
    const fn new() -> Self {
        Self {
            tasks: [TaskStruct::empty(); MAX_TASKS],
            current: 0,
            next_pid: 1,
            enabled: false,
        }
    }
}

static SCHED: IrqSpinLock<SchedState> = IrqSpinLock::new(SchedState::new());

extern "C" {
    fn switch_to(old_rsp: *mut u64, new_rsp: u64);
    fn enter_ring3(entry_rip: u64, user_rsp: u64, argc: u64, argv: u64) -> !;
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
        name: "swapper/0",
        state: TaskState::Running,
        rsp: 0,
        cr3: kcr3,
        kstack_base: core::ptr::null_mut(),
        kstack_top: 0,
        ticks: 0,
        exit_code: 0,
    };
    s.current = 0;
    s.enabled = true;
}

fn alloc_slot_and_reap(s: &mut SchedState) -> Option<(usize, *mut u8, u64)> {
    for i in 1..MAX_TASKS {
        if s.tasks[i].state == TaskState::Dead {
            let old_stack = s.tasks[i].kstack_base;
            let old_cr3 = s.tasks[i].cr3;
            s.tasks[i] = TaskStruct::empty();
            return Some((i, old_stack, old_cr3));
        }
    }
    for i in 1..MAX_TASKS {
        if s.tasks[i].state == TaskState::Unused {
            return Some((i, core::ptr::null_mut(), 0));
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
                if s.tasks[i].state == TaskState::Dead {
                    let old_stack = s.tasks[i].kstack_base;
                    let old_cr3 = s.tasks[i].cr3;
                    s.tasks[i] = TaskStruct::empty();
                    found = Some((old_stack, old_cr3));
                    break;
                }
            }
            found
        };
        match reaped {
            Some((stk, cr3)) => {
                if !stk.is_null() {
                    kfree(stk);
                }
                if cr3 != 0 && cr3 != vmm::kernel_pml4() {
                    vmm::destroy_user_pml4(cr3);
                }
            }
            None => break,
        }
    }
}

pub fn spawn(name: &'static str, entry: fn() -> !) -> Option<u32> {
    let stack_base = kmalloc(STACK_SIZE);
    if stack_base.is_null() {
        return None;
    }

    let kstack_top = ((stack_base as u64) + (STACK_SIZE as u64)) & !0xF;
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
    let mut old_reap = core::ptr::null_mut();
    let mut old_cr3 = 0u64;
    let pid_opt = {
        let mut s = SCHED.lock();
        if let Some((i, reap, cr3)) = alloc_slot_and_reap(&mut s) {
            old_reap = reap;
            old_cr3 = cr3;
            let pid = s.next_pid;
            s.next_pid += 1;
            s.tasks[i] = TaskStruct {
                pid,
                name,
                state: TaskState::Ready,
                rsp: sp,
                cr3: kcr3,
                kstack_base: stack_base,
                kstack_top,
                ticks: 0,
                exit_code: 0,
            };
            Some(pid)
        } else {
            None
        }
    };
    if !old_reap.is_null() {
        kfree(old_reap);
    }
    if old_cr3 != 0 && old_cr3 != kcr3 {
        vmm::destroy_user_pml4(old_cr3);
    }
    if pid_opt.is_none() {
        kfree(stack_base);
    }
    pid_opt
}

pub fn spawn_user(
    name: &'static str,
    pml4_phys: u64,
    entry_rip: u64,
    user_rsp: u64,
    argc: u64,
    argv: u64,
) -> Option<u32> {
    let stack_base = kmalloc(STACK_SIZE);
    if stack_base.is_null() {
        return None;
    }

    let kstack_top = ((stack_base as u64) + (STACK_SIZE as u64)) & !0xF;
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

    let mut old_reap = core::ptr::null_mut();
    let mut old_cr3 = 0u64;
    let pid_opt = {
        let mut s = SCHED.lock();
        if let Some((i, reap, cr3)) = alloc_slot_and_reap(&mut s) {
            old_reap = reap;
            old_cr3 = cr3;
            let pid = s.next_pid;
            s.next_pid += 1;
            s.tasks[i] = TaskStruct {
                pid,
                name,
                state: TaskState::Ready,
                rsp: sp,
                cr3: pml4_phys,
                kstack_base: stack_base,
                kstack_top,
                ticks: 0,
                exit_code: 0,
            };
            Some(pid)
        } else {
            None
        }
    };
    if !old_reap.is_null() {
        kfree(old_reap);
    }
    if old_cr3 != 0 && old_cr3 != vmm::kernel_pml4() {
        vmm::destroy_user_pml4(old_cr3);
    }
    if pid_opt.is_none() {
        kfree(stack_base);
    }
    pid_opt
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
    let mut s = SCHED.lock();
    let current = s.current;
    for i in 0..MAX_TASKS {
        if i == current || s.tasks[i].pid != pid {
            continue;
        }
        if s.tasks[i].state == TaskState::Running || s.tasks[i].state == TaskState::Ready {
            s.tasks[i].state = TaskState::Dead;
            return true;
        }
    }
    false
}

/// Блокируется до завершения задачи и возвращает её код выхода.
/// Сохраняет состояние IF вызывающего: работает и из обработчика прерываний,
/// и из обычной задачи.
pub fn wait_for(pid: u32) -> Option<i64> {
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
            Some((TaskState::Dead, code)) => break code,
            Some(_) => {}
        }
        unsafe {
            io::sti();
            io::hlt();
            if !irq_was_on {
                io::cli();
            }
        }
    };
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
    without_interrupts(|| {
        let mut s = SCHED.lock();
        let cur = s.current;
        s.tasks[cur].state = TaskState::Dead;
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
                TaskState::Dead => "Z/Dead ",
                TaskState::Unused => "",
            };
            crate::printk!("  {:>3}  {}  {:>5}  [{}]\n", t.pid, st, t.ticks, t.name);
        }
    }
}
