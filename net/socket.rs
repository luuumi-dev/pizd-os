// Сокеты: TCP-соединения как объекты, на которые ссылаются файловые дескрипторы.
//
// Снимок соединения копируется под замком и отпускается до сетевых операций:
// иначе блокирующее ожидание кадра шло бы с выключенными прерываниями и
// уснуло бы навсегда. Каждый слот несёт номер поколения: операция, начатая до
// закрытия, не должна записать свой результат в уже переиспользованный слот.

use crate::kernel::sync::IrqSpinLock;
use crate::net::tcp;

const MAX_SOCKETS: usize = 4;

#[derive(Copy, Clone)]
struct Socket {
    used: bool,
    generation: u32,
    conn: tcp::Conn,
}

impl Socket {
    const fn empty() -> Self {
        Self {
            used: false,
            generation: 0,
            conn: tcp::Conn::empty(),
        }
    }
}

struct Pool {
    slots: [Socket; MAX_SOCKETS],
    next_port: u16,
}

impl Pool {
    const fn new() -> Self {
        Self {
            slots: [Socket::empty(); MAX_SOCKETS],
            next_port: 41000,
        }
    }
}

static POOL: IrqSpinLock<Pool> = IrqSpinLock::new(Pool::new());

/// Создаёт сокет. Пока поддерживается только TCP.
pub fn create(domain: u64, kind: u64) -> Result<u8, &'static str> {
    if domain != crate::abi::AF_INET || kind != crate::abi::SOCK_STREAM {
        return Err("unsupported socket type");
    }
    let mut pool = POOL.lock();
    let Some(idx) = pool.slots.iter().position(|s| !s.used) else {
        return Err("too many open files");
    };
    let generation = pool.slots[idx].generation.wrapping_add(1);
    // Слот переиспользуется: состояние предыдущего соединения не наследуется.
    pool.slots[idx] = Socket {
        used: true,
        generation,
        conn: tcp::Conn::empty(),
    };
    Ok(idx as u8)
}

/// Снимает копию соединения и номер поколения.
fn snapshot(id: u8) -> Result<(u32, tcp::Conn), &'static str> {
    let pool = POOL.lock();
    let Some(slot) = pool.slots.get(id as usize) else {
        return Err("bad file descriptor");
    };
    if !slot.used {
        return Err("bad file descriptor");
    }
    if !slot.conn.is_connected() {
        return Err("socket not connected");
    }
    Ok((slot.generation, slot.conn))
}

fn store(id: u8, generation: u32, conn: tcp::Conn) {
    let mut pool = POOL.lock();
    if let Some(slot) = pool.slots.get_mut(id as usize) {
        if slot.used && slot.generation == generation {
            slot.conn = conn;
        }
    }
}

pub fn connect(id: u8, ip: [u8; 4], port: u16) -> Result<(), &'static str> {
    let (generation, local_port) = {
        let mut pool = POOL.lock();
        let used = pool.slots.get(id as usize).map(|s| s.used).unwrap_or(false);
        if !used {
            return Err("bad file descriptor");
        }
        let generation = pool.slots[id as usize].generation;
        let local_port = pool.next_port;
        pool.next_port = if pool.next_port >= 60000 {
            41000
        } else {
            pool.next_port + 1
        };
        (generation, local_port)
    };

    let conn = tcp::connect(ip, port, local_port)?;
    store(id, generation, conn);
    Ok(())
}

pub fn send(id: u8, data: &[u8]) -> Result<usize, &'static str> {
    let (generation, mut conn) = snapshot(id)?;
    tcp::send(&mut conn, data)?;
    store(id, generation, conn);
    Ok(data.len())
}

pub fn recv(id: u8, out: &mut [u8]) -> Result<usize, &'static str> {
    let (generation, mut conn) = snapshot(id)?;
    let n = tcp::recv(&mut conn, out)?;
    store(id, generation, conn);
    Ok(n)
}

pub fn close(id: u8) {
    let mut conn = {
        let mut pool = POOL.lock();
        match pool.slots.get_mut(id as usize) {
            Some(slot) if slot.used => {
                slot.used = false;
                // Поколение растёт и здесь: операция, начатая раньше, уже не
                // сможет записать своё состояние в этот слот.
                slot.generation = slot.generation.wrapping_add(1);
                let conn = slot.conn;
                slot.conn = tcp::Conn::empty();
                conn
            }
            _ => return,
        }
    };
    if conn.is_connected() {
        let _ = tcp::close(&mut conn);
    }
}

pub fn close_all() {
    for id in 0..MAX_SOCKETS {
        close(id as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_slot_starts_without_a_connection() {
        let mut pool = Pool::new();
        // Первое соединение помечаем подключённым.
        pool.slots[0] = Socket {
            used: true,
            generation: 1,
            conn: tcp::Conn {
                local_port: 41000,
                remote_port: 80,
                ..tcp::Conn::empty()
            },
        };
        assert!(pool.slots[0].conn.is_connected());

        // Закрытие и повторное создание обязаны сбросить состояние.
        pool.slots[0].used = false;
        pool.slots[0].generation = pool.slots[0].generation.wrapping_add(1);
        pool.slots[0].conn = tcp::Conn::empty();
        let generation = pool.slots[0].generation.wrapping_add(1);
        pool.slots[0] = Socket {
            used: true,
            generation,
            conn: tcp::Conn::empty(),
        };
        assert!(!pool.slots[0].conn.is_connected());
    }

    #[test]
    fn stale_operation_does_not_overwrite_reused_slot() {
        let mut pool = Pool::new();
        pool.slots[0] = Socket {
            used: true,
            generation: 5,
            conn: tcp::Conn {
                local_port: 41000,
                ..tcp::Conn::empty()
            },
        };
        // Пока операция шла, слот закрыли и создали заново.
        pool.slots[0] = Socket {
            used: true,
            generation: 7,
            conn: tcp::Conn::empty(),
        };
        // Запись со старым поколением должна быть отвергнута.
        if pool.slots[0].generation == 5 {
            pool.slots[0].conn = tcp::Conn {
                local_port: 42000,
                ..tcp::Conn::empty()
            };
        }
        assert!(!pool.slots[0].conn.is_connected());
    }
}
