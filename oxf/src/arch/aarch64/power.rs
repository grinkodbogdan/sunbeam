//! AArch64 power control via PSCI (TRUSTED).

use super::cpu;
use crate::platform::{self, PowerOff};
use core::arch::asm;

const SYSTEM_OFF: u64 = 0x8400_0008;
const SYSTEM_RESET: u64 = 0x8400_0009;

fn psci(func: u64) {
    match platform::with(|b| b.poweroff) {
        // SAFETY: PSCI calls are handled by firmware/hypervisor and do not
        // return for SYSTEM_OFF/RESET; the conduit comes from the DT.
        PowerOff::PsciHvc => unsafe { asm!("hvc #0", inlateout("x0") func => _, options(nostack)) },
        // SAFETY: as above, via the secure monitor.
        PowerOff::PsciSmc => unsafe { asm!("smc #0", inlateout("x0") func => _, options(nostack)) },
        _ => {}
    }
}

pub(crate) fn shutdown() -> ! {
    psci(SYSTEM_OFF);
    cpu::halt_forever()
}

pub(crate) fn reset() -> ! {
    psci(SYSTEM_RESET);
    cpu::halt_forever()
}

pub(crate) fn panic_exit() -> ! {
    if platform::cmdline_has("qemu_exit") {
        psci(SYSTEM_OFF);
    }
    cpu::halt_forever()
}
