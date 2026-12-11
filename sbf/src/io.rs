//! Device register windows.
//!
//! A [`Regs`] is obtained only by claiming a device from the platform
//! description, so it covers exactly that device's registers. Every access
//! is bounds-checked. MMIO works everywhere; port I/O exists only on x86
//! and is therefore an optional capability (FW-3).

use crate::platform::RegSpace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimError {
    /// No such device in the platform description.
    Unknown,
    AlreadyClaimed,
    /// Its interrupt line is taken or reserved.
    IrqBusy,
    /// Register space not supported on this architecture.
    Unsupported,
}

pub struct Regs {
    space: RegSpace,
}

impl Regs {
    pub(crate) fn new(space: RegSpace) -> Option<Regs> {
        match space {
            RegSpace::Port { .. } if !cfg!(target_arch = "x86_64") => None,
            RegSpace::Mmio { base, len } if base.checked_add(len)? > crate::arch::MAX_PHYS => None,
            _ => Some(Regs { space }),
        }
    }

    pub fn len(&self) -> usize {
        match self.space {
            RegSpace::Mmio { len, .. } => len as usize,
            RegSpace::Port { len, .. } => len as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_port_io(&self) -> bool {
        matches!(self.space, RegSpace::Port { .. })
    }

    fn check(&self, off: usize, width: usize) {
        assert!(off % width == 0 && off + width <= self.len(), "register offset {:#x} out of range", off);
    }

    pub fn read8(&self, off: usize) -> u8 {
        self.check(off, 1);
        match self.space {
            // SAFETY: [base, base+len) is the MMIO window of a device this
            // capability owns exclusively, inside the kernel's device
            // mapping (checked against MAX_PHYS in new()). Claimable
            // devices do no DMA (PCI functions are never allowed to master
            // the bus, `pci.rs`), so register writes cannot reach RAM.
            RegSpace::Mmio { base, .. } => unsafe { ((crate::mem::phys_to_virt(base as usize) + off) as *const u8).read_volatile() },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: port range owned exclusively by this capability.
            RegSpace::Port { base, .. } => unsafe { crate::arch::cpu::inb(base + off as u16) },
            #[cfg(not(target_arch = "x86_64"))]
            RegSpace::Port { .. } => unreachable!(),
        }
    }

    pub fn write8(&self, off: usize, v: u8) {
        self.check(off, 1);
        match self.space {
            // SAFETY: as in read8.
            RegSpace::Mmio { base, .. } => unsafe { ((crate::mem::phys_to_virt(base as usize) + off) as *mut u8).write_volatile(v) },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: port range owned exclusively by this capability.
            RegSpace::Port { base, .. } => unsafe { crate::arch::cpu::outb(base + off as u16, v) },
            #[cfg(not(target_arch = "x86_64"))]
            RegSpace::Port { .. } => unreachable!(),
        }
    }

    pub fn read16(&self, off: usize) -> u16 {
        self.check(off, 2);
        match self.space {
            // SAFETY: as in read8; offset is 2-byte aligned (checked).
            RegSpace::Mmio { base, .. } => unsafe { ((crate::mem::phys_to_virt(base as usize) + off) as *const u16).read_volatile() },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: port range owned exclusively by this capability.
            RegSpace::Port { base, .. } => unsafe { crate::arch::cpu::inw(base + off as u16) },
            #[cfg(not(target_arch = "x86_64"))]
            RegSpace::Port { .. } => unreachable!(),
        }
    }

    pub fn write16(&self, off: usize, v: u16) {
        self.check(off, 2);
        match self.space {
            // SAFETY: as in read8; offset is 2-byte aligned (checked).
            RegSpace::Mmio { base, .. } => unsafe { ((crate::mem::phys_to_virt(base as usize) + off) as *mut u16).write_volatile(v) },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: port range owned exclusively by this capability.
            RegSpace::Port { base, .. } => unsafe { crate::arch::cpu::outw(base + off as u16, v) },
            #[cfg(not(target_arch = "x86_64"))]
            RegSpace::Port { .. } => unreachable!(),
        }
    }

    pub fn read32(&self, off: usize) -> u32 {
        self.check(off, 4);
        match self.space {
            // SAFETY: as in read8; offset is 4-byte aligned (checked).
            RegSpace::Mmio { base, .. } => unsafe { ((crate::mem::phys_to_virt(base as usize) + off) as *const u32).read_volatile() },
            RegSpace::Port { .. } => panic!("32-bit port I/O not supported"),
        }
    }

    pub fn write32(&self, off: usize, v: u32) {
        self.check(off, 4);
        match self.space {
            // SAFETY: as in read8; offset is 4-byte aligned (checked).
            RegSpace::Mmio { base, .. } => unsafe { ((crate::mem::phys_to_virt(base as usize) + off) as *mut u32).write_volatile(v) },
            RegSpace::Port { .. } => panic!("32-bit port I/O not supported"),
        }
    }
}
