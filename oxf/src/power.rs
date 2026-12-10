//! Power control.

use crate::{arch, platform};

/// Powers the machine off if possible; otherwise halts.
pub fn shutdown() -> ! {
    arch::cpu::disable_irqs();
    if platform::cmdline_has("qemu_exit") {
        arch::power::qemu_debug_exit(0x10);
    }
    arch::power::acpi_off_under_hypervisor();
    arch::cpu::halt_forever()
}

pub fn reboot() -> ! {
    arch::power::reset()
}
