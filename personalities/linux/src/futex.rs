//! Futexes: the wait/wake primitive under pthread mutexes, condition
//! variables, joins and barriers.
//!
//! A futex is a 32-bit word in a process's memory, identified by its
//! address space and address. Waiters sit in one table, each sleeping on
//! its own queue; a wake marks matching waiters and wakes only them (one
//! shared queue woke every thread in the system on every futex wake: a
//! driver host has dozens). The value check and the enqueue happen under
//! the table lock, which masks interrupts, so a wake between them cannot
//! be lost (one CPU).

use crate::process::Thread;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::task::WaitQueue;
use sbf::vm::SharedSpace;
use sunbeam_kernel::vfs::errno::*;

const FUTEX_WAIT: usize = 0;
const FUTEX_WAKE: usize = 1;
const FUTEX_REQUEUE: usize = 3;
const FUTEX_CMP_REQUEUE: usize = 4;
const FUTEX_WAIT_BITSET: usize = 9;
const FUTEX_WAKE_BITSET: usize = 10;
const FUTEX_CMD_MASK: usize = 0x7F; // drops FUTEX_PRIVATE_FLAG (128)
const FUTEX_CLOCK_REALTIME: usize = 256;

struct Waiter {
    id: u64,
    key: (usize, usize),
    bitset: u32,
    woken: bool,
    q: Arc<WaitQueue>,
}

static WAITERS: SpinLock<Vec<Waiter>> = SpinLock::new(Vec::new());
static NEXT_ID: SpinLock<u64> = SpinLock::new(1);

/// What a futex word is known by: its address space and address, or, in
/// memory processes share, the page itself and the offset in it.
fn key(space: &SharedSpace, addr: usize) -> (usize, usize) {
    #[cfg(target_pointer_width = "64")]
    if let Some(page) = space.lock().shared_id(addr) {
        return (0, page + addr % sbf::vm::PAGE_SIZE);
    }
    (Arc::as_ptr(space) as usize, addr)
}

/// Wakes every futex waiter so it re-checks for signals and group exit.
pub fn interrupt() {
    let qs: Vec<Arc<WaitQueue>> = WAITERS.lock().iter().map(|w| w.q.clone()).collect();
    for q in qs {
        q.wake_all();
    }
}

/// Wakes up to `n` waiters on `addr` whose bitset intersects `bitset`.
pub fn wake(space: &SharedSpace, addr: usize, n: usize, bitset: u32) -> usize {
    let k = key(space, addr);
    let mut qs = Vec::new();
    for w in WAITERS.lock().iter_mut() {
        if qs.len() == n {
            break;
        }
        if !w.woken && w.key == k && w.bitset & bitset != 0 {
            w.woken = true;
            qs.push(w.q.clone());
        }
    }
    for q in &qs {
        q.wake_all();
    }
    qs.len()
}

