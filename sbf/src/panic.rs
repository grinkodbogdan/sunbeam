//! Kernel panic handler (TRUSTED). Uses no locks: prints straight to the
//! serial port and stops the machine.

use crate::arch;
use core::fmt::Write;
use core::panic::PanicInfo;
use crate::atomic::{AtomicBool, Ordering};

static PANICKING: AtomicBool = AtomicBool::new(false);

/// The serial port gets the text as it is formatted; the screen and the
/// RAM log get it collected first, in one piece (one panel refresh, and
/// nothing lost if formatting itself faults part way).
struct Raw {
    buf: [u8; 768],
    len: usize,
}
impl Write for Raw {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        arch::console::panic_write(s.as_bytes());
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

fn show(bytes: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    crate::arch::msm8996::ramlog(bytes);
    crate::fbcon::write(bytes);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    arch::cpu::disable_irqs();
    if PANICKING.swap(true, Ordering::SeqCst) {
        arch::console::panic_write(b"\n*** nested panic\n");
        show(b"\n*** nested panic\n");
        arch::cpu::halt_forever();
    }
    let mut r = Raw { buf: [0; 768], len: 0 };
    let _ = write!(r, "\n*** KERNEL PANIC: {}\n", info);
    if let Some(name) = crate::task::try_current_name() {
        let _ = writeln!(r, "*** in task '{}'", name);
    }
    let _ = writeln!(r, "*** system halted");
    show(&r.buf[..r.len]);
    arch::power::panic_exit()
}
