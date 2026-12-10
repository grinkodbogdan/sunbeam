//! Power control.

use crate::arch;

/// Powers the machine off if the platform allows; otherwise halts.
pub fn shutdown() -> ! {
    arch::cpu::disable_irqs();
    arch::power::shutdown()
}

pub fn reboot() -> ! {
    arch::cpu::disable_irqs();
    arch::power::reset()
}
