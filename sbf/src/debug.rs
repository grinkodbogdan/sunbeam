//! Debug helpers usable from safe services.

/// Raises a debug exception that SBF logs and resumes from, exercising the
/// full trap path. (Cortex-M uses SVC: BKPT without a debugger is fatal.)
pub fn breakpoint() {
    crate::arch::cpu::breakpoint();
}
