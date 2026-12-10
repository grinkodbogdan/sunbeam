//! RISC-V CPU primitives (TRUSTED).

use super::{chip, mode, xcsr};
use core::arch::asm;

#[inline]
pub(crate) fn irqs_enabled() -> bool {
    let s: usize;
    // SAFETY: reading the status CSR has no side effects.
    unsafe { asm!(concat!("csrr {0}, ", xcsr!("status")), out(reg) s, options(nomem, nostack)) };
    s & mode::STATUS_IE != 0
}

/// Not `nomem`: acts as a compiler barrier for critical sections.
#[inline]
pub(crate) fn disable_irqs() {
    // SAFETY: clearing the global interrupt enable is always safe.
    unsafe { asm!(concat!("csrc ", xcsr!("status"), ", {0}"), in(reg) mode::STATUS_IE, options(nostack)) };
}

/// # Safety
/// The trap vector must be installed and the caller not inside a critical
/// section.
#[inline]
pub(crate) unsafe fn enable_irqs() {
    // SAFETY: forwarded to caller.
    unsafe { asm!(concat!("csrs ", xcsr!("status"), ", {0}"), in(reg) mode::STATUS_IE, options(nostack)) };
}

/// Enables individual interrupt sources in the xIE register.
#[allow(dead_code)] // ESP32-C3 routes interrupts through its matrix instead
pub(crate) fn set_ie(bits: usize) {
    // SAFETY: only unmasks sources whose handlers exist (timer, PLIC).
    unsafe { asm!(concat!("csrs ", xcsr!("ie"), ", {0}"), in(reg) bits, options(nostack)) };
}

/// WFI wakes on any pending enabled source even with the global enable
/// off, so the check-then-sleep race cannot lose a wake-up.
#[inline]
pub(crate) fn wait_for_interrupt() {
    // SAFETY: interrupts are briefly enabled only from the idle loop,
    // after the trap vector is installed.
    unsafe {
        asm!(
            "wfi",
            concat!("csrs ", xcsr!("status"), ", {0}"),
            concat!("csrc ", xcsr!("status"), ", {0}"),
            in(reg) mode::STATUS_IE,
            options(nostack)
        )
    };
}

pub(crate) fn halt_forever() -> ! {
    disable_irqs();
    loop {
        // SAFETY: wfi has no memory effects.
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}

/// The chip's free-running timer, in `time::cycle_hz()` units.
#[inline]
pub(crate) fn cycles() -> u64 {
    chip::timer::cycles()
}

#[inline]
pub(crate) fn breakpoint() {
    // SAFETY: the trap handler logs ebreak and resumes after it.
    unsafe { asm!("ebreak", options(nomem, nostack)) };
}

pub(crate) fn name() -> &'static str {
    chip::CPU
}
