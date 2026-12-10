//! Kernel panic handler (TRUSTED). Uses no locks: prints straight to the
//! serial port and stops the machine.

use crate::{arch, platform};
use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};

static PANICKING: AtomicBool = AtomicBool::new(false);

struct Raw;
impl Write for Raw {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        arch::serial::panic_write(s.as_bytes());
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    arch::cpu::disable_irqs();
    if PANICKING.swap(true, Ordering::SeqCst) {
        arch::serial::panic_write(b"\n*** nested panic\n");
        arch::cpu::halt_forever();
    }
    let _ = write!(Raw, "\n*** KERNEL PANIC: {}\n", info);
    if let Some(name) = crate::task::try_current_name() {
        let _ = writeln!(Raw, "*** in task '{}'", name);
    }
    let _ = writeln!(Raw, "*** system halted");
    if platform::cmdline_has("qemu_exit") {
        arch::power::qemu_debug_exit(0x11);
    }
    arch::cpu::halt_forever()
}
