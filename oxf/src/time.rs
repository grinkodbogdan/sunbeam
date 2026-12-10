//! Clocks and the periodic tick.

use crate::{arch, bootchart, task};
use core::sync::atomic::{AtomicU64, Ordering};

pub const TICK_HZ: u64 = 100;

static TICKS: AtomicU64 = AtomicU64::new(0);
static TSC_HZ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn init(tsc_hz: u64) {
    TSC_HZ.store(tsc_hz, Ordering::Relaxed);
}

pub fn tsc_hz() -> u64 {
    TSC_HZ.load(Ordering::Relaxed)
}

/// Timer ticks since the tick started (TICK_HZ per second).
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub fn cycles_to_us(cycles: u64) -> u64 {
    match tsc_hz() {
        0 => 0,
        hz => (cycles as u128 * 1_000_000 / hz as u128) as u64,
    }
}

/// Microseconds since the first kernel instruction. Monotonic.
pub fn uptime_us() -> u64 {
    cycles_to_us(arch::cpu::rdtsc().saturating_sub(bootchart::entry_tsc()))
}

/// A point in time for measuring short intervals.
#[derive(Clone, Copy)]
pub struct Instant(u64);

impl Instant {
    pub fn now() -> Self {
        Instant(arch::cpu::rdtsc())
    }

    pub fn elapsed_us(&self) -> u64 {
        cycles_to_us(arch::cpu::rdtsc().saturating_sub(self.0))
    }
}

pub(crate) fn on_tick() {
    let now = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    task::on_tick(now);
}
