//! Boot chart (BOOT-5): every stage is stamped with the cycle counter,
//! relative to the first kernel instruction.

use crate::{arch, sync::SpinLock, time};

const MAX: usize = 16;

static ENTRY: SpinLock<u64> = SpinLock::new(0);
static MARKS: SpinLock<([(&'static str, u64); MAX], usize)> = SpinLock::new(([("", 0); MAX], 0));

pub(crate) fn set_entry(cycles: u64) {
    *ENTRY.lock() = cycles;
}

pub fn entry_cycles() -> u64 {
    *ENTRY.lock()
}

/// Records the end of a boot stage.
pub fn mark(stage: &'static str) {
    let t = arch::cpu::cycles();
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
    let entry = entry_cycles();
    for &(name, t) in &marks[..n] {
        f(name, time::cycles_to_us(t.saturating_sub(entry)));
    }
}
