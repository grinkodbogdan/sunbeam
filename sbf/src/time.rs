//! Clocks and the periodic tick. The cycle counter is whatever the arch
//! provides (TSC, CNTVCT, RISC-V time, SysTick-extended).

use crate::sync::SpinLock;
use crate::{arch, bootchart, task};
use crate::atomic::{AtomicU32, Ordering};

pub const TICK_HZ: u64 = 100;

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

pub(crate) fn on_tick() {
    let now = TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1) as u64;
    task::on_tick(now);
}
