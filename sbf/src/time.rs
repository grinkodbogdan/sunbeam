//! Clocks and the timer. The cycle counter is whatever the arch provides
//! (TSC, CNTVCT, RISC-V time, SysTick-extended).
//!
//! 64-bit systems program the timer for the next thing due (the end of
//! the time slice or the earliest sleeper), so a sleep ends when it should
//! and not at the next tick. Microcontrollers keep a periodic 1 ms tick.

use crate::sync::SpinLock;
use crate::{arch, bootchart, task};
use crate::atomic::{AtomicU32, Ordering};
#[cfg(target_pointer_width = "64")]
use core::sync::atomic::AtomicU64;

/// 64-bit systems: time slices per second. Microcontrollers: timer
/// interrupts per second.
pub const TICK_HZ: u64 = if cfg!(target_pointer_width = "64") { 100 } else { 1000 };
/// A task computes for at most this long before others get a turn.
const SLICE_US: u64 = 10_000;

// No 64-bit atomics on Cortex-M / RV32: u32 ticks wrap after 497 days.
static TICKS: AtomicU32 = AtomicU32::new(0);
static CYCLE_HZ: SpinLock<u64> = SpinLock::new(0);

pub(crate) fn init(cycle_hz: u64) {
    *CYCLE_HZ.lock() = cycle_hz;
}

/// Frequency of the cycle counter.
pub fn cycle_hz() -> u64 {
    *CYCLE_HZ.lock()
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed) as u64
}

/// Exact and overflow-free for counters up to ~18 THz, without 128-bit
/// division (a libcall on 32-bit MCUs, and miscompiled on Xtensa by
/// rustc 1.100: every u128 division returns 0).
pub fn cycles_to_us(cycles: u64) -> u64 {
    match cycle_hz() {
        0 => 0,
        hz => cycles / hz * 1_000_000 + cycles % hz * 1_000_000 / hz,
    }
}

/// Microseconds since the first kernel instruction. Monotonic.
pub fn uptime_us() -> u64 {
    cycles_to_us(arch::cpu::cycles().saturating_sub(bootchart::entry_cycles()))
}

#[derive(Clone, Copy)]
pub struct Instant(u64);

impl Instant {
    pub fn now() -> Self {
        Instant(arch::cpu::cycles())
    }

    pub fn elapsed_us(&self) -> u64 {
        cycles_to_us(arch::cpu::cycles().saturating_sub(self.0))
    }
}

/// The uptime the timer is programmed for, and when the slice ends.
#[cfg(target_pointer_width = "64")]
static ARMED: AtomicU64 = AtomicU64::new(0);
#[cfg(target_pointer_width = "64")]
static SLICE_END: AtomicU64 = AtomicU64::new(0);

/// The timer interrupt: wakes the sleepers whose time has come and
/// programs the timer for what is due next. True if the scheduler should
/// decide again.
#[cfg(target_pointer_width = "64")]
pub(crate) fn on_tick() -> bool {
    let now = uptime_us();
    let (woke, next) = task::expire(now);
    let mut end = SLICE_END.load(Ordering::Relaxed);
    let slice_over = now >= end;
    if slice_over {
        TICKS.fetch_add(1, Ordering::Relaxed);
        end = now + SLICE_US;
        SLICE_END.store(end, Ordering::Relaxed);
        crate::trap::slice_over();
    }
    let due = end.min(next);
    ARMED.store(due, Ordering::Relaxed);
    arch::timer::arm(due.saturating_sub(uptime_us()).max(1));
    woke || slice_over
}

/// The periodic timer interrupt of a microcontroller.
#[cfg(target_pointer_width = "32")]
pub(crate) fn on_tick() -> bool {
    let n = TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let (woke, _) = task::expire(uptime_us());
    let over = n as u64 % (SLICE_US * TICK_HZ / 1_000_000) == 0;
    if over {
        crate::trap::slice_over();
    }
    woke || over
}

/// A task will sleep until `at`: the timer must fire by then. Called with
/// interrupts disabled.
pub(crate) fn wake_by(at: u64) {
    #[cfg(target_pointer_width = "64")]
    if at < ARMED.load(Ordering::Relaxed) {
        ARMED.store(at, Ordering::Relaxed);
        arch::timer::arm(at.saturating_sub(uptime_us()).max(1));
    }
    #[cfg(target_pointer_width = "32")]
    let _ = at;
}
