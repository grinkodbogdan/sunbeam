//! Kernel panic handler (TRUSTED). Uses no locks: prints straight to the
//! serial port and stops the machine.

use crate::arch;
use core::fmt::Write;
use core::panic::PanicInfo;
use crate::atomic::{AtomicBool, Ordering};

static PANICKING: AtomicBool = AtomicBool::new(false);

struct Raw;
impl Write for Raw {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        arch::console::panic_write(s.as_bytes());
        crate::fbcon::write(s.as_bytes());
        #[cfg(target_arch = "aarch64")]
        crate::arch::msm8996::ramlog(s.as_bytes());
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    arch::cpu::disable_irqs();
    if PANICKING.swap(true, Ordering::SeqCst) {
        arch::console::panic_write(b"\n*** nested panic\n");
        arch::cpu::halt_forever();
    }
    let _ = write!(Raw, "\n*** KERNEL PANIC: {}\n", info);
    if let Some(name) = crate::task::try_current_name() {
        let _ = writeln!(Raw, "*** in task '{}'", name);
    }
    let _ = writeln!(Raw, "*** system halted");
    arch::power::panic_exit()
}
