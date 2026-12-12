//! Interrupt lines as capabilities.
//!
//! Numbers are platform IRQ numbers as the platform description gives
//! them (PIC line, PLIC source, GIC INTID, NVIC IRQ). Handlers run in
//! interrupt context with interrupts disabled: they must not block
//! (WaitQueue::wait_until panics there).

use crate::{arch, sync::SpinLock};

/// Driver hosts forward dozens of lines on a phone or board SoC (device
/// tree); PCs and MCUs need few.
const SLOTS: usize = if !crate::profile::MICRO && cfg!(any(target_arch = "aarch64", target_arch = "riscv64")) { 128 } else { 16 };

static TABLE: SpinLock<[(u32, Option<fn()>, bool); SLOTS]> = SpinLock::new([(0, None, false); SLOTS]);
/// Handlers that are told which line fired (one handler for many devices).
static TABLE_ARG: SpinLock<[(u32, Option<fn(u32)>); SLOTS]> = SpinLock::new([(0, None); SLOTS]);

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

    /// Installs a handler that receives the line number, and unmasks it.
    pub fn set_handler_irq(&self, f: fn(u32)) {
        {
            let mut t = TABLE_ARG.lock();
            if let Some(e) = t.iter_mut().find(|e| e.1.is_none() || e.0 == self.irq) {
                *e = (self.irq, Some(f));
            }
        }
        arch::intc::enable(self.irq);
    }

    /// Masks the line (a level-triggered line stays masked until the
    /// device's driver has quieted it).
    pub fn mask(&self) {
        arch::intc::disable(self.irq);
    }

    pub fn unmask(&self) {
        arch::intc::enable(self.irq);
    }

    /// Edge or level sensing, where the controller has the choice.
    pub fn set_edge(&self, edge: bool) {
        #[cfg(target_arch = "aarch64")]
        arch::intc::set_edge(self.irq, edge);
        #[cfg(not(target_arch = "aarch64"))]
        let _ = edge;
    }
}

/// Masks a line from its own handler (which has no `IrqLine`).
pub(crate) fn mask_line(irq: u32) {
    arch::intc::disable(irq);
}

impl Drop for IrqLine {
    fn drop(&mut self) {
        arch::intc::disable(self.irq);
        if let Some(e) = TABLE_ARG.lock().iter_mut().find(|e| e.0 == self.irq && e.1.is_some()) {
            *e = (0, None);
        }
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
    let with_irq = TABLE_ARG.lock().iter().find(|e| e.0 == irq && e.1.is_some()).and_then(|e| e.1);
    if let Some(f) = with_irq {
        f(irq);
    }
}

pub fn in_interrupt() -> bool {
    crate::trap::in_interrupt()
}
