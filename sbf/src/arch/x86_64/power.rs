//! Power control (TRUSTED).

use super::cpu::{self, inb, outb, outl, outw};
use crate::platform;

/// QEMU isa-debug-exit: exit status = (code << 1) | 1. Only used when the
/// kernel command line contains `qemu_exit`.
fn qemu_debug_exit(code: u32) {
    if platform::cmdline_has("qemu_exit") {
        // SAFETY: the user asked for this device on the command line; QEMU
        // maps it at 0xF4 with -device isa-debug-exit,iobase=0xf4,iosize=4.
        unsafe { outl(0xF4, code) };
    }
}

pub(crate) fn shutdown() -> ! {
    qemu_debug_exit(0x10);
    if cpu::hypervisor_present() {
        // SAFETY: under QEMU with SeaBIOS the PIIX4/ICH9 PM block is at
        // 0x600; writing SLP_TYP|SLP_EN powers off. Real hardware needs the
        // ACPI path (with ACPI support).
        unsafe { outw(0x604, 0x2000) };
    }
    cpu::halt_forever()
}

pub(crate) fn panic_exit() -> ! {
    qemu_debug_exit(0x11);
    cpu::halt_forever()
}

pub(crate) fn reset() -> ! {
    // SAFETY: pulsing the 8042 reset line restarts the machine.
    unsafe {
        for _ in 0..100_000 {
            if inb(0x64) & 0x02 == 0 {
                break;
            }
        }
        outb(0x64, 0xFE);
    }
    cpu::halt_forever()
}
