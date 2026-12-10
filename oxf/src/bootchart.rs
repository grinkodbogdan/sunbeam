//! Boot chart (BOOT-5): every stage is stamped with the CPU cycle counter,
//! relative to the first instruction of the kernel.

use crate::{arch, sync::SpinLock, time};
use core::sync::atomic::{AtomicU64, Ordering};

const MAX: usize = 16;

static ENTRY: AtomicU64 = AtomicU64::new(0);
static MARKS: SpinLock<([(&'static str, u64); MAX], usize)> = SpinLock::new(([("", 0); MAX], 0));

pub(crate) fn set_entry(tsc: u64) {
    ENTRY.store(tsc, Ordering::Relaxed);
}

pub fn entry_tsc() -> u64 {
    ENTRY.load(Ordering::Relaxed)
}

/// Records the end of a boot stage.
pub fn mark(stage: &'static str) {
    let t = arch::cpu::rdtsc();
    let mut m = MARKS.lock();
    let n = m.1;
    if n < MAX {
        m.0[n] = (stage, t);
        m.1 += 1;
    }
}

/// Calls `f(stage, microseconds_since_kernel_entry)` for each mark.
pub fn for_each(mut f: impl FnMut(&'static str, u64)) {
    let (marks, n) = *MARKS.lock();
    let entry = entry_tsc();
    for &(name, t) in &marks[..n] {
        f(name, time::cycles_to_us(t.saturating_sub(entry)));
    }
}
