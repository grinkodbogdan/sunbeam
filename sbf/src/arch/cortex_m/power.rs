//! Cortex-M power control (TRUSTED). MCUs have no "off": shutdown parks
//! the core in WFI with interrupts masked (lowest-power idle).

use super::cpu;

pub(crate) fn shutdown() -> ! {
    cpu::halt_forever()
}

pub(crate) fn reset() -> ! {
    // SAFETY: AIRCR SYSRESETREQ with the required VECTKEY resets the chip.
    unsafe { (0xE000_ED0C as *mut u32).write_volatile(0x05FA_0004) };
    cpu::halt_forever()
}

pub(crate) fn panic_exit() -> ! {
    cpu::halt_forever()
}
