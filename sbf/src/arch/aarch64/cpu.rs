//! AArch64 CPU primitives (TRUSTED).

use core::arch::asm;

#[inline]
pub(crate) fn irqs_enabled() -> bool {
    let daif: u64;
    // SAFETY: reading DAIF has no side effects.
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack)) };
    daif & (1 << 7) == 0
}

/// Not `nomem`: acts as a compiler barrier for critical sections.
#[inline]
pub(crate) fn disable_irqs() {
    // SAFETY: masking IRQs is always safe.
    unsafe { asm!("msr daifset, #2", options(nostack)) };
}

/// # Safety
/// Vectors and GIC must be set up; caller not inside a critical section.
#[inline]
pub(crate) unsafe fn enable_irqs() {
    // SAFETY: forwarded to caller.
    unsafe { asm!("msr daifclr, #2", options(nostack)) };
}

/// WFI wakes on a pending IRQ even while PSTATE.I masks it, so the
/// check-then-sleep race cannot lose a wake-up.
#[inline]
pub(crate) fn wait_for_interrupt() {
    // SAFETY: briefly unmasks IRQs from the idle loop only.
    unsafe { asm!("wfi", "msr daifclr, #2", "isb", "msr daifset, #2", options(nostack)) };
}

/// Writes back data-cache lines covering [va, va+len) to memory (for
/// memory a device reads without snooping, like a scanned-out framebuffer).
pub(crate) fn clean_dcache(va: usize, len: usize) {
    let mut p = va & !63;
    while p < va + len {
        // SAFETY: cache maintenance by VA on mapped kernel memory has no
        // effect on its contents.
        unsafe { asm!("dc cvac, {}", in(reg) p, options(nostack)) };
        p += 64;
    }
    // SAFETY: barrier only.
    unsafe { asm!("dsb sy", options(nostack)) };
}

/// Writes back and invalidates [va, va+len) (memory about to be mapped
/// uncached must leave no dirty lines behind).
pub(crate) fn flush_dcache(va: usize, len: usize) {
    let mut p = va & !63;
    while p < va + len {
        // SAFETY: cache maintenance by VA on mapped kernel memory.
        unsafe { asm!("dc civac, {}", in(reg) p, options(nostack)) };
        p += 64;
    }
    // SAFETY: barrier only.
    unsafe { asm!("dsb sy", options(nostack)) };
}

/// A secure monitor call (SMC Calling Convention): x0-x7 in, x0-x3 out.
/// # Safety
/// Firmware calls can change any state the firmware controls; callers
/// decide which functions to allow.
pub(crate) unsafe fn smc(a: [u64; 8]) -> ([u64; 4], u64) {
    let (r0, r1, r2, r3, r6): (u64, u64, u64, u64, u64);
    // SAFETY: forwarded to caller; SMCCC preserves x18-x30 and the stack.
    unsafe {
        asm!("smc #0",
            inout("x0") a[0] => r0, inout("x1") a[1] => r1, inout("x2") a[2] => r2, inout("x3") a[3] => r3,
            inout("x4") a[4] => _, inout("x5") a[5] => _, inout("x6") a[6] => r6, inout("x7") a[7] => _,
            out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _,
            out("x14") _, out("x15") _, out("x16") _, out("x17") _,
            options(nostack))
    };
    ([r0, r1, r2, r3], r6)
}

/// The core's clock, estimated: a chain of dependent adds (one cycle each
/// on every ARMv8 core) timed against the generic counter. Tells whether
/// the boot loader left the CPU slow; no PMU access (a hypervisor may trap
/// it).
pub(crate) fn estimate_mhz() -> u64 {
    const ITERS: u64 = 250_000; // x 8 adds = 2M cycles
    let t0 = cycles();
    // SAFETY: register arithmetic only.
    unsafe {
        asm!("1:",
            "add {a}, {a}, #1", "add {a}, {a}, #1", "add {a}, {a}, #1", "add {a}, {a}, #1",
            "add {a}, {a}, #1", "add {a}, {a}, #1", "add {a}, {a}, #1", "add {a}, {a}, #1",
            "subs {n}, {n}, #1", "b.ne 1b",
            a = inout(reg) 0u64 => _, n = inout(reg) ITERS => _, options(nomem, nostack))
    };
    let dt = cycles() - t0;
    if dt == 0 { 0 } else { ITERS * 8 * counter_hz() / dt / 1_000_000 }
}

pub(crate) fn halt_forever() -> ! {
    disable_irqs();
    loop {
        // SAFETY: wfi has no memory effects.
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}

/// The generic timer's frequency (19.2 MHz on Qualcomm phones). Some boot
/// loaders leave CNTFRQ unprogrammed: assume the usual crystal then.
pub(crate) fn counter_hz() -> u64 {
    let hz: u64;
    // SAFETY: reading the counter frequency has no side effects.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
    if hz == 0 { 19_200_000 } else { hz }
}

#[inline]
pub(crate) fn cycles() -> u64 {
    let c: u64;
    // SAFETY: reading the virtual counter has no side effects.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

#[inline]
pub(crate) fn breakpoint() {
    // SAFETY: the sync handler logs BRK and resumes after it.
    unsafe { asm!("brk #0", options(nomem, nostack)) };
}

pub(crate) fn name() -> &'static str {
    let midr: u64;
    // SAFETY: reading MIDR_EL1 has no side effects.
    unsafe { asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack)) };
    match (midr >> 24 & 0xFF, midr >> 4 & 0xFFF) {
        (0x41, 0xD03) => "Cortex-A53",
        (0x41, 0xD04) => "Cortex-A35",
        (0x41, 0xD05) => "Cortex-A55",
        (0x41, 0xD07) => "Cortex-A57",
        (0x41, 0xD08) => "Cortex-A72",
        (0x41, 0xD0B) => "Cortex-A76",
        (0x41, _) => "Arm Cortex-A",
        (0x51, 0x201 | 0x205 | 0x211) => "Qualcomm Kryo",
        (0x51, _) => "Qualcomm",
        _ => "ARMv8-A",
    }
}
