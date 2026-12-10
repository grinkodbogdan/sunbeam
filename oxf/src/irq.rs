//! Interrupt lines as capabilities.
//!
//! Numbers are platform IRQ numbers as the platform description gives
//! them (PIC line, PLIC source, GIC INTID, NVIC IRQ). Handlers run in
//! interrupt context with interrupts disabled: they must not block
//! (WaitQueue::wait_until panics there).

use crate::{arch, sync::SpinLock};

const SLOTS: usize = 16;

static TABLE: SpinLock<[(u32, Option<fn()>, bool); SLOTS]> = SpinLock::new([(0, None, false); SLOTS]);

pub struct IrqLine {
    irq: u32,
}

impl IrqLine {
    /// Claims an interrupt line; `None` if the arch reserves it or it is taken.
    pub fn claim(irq: u32) -> Option<IrqLine> {
        if !arch::intc::claimable(irq) {
            return None;
        }
        let mut t = TABLE.lock();
        if t.iter().any(|e| e.2 && e.0 == irq) {
            return None;
        }
        let slot = t.iter_mut().find(|e| !e.2)?;
        *slot = (irq, None, true);
        Some(IrqLine { irq })
    }

    pub fn number(&self) -> u32 {
        self.irq
    }

    /// Installs the handler and unmasks the line.
    pub fn set_handler(&self, f: fn()) {
        if let Some(e) = TABLE.lock().iter_mut().find(|e| e.2 && e.0 == self.irq) {
            e.1 = Some(f);
        }
        arch::intc::enable(self.irq);
    }
}

impl Drop for IrqLine {
    fn drop(&mut self) {
        arch::intc::disable(self.irq);
        if let Some(e) = TABLE.lock().iter_mut().find(|e| e.2 && e.0 == self.irq) {
            *e = (0, None, false);
        }
    }
}

pub(crate) fn dispatch(irq: u32) {
    let handler = TABLE.lock().iter().find(|e| e.2 && e.0 == irq).and_then(|e| e.1);
    if let Some(f) = handler {
        f();
    }
}

pub fn in_interrupt() -> bool {
    crate::trap::in_interrupt()
}
