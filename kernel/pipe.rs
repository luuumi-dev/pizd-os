//! Каналы (pipes): передача байтов между процессами через ограниченный буфер.
//!
//! Чтение блокируется, пока есть данные или пока не закроются все писатели;
//! запись блокируется, пока есть место или пока не закроются все читатели.
//! Буфер фиксированного размера, поэтому память под поток не выделяется.

use crate::kernel::sync::IrqSpinLock;

pub const MAX_PIPES: usize = 16;
pub const CAP: usize = 4096;

#[derive(Copy, Clone)]
struct Pipe {
    used: bool,
    readers: u16,
    writers: u16,
    buf: [u8; CAP],
    head: usize,
    len: usize,
}

impl Pipe {
    const fn empty() -> Self {
        Self {
            used: false,
            readers: 0,
            writers: 0,
            buf: [0; CAP],
            head: 0,
            len: 0,
        }
    }
}

static PIPES: IrqSpinLock<[Pipe; MAX_PIPES]> = IrqSpinLock::new([Pipe::empty(); MAX_PIPES]);

pub fn create() -> Option<u8> {
    let mut pipes = PIPES.lock();
    let idx = pipes.iter().position(|p| !p.used)?;
    pipes[idx] = Pipe {
        used: true,
        readers: 1,
        writers: 1,
        ..Pipe::empty()
    };
    Some(idx as u8)
}

pub fn readable(id: u8) -> bool {
    let pipes = PIPES.lock();
    match pipes.get(id as usize) {
        Some(p) if p.used => p.len > 0 || p.writers == 0,
        _ => true,
    }
}

pub fn writable(id: u8) -> bool {
    let pipes = PIPES.lock();
    match pipes.get(id as usize) {
        Some(p) if p.used => p.len < CAP || p.readers == 0,
        _ => true,
    }
}

/// Читает до `out.len()` байт. Возвращает 0 на конце потока.
pub fn read(id: u8, out: &mut [u8]) -> Result<usize, &'static str> {
    if out.is_empty() {
        return Ok(0);
    }
    loop {
        {
            let mut pipes = PIPES.lock();
            let Some(pipe) = pipes.get_mut(id as usize) else {
                return Err("bad file descriptor");
            };
            if !pipe.used {
                return Err("bad file descriptor");
            }
            if pipe.len > 0 {
                let n = pipe.len.min(out.len());
                for (i, slot) in out.iter_mut().take(n).enumerate() {
                    *slot = pipe.buf[(pipe.head + i) % CAP];
                }
                pipe.head = (pipe.head + n) % CAP;
                pipe.len -= n;
                return Ok(n);
            }
            if pipe.writers == 0 {
                return Ok(0);
            }
        }
        // Ожидание данных: прерывания нужны, иначе hlt не проснётся.
        // Ожидающий сигнал (SIGKILL/SIGTERM) обязан разбудить syscall,
        // иначе завершить заблокированный процесс нельзя.
        if crate::kernel::sched::signal_pending() {
            return Err("interrupted");
        }
        unsafe {
            crate::arch::x86_64::io::sti();
            crate::arch::x86_64::io::hlt();
            crate::arch::x86_64::io::cli();
        }
    }
}

/// Пишет до `data.len()` байт, блокируясь при заполненном буфере.
pub fn write(id: u8, data: &[u8]) -> Result<usize, &'static str> {
    if data.is_empty() {
        return Ok(0);
    }
    let mut done = 0usize;
    while done < data.len() {
        {
            let mut pipes = PIPES.lock();
            let Some(pipe) = pipes.get_mut(id as usize) else {
                return Err("bad file descriptor");
            };
            if !pipe.used {
                return Err("bad file descriptor");
            }
            if pipe.readers == 0 {
                return Err("broken pipe");
            }
            let space = CAP - pipe.len;
            if space > 0 {
                let n = space.min(data.len() - done);
                for i in 0..n {
                    let at = (pipe.head + pipe.len + i) % CAP;
                    pipe.buf[at] = data[done + i];
                }
                pipe.len += n;
                done += n;
                continue;
            }
        }
        if crate::kernel::sched::signal_pending() {
            return Err("interrupted");
        }
        unsafe {
            crate::arch::x86_64::io::sti();
            crate::arch::x86_64::io::hlt();
            crate::arch::x86_64::io::cli();
        }
    }
    Ok(done)
}

fn release(id: u8) {
    let mut pipes = PIPES.lock();
    if let Some(pipe) = pipes.get_mut(id as usize) {
        if pipe.used && pipe.readers == 0 && pipe.writers == 0 {
            *pipe = Pipe::empty();
        }
    }
}

pub fn close_reader(id: u8) {
    {
        let mut pipes = PIPES.lock();
        if let Some(pipe) = pipes.get_mut(id as usize) {
            if pipe.used {
                pipe.readers = pipe.readers.saturating_sub(1);
            }
        }
    }
    release(id);
}

pub fn close_writer(id: u8) {
    {
        let mut pipes = PIPES.lock();
        if let Some(pipe) = pipes.get_mut(id as usize) {
            if pipe.used {
                pipe.writers = pipe.writers.saturating_sub(1);
            }
        }
    }
    release(id);
}