fn read_word(t: &mut Thread, addr: usize) -> Result<u32, Errno> {
    let b = t.read_mem(addr, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Blocks while `*addr == val`, until woken, a signal arrives or the
/// deadline (microseconds of uptime) passes.
fn wait(t: &mut Thread, addr: usize, val: u32, deadline: Option<u64>, bitset: u32) -> Result<isize, Errno> {
    if bitset == 0 {
        return Err(EINVAL);
    }
    read_word(t, addr)?; // fault the page in before taking the lock
    let id = {
        let mut n = NEXT_ID.lock();
        *n += 1;
        *n
    };
    let k = key(&t.space, addr);
    let q = Arc::new(WaitQueue::new());
    {
        let mut ws = WAITERS.lock();
        let mut b = [0u8; 4];
        t.space.lock().read(addr, &mut b).map_err(|_| EFAULT)?;
        if u32::from_le_bytes(b) != val {
            return Err(EAGAIN);
        }
        ws.push(Waiter { id, key: k, bitset, woken: false, q: q.clone() });
    }
    let woken = || WAITERS.lock().iter().any(|w| w.id == id && w.woken);
    let info = t.info.clone();
    match deadline {
        None => q.wait_until(|| woken() || info.killed()),
        Some(d) => {
            q.wait_until_deadline(|| woken() || info.killed(), d);
        }
    }
    let was_woken = {
        let mut ws = WAITERS.lock();
        let i = ws.iter().position(|w| w.id == id);
        i.map(|i| ws.remove(i).woken).unwrap_or(false)
    };
    if was_woken {
        Ok(0)
    } else if info.killed() {
        Err(EINTR)
    } else {
        Err(ETIMEDOUT)
    }
}

/// Wakes `n_wake` waiters on `addr`, then moves up to `n_move` of the rest
/// to `addr2`. Returns the number woken (plus moved, for CMP_REQUEUE).
fn requeue(t: &Thread, addr: usize, n_wake: usize, n_move: usize, addr2: usize, count_moved: bool) -> usize {
    let woken = wake(&t.space, addr, n_wake, u32::MAX);
    let k = key(&t.space, addr);
    let to = key(&t.space, addr2);
    let mut moved = 0;
    for w in WAITERS.lock().iter_mut() {
        if moved == n_move {
            break;
        }
        if !w.woken && w.key == k {
            w.key = to;
            moved += 1;
        }
    }
    if count_moved { woken + moved } else { woken }
}

fn read_timespec_us(t: &mut Thread, at: usize) -> Result<u64, Errno> {
    let b = t.read_mem(at, 16)?;
    let sec = i64::from_le_bytes(b[..8].try_into().map_err(|_| EFAULT)?);
    let nsec = i64::from_le_bytes(b[8..].try_into().map_err(|_| EFAULT)?);
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(EINVAL);
    }
    Ok((sec as u64).saturating_mul(1_000_000).saturating_add((nsec as u64).div_ceil(1000)))
}

/// futex(uaddr, op, val, timeout | val2, uaddr2, val3)
pub fn sys_futex(t: &mut Thread, addr: usize, op: usize, val: usize, timeout: usize, addr2: usize, val3: usize) -> Result<isize, Errno> {
    if addr % 4 != 0 {
        return Err(EINVAL);
    }
    match op & FUTEX_CMD_MASK {
        FUTEX_WAIT => {
            let deadline = match timeout {
                0 => None,
                p => Some(sbf::time::uptime_us().saturating_add(read_timespec_us(t, p)?)),
            };
            wait(t, addr, val as u32, deadline, u32::MAX)
        }
        FUTEX_WAIT_BITSET => {
            let deadline = match timeout {
                0 => None,
                // absolute, on the wall clock or the monotonic one
                p if op & FUTEX_CLOCK_REALTIME != 0 => Some(crate::syscall::uptime_of(read_timespec_us(t, p)?)),
                p => Some(read_timespec_us(t, p)?),
            };
            wait(t, addr, val as u32, deadline, val3 as u32)
        }
        FUTEX_WAKE => Ok(wake(&t.space, addr, val, u32::MAX) as isize),
        FUTEX_WAKE_BITSET => {
            if val3 as u32 == 0 {
                return Err(EINVAL);
            }
            Ok(wake(&t.space, addr, val, val3 as u32) as isize)
        }
        FUTEX_REQUEUE => Ok(requeue(t, addr, val, timeout, addr2, false) as isize),
        FUTEX_CMP_REQUEUE => {
            if addr2 % 4 != 0 {
                return Err(EINVAL);
            }
            // Check and requeue with the table locked (nothing can change
            // the word in between on one CPU with interrupts masked).
            read_word(t, addr)?;
            let _g = sbf::sync::IrqGuard::new();
            let mut b = [0u8; 4];
            t.space.lock().read(addr, &mut b).map_err(|_| EFAULT)?;
            if u32::from_le_bytes(b) != val3 as u32 {
                return Err(EAGAIN);
            }
            Ok(requeue(t, addr, val, timeout, addr2, true) as isize)
        }
        _ => Err(ENOSYS),
    }
}
