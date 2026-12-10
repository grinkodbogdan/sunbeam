//! Interrupt lines as capabilities.
//!
//! Handlers run in interrupt context with interrupts disabled: they must
//! not block (WaitQueue::wait_until panics there). They typically drain
//! the device and wake a task.

use crate::{arch, sync::SpinLock};

const LINES: usize = 16;
/// Lines OXF keeps for itself: 0 = system timer, 2 = PIC cascade.
const RESERVED: u16 = (1 << 0) | (1 << 2);

static HANDLERS: SpinLock<([Option<fn()>; LINES], u16)> = SpinLock::new(([None; LINES], RESERVED));

pub struct IrqLine {
    line: u8,
}

impl IrqLine {
    /// Claims an interrupt line; `None` if reserved, out of range or taken.
    pub fn claim(line: u8) -> Option<IrqLine> {
        if line as usize >= LINES {
            return None;
        }
        let mut h = HANDLERS.lock();
        if h.1 & (1 << line) != 0 {
            return None;
        }
        h.1 |= 1 << line;
        Some(IrqLine { line })
    }

    pub fn line(&self) -> u8 {
        self.line
    }

    /// Installs the handler and unmasks the line.
    pub fn set_handler(&self, f: fn()) {
        HANDLERS.lock().0[self.line as usize] = Some(f);
        arch::pic::unmask(self.line);
    }
}

impl Drop for IrqLine {
    fn drop(&mut self) {
        arch::pic::mask(self.line);
        let mut h = HANDLERS.lock();
        h.0[self.line as usize] = None;
        h.1 &= !(1 << self.line);
    }
}

pub(crate) fn dispatch(line: u8) {
    let handler = HANDLERS.lock().0.get(line as usize).copied().flatten();
    if let Some(f) = handler {
        f();
    }
}

pub fn in_interrupt() -> bool {
    arch::trap::in_interrupt()
}
