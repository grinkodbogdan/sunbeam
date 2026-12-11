//! Kernel console. Output goes to the early arch console until a driver
//! service registers a [`ConsoleSink`].

use crate::arch;
use crate::sync::SpinLock;
use core::fmt::{self, Write};

pub trait ConsoleSink: Sync {
    /// Writes raw bytes. `\n` handling is the sink's job.
    fn write_bytes(&self, bytes: &[u8]);
}

static SINK: SpinLock<Option<&'static dyn ConsoleSink>> = SpinLock::new(None);
static OUT: SpinLock<()> = SpinLock::new(());

pub fn set_sink(sink: &'static dyn ConsoleSink) {
    *SINK.lock() = Some(sink);
}

fn emit(bytes: &[u8]) {
    crate::fbcon::write(bytes);
    #[cfg(target_arch = "aarch64")]
    crate::arch::msm8996::ramlog(bytes);
    let sink = *SINK.lock();
    match sink {
        Some(s) => s.write_bytes(bytes),
        None => arch::console::early_write(bytes),
    }
}

struct Out;
impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        emit(s.as_bytes());
        Ok(())
    }
}

/// The kernel log only (serial, RAM log), never the screen: what programs
/// write to /dev/kmsg.
#[cfg(target_arch = "aarch64")]
pub fn log_bytes(bytes: &[u8]) {
    let _serialize = OUT.lock();
    #[cfg(target_arch = "aarch64")]
    crate::arch::msm8996::ramlog(bytes);
    let sink = *SINK.lock();
    match sink {
        Some(s) => s.write_bytes(bytes),
        None => arch::console::early_write(bytes),
    }
}

/// Writes raw bytes to the console (for terminal emulation in personalities).
pub fn write_bytes(bytes: &[u8]) {
    let _serialize = OUT.lock();
    emit(bytes);
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    let _serialize = OUT.lock();
    let _ = Out.write_fmt(args);
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => { $crate::console::_print(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($arg:tt)*) => { $crate::console::_print(format_args!("{}\n", format_args!($($arg)*))) };
}

/// The end of the previous boot's kernel log, where the board keeps it
/// across a reset.
#[cfg(target_arch = "aarch64")]
pub fn last_boot_log() -> &'static [u8] {
    crate::arch::msm8996::last_log()
}

/// This boot's kernel log, where the board keeps one in RAM.
#[cfg(target_arch = "aarch64")]
pub fn boot_log() -> alloc::vec::Vec<u8> {
    crate::arch::msm8996::current_log()
}
