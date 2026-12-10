//! Device I/O capabilities.
//!
//! A service gets an [`IoPortRange`] only for a device listed in the
//! platform description, and only once. Port I/O exists on x86 only, so it
//! is an optional capability (FW-3): elsewhere `claim` returns
//! `Unsupported`. `MmioRegion` and `DmaBuffer` arrive with PCI in phase 1.

use crate::sync::SpinLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimError {
    /// Not a known device range.
    Unknown,
    AlreadyClaimed,
    Unsupported,
}

struct PortDevice {
    name: &'static str,
    base: u16,
    len: u16,
    claimed: bool,
    on_claim: Option<fn()>,
}

static DEVICES: SpinLock<[PortDevice; 1]> = SpinLock::new([PortDevice {
    name: "com1",
    base: 0x3F8,
    len: 8,
    claimed: false,
    on_claim: Some(crate::arch::serial::retire_early),
}]);

/// Exclusive access to a contiguous range of I/O ports owned by one device.
pub struct IoPortRange {
    base: u16,
    len: u16,
    name: &'static str,
}

impl IoPortRange {
    pub fn claim(base: u16, len: u16) -> Result<Self, ClaimError> {
        if !cfg!(target_arch = "x86_64") {
            return Err(ClaimError::Unsupported);
        }
        let mut devs = DEVICES.lock();
        let d = devs.iter_mut().find(|d| d.base == base && d.len == len).ok_or(ClaimError::Unknown)?;
        if d.claimed {
            return Err(ClaimError::AlreadyClaimed);
        }
        d.claimed = true;
        if let Some(f) = d.on_claim {
            f();
        }
        Ok(IoPortRange { base, len, name: d.name })
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn read8(&self, offset: u16) -> u8 {
        assert!(offset < self.len, "port offset out of range");
        // SAFETY: the port lies inside a device range this capability owns
        // exclusively; device side effects cannot touch kernel memory
        // (the only claimable devices have no DMA).
        unsafe { crate::arch::cpu::inb(self.base + offset) }
    }

    pub fn write8(&self, offset: u16, val: u8) {
        assert!(offset < self.len, "port offset out of range");
        // SAFETY: as in read8.
        unsafe { crate::arch::cpu::outb(self.base + offset, val) }
    }
}

impl Drop for IoPortRange {
    fn drop(&mut self) {
        if let Some(d) = DEVICES.lock().iter_mut().find(|d| d.base == self.base) {
            d.claimed = false;
        }
    }
}
