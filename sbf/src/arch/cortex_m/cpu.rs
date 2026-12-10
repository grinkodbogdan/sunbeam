//! Cortex-M CPU primitives (TRUSTED).

use core::arch::asm;

#[inline]
pub(crate) fn irqs_enabled() -> bool {
    let primask: u32;
    // SAFETY: reading PRIMASK has no side effects.
    unsafe { asm!("mrs {}, primask", out(reg) primask, options(nomem, nostack)) };
    primask & 1 == 0
}

/// Not `nomem`: acts as a compiler barrier for critical sections.
#[inline]
pub(crate) fn disable_irqs() {
    // SAFETY: setting PRIMASK is always safe.
    unsafe { asm!("cpsid i", options(nostack)) };
}

/// # Safety
/// Vector table and NVIC must be set up; caller not inside a critical
/// section.
#[inline]
pub(crate) unsafe fn enable_irqs() {
    // SAFETY: forwarded to caller.
    unsafe { asm!("cpsie i", options(nostack)) };
}

/// WFI wakes on a pending interrupt even with PRIMASK set, so the
/// check-then-sleep race cannot lose a wake-up.
#[inline]
pub(crate) fn wait_for_interrupt() {
    // SAFETY: briefly unmasks interrupts from the idle loop only.
    unsafe { asm!("wfi", "cpsie i", "isb", "cpsid i", options(nostack)) };
}

pub(crate) fn halt_forever() -> ! {
    disable_irqs();
    loop {
        // SAFETY: wfi has no memory effects.
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}

pub(crate) fn cycles() -> u64 {
    super::timer::cycles()
}

/// BKPT without an attached debugger escalates to HardFault, so Sunbeam-M
/// uses SVC as its resumable debug exception.
#[inline]
pub(crate) fn breakpoint() {
    // SAFETY: the SVCall handler logs and returns.
    unsafe { asm!("svc #0", options(nomem, nostack)) };
}

pub(crate) fn ipsr() -> u32 {
    let v: u32;
    // SAFETY: reading IPSR has no side effects.
    unsafe { asm!("mrs {}, ipsr", out(reg) v, options(nomem, nostack)) };
    v & 0x1FF
}

pub(crate) fn name() -> &'static str {
    // SAFETY: CPUID is a read-only SCB register.
    let cpuid = unsafe { (0xE000_ED00 as *const u32).read_volatile() };
    match (cpuid >> 4) & 0xFFF {
        0xC23 => "Cortex-M3",
        0xC24 => "Cortex-M4",
        0xC27 => "Cortex-M7",
        0xD21 => "Cortex-M33",
        _ => "Cortex-M",
    }
}
