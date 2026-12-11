//! Xtensa CPU primitives (TRUSTED). Each is a small assembly function in
//! entry.s; calling one is also a compiler barrier.

unsafe extern "C" {
    fn sbf_xt_rsil0() -> u32;
    fn sbf_xt_rsil3() -> u32;
    fn sbf_xt_ps() -> u32;
    fn sbf_xt_wait();
    fn sbf_xt_halt() -> !;
    fn sbf_xt_syscall();
    fn sbf_xt_prid() -> u32;
}

#[inline]
pub(crate) fn irqs_enabled() -> bool {
    // SAFETY: reading PS has no side effects.
    unsafe { sbf_xt_ps() & 0xF == 0 }
}

/// Raises PS.INTLEVEL to 3, masking every line the kernel uses.
#[inline]
pub(crate) fn disable_irqs() {
    // SAFETY: raising the interrupt level is always safe.
    unsafe { sbf_xt_rsil3() };
}

/// # Safety
/// Vectors and the interrupt matrix must be set up; caller not inside a
/// critical section.
#[inline]
pub(crate) unsafe fn enable_irqs() {
    // SAFETY: forwarded to caller.
    unsafe { sbf_xt_rsil0() };
}

/// WAITI 0 lowers the level and sleeps in one instruction, so a wake-up
/// between the caller's check and the sleep cannot be lost; returns with
/// interrupts masked again.
#[inline]
pub(crate) fn wait_for_interrupt() {
    // SAFETY: briefly unmasks interrupts from the idle loop only.
    unsafe { sbf_xt_wait() };
}

pub(crate) fn halt_forever() -> ! {
    // SAFETY: WAITI 15 with every interrupt masked never wakes up.
    unsafe { sbf_xt_halt() }
}

pub(crate) fn cycles() -> u64 {
    super::timer::cycles()
}

/// BREAK needs a debugger (it raises the level-6 debug exception), so
/// Sunbeam-M on Xtensa uses SYSCALL as its resumable debug exception.
#[inline]
pub(crate) fn breakpoint() {
    // SAFETY: the exception handler logs and returns past the SYSCALL.
    unsafe { sbf_xt_syscall() };
}

pub(crate) fn name() -> &'static str {
    // SAFETY: reading PRID has no side effects.
    match unsafe { sbf_xt_prid() } {
        0xCDCD => "ESP32-S3 Xtensa LX7, core 0",
        0xABAB => "ESP32-S3 Xtensa LX7, core 1",
        _ => "Xtensa LX7",
    }
}
