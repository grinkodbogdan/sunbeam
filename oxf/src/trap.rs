//! Architecture-neutral interrupt bookkeeping.
//!
//! Every arch interrupt handler does:
//! `enter(); ...tick() / irq(n)...; exit(); preempt_point();`
//! `preempt_point` runs on the interrupted task's own stack with
//! interrupts disabled, so it may switch tasks (preemptive scheduling).

use crate::{irq, task, time};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static DEPTH: AtomicU32 = AtomicU32::new(0);
static NEED_RESCHED: AtomicBool = AtomicBool::new(false);

pub(crate) fn enter() {
    DEPTH.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn exit() {
    DEPTH.fetch_sub(1, Ordering::Relaxed);
}

pub fn in_interrupt() -> bool {
    DEPTH.load(Ordering::Relaxed) != 0
}

pub(crate) fn tick() {
    time::on_tick();
    NEED_RESCHED.store(true, Ordering::Relaxed);
}

pub(crate) fn irq(n: u32) {
    irq::dispatch(n);
}

/// A task became runnable; reconsider at the next preemption point.
pub(crate) fn request_resched() {
    NEED_RESCHED.store(true, Ordering::Relaxed);
}

pub(crate) fn preempt_point() {
    if DEPTH.load(Ordering::Relaxed) == 0 && NEED_RESCHED.swap(false, Ordering::Relaxed) && task::started() {
        crate::arch::request_switch();
    }
}

/// Inline preemption, for backends whose trap frames live on task stacks.
#[allow(dead_code)] // Cortex-M preempts via PendSV instead
pub(crate) fn preempt_now() {
    task::preempt();
}
