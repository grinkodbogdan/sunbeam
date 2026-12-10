//! Debug helpers usable from safe services.

/// Raises a breakpoint exception. OXF logs it and resumes, which exercises
/// the full trap path (IST switch, SSE save, iretq).
pub fn breakpoint() {
    crate::arch::cpu::breakpoint();
}
