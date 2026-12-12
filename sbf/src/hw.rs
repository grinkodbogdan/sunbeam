//! Device-tree hardware for driver hosts (TRUSTED).
//!
//! A driver host (Linux's drivers in a process) drives the devices of the
//! board's device tree that the kernel does not use itself. It gets them
//! as capabilities: an [`MmioClaim`] for a register window, an [`IrqClaim`]
//! for an interrupt line. The kernel refuses anything that would let a
//! process reach memory it does not own: RAM (except "no-map" carve-outs,
//! which firmware and DSPs share with their drivers), the interrupt
//! controller, PCI configuration space, and devices the kernel uses.
//! Windows the kernel only borrows (a boot framebuffer's display
//! controller) are handed over: the kernel stops using them first.

use crate::platform::{self, MemKind};
use crate::sync::SpinLock;
use alloc::sync::Arc;
use alloc::vec::Vec;

const PAGE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwError {
    /// Zero length, wraps, or beyond the kernel's physical reach.
    Range,
    /// RAM the kernel owns, or a device it uses.
    Kernel,
    /// Another claim holds (part of) it.
    Busy,
}

/// A window of device registers (or a no-map carve-out), page-aligned.
pub struct MmioClaim {
    base: u64,
    len: u64,
    nomap: bool,
}

static CLAIMS: SpinLock<Vec<(u64, u64)>> = SpinLock::new(Vec::new());
/// Ranges the kernel borrows until a driver host wants them (filled
/// before the heap exists: a fixed table).
static BORROWED: SpinLock<[Option<(u64, u64, fn())>; 4]> = SpinLock::new([None; 4]);

fn overlaps(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.0.saturating_add(b.1) && b.0 < a.0.saturating_add(a.1)
}

/// The kernel lends `[base, base+len)` (a boot display, say) and gives it
/// up, calling `release`, when a driver host claims it.
pub(crate) fn lend(base: u64, len: u64, release: fn()) {
    if let Some(slot) = BORROWED.lock().iter_mut().find(|s| s.is_none()) {
        *slot = Some((base, len, release));
    }
}

impl MmioClaim {
    /// Physical base and length (page-aligned).
    pub fn range(&self) -> (u64, u64) {
        (self.base, self.len)
    }

    /// True if this window lies inside a firmware `no-map` DRAM carve-out
    /// (normal non-cacheable memory, not Device-nGnRnE registers).
    pub fn is_nomap(&self) -> bool {
        self.nomap
    }

    /// Physical address of `[off, off+len)` inside the window.
    pub(crate) fn window(&self, off: usize, len: usize) -> Option<u64> {
        let end = (off as u64).checked_add(len as u64)?;
        (end <= self.len).then_some(self.base + off as u64)
    }
}

impl Drop for MmioClaim {
    fn drop(&mut self) {
        CLAIMS.lock().retain(|&r| r != (self.base, self.len));
    }
}

/// Claims the registers at `[base, base+len)` (rounded out to pages).
pub fn claim_mmio(base: u64, len: u64) -> Result<Arc<MmioClaim>, HwError> {
    let start = base & !(PAGE - 1);
    let end = base.checked_add(len).ok_or(HwError::Range)?.checked_add(PAGE - 1).ok_or(HwError::Range)? & !(PAGE - 1);
    if len == 0 || end > crate::arch::MAX_PHYS {
        return Err(HwError::Range);
    }
    let r = (start, end - start);
    let (ok, nomap) = platform::with(|b| {
        let in_ram = b.regions[..b.nregions].iter().any(|m| m.kind == MemKind::Usable && overlaps(r, (m.base, m.len)));
        let in_nomap = b.nomap[..b.nnomap].iter().any(|&(s, l)| r.0 >= s && r.0 + r.1 <= s + l);
        if in_ram && !in_nomap {
            return (false, false);
        }
        // the interrupt controller (GIC distributor + redistributors / PLIC)
        let intc = b.intc.iter().filter(|&&a| a != 0).any(|&a| overlaps(r, (a, 0x20_0000)));
        let ecam = b.pci.and_then(|p| p.ecam).is_some_and(|(base, len, ..)| overlaps(r, (base, len)));
        let used = b.devices[..b.ndevices].iter().zip(&b.claimed[..b.ndevices]).any(|(d, &c)| {
            c && matches!(d.map(|d| d.regs), Some(platform::RegSpace::Mmio { base, len }) if overlaps(r, (base, len)))
        });
        (!(intc || ecam || used), in_nomap)
    });
    if !ok {
        return Err(HwError::Kernel);
    }
    let mut claims = CLAIMS.lock();
    if claims.iter().any(|&c| overlaps(r, c)) {
        return Err(HwError::Busy);
    }
    claims.push(r);
    drop(claims);
    // hand over anything the kernel only borrowed
    let released: Vec<fn()> = {
        let mut b = BORROWED.lock();
        let mut out = Vec::new();
        for slot in b.iter_mut() {
            if let Some((s, l, f)) = *slot {
                if overlaps(r, (s, l)) {
                    out.push(f);
                    *slot = None;
                }
            }
        }
        out
    };
    for f in released {
        f();
    }
    Ok(Arc::new(MmioClaim { base: r.0, len: r.1, nomap }))
}

/// An interrupt line forwarded to a driver host: masked when it fires,
/// counted, and unmasked by the driver host once its driver has handled
/// it (level-triggered lines would fire again at once otherwise).
pub struct IrqClaim {
    line: crate::irq::IrqLine,
}

static FIRED: SpinLock<Vec<(u32, u64)>> = SpinLock::new(Vec::new());
/// Woken whenever a forwarded line fires.
pub static EVENTS: crate::task::WaitQueue = crate::task::WaitQueue::new();

fn on_fire(irq: u32) {
    crate::irq::mask_line(irq);
    if let Some(e) = FIRED.lock().iter_mut().find(|e| e.0 == irq) {
        e.1 += 1;
    }
    EVENTS.wake_all();
}

/// Claims interrupt `intid` (GIC INTID, PLIC source) for forwarding.
pub fn claim_irq(intid: u32) -> Option<IrqClaim> {
    let line = crate::irq::IrqLine::claim(intid)?;
    FIRED.lock().push((intid, 0));
    line.set_handler_irq(on_fire);
    Some(IrqClaim { line })
}

impl IrqClaim {
    pub fn number(&self) -> u32 {
        self.line.number()
    }

    pub fn pending(&self) -> u64 {
        FIRED.lock().iter().find(|e| e.0 == self.number()).map_or(0, |e| e.1)
    }

    pub fn take(&self) -> u64 {
        FIRED.lock().iter_mut().find(|e| e.0 == self.number()).map_or(0, |e| core::mem::take(&mut e.1))
    }

    pub fn mask(&self) {
        self.line.mask();
    }

    pub fn unmask(&self) {
        self.line.unmask();
    }

    /// Level or edge sensing, as the device's driver asks.
    pub fn set_edge(&self, edge: bool) {
        self.line.set_edge(edge);
    }
}

impl Drop for IrqClaim {
    fn drop(&mut self) {
        self.line.mask();
        FIRED.lock().retain(|e| e.0 != self.number());
        EVENTS.wake_all();
    }
}

/// The board's device tree as the firmware passed it (used part only),
/// for driver hosts.
pub fn device_tree() -> Option<&'static [u8]> {
    platform::dtb()
}

/// Physically contiguous memory a driver host gives its devices (and, on
/// Linux in a driver host, its whole RAM: then any page it hands a device
/// has a real physical address). Owned by the driver host; freed with it.
pub struct DmaBuf {
    seg: crate::mem::frame::Segment,
    uncached: bool,
}

impl DmaBuf {
    pub fn phys(&self) -> u64 {
        self.seg.start() as u64
    }
    pub fn len(&self) -> usize {
        self.seg.len()
    }
    pub fn is_empty(&self) -> bool {
        self.seg.is_empty()
    }
    pub fn uncached(&self) -> bool {
        self.uncached
    }
}

/// Allocates `bytes` (rounded up to pages) of zeroed, contiguous memory.
/// Uncached buffers are flushed from the caches first.
pub fn alloc_dma(bytes: usize, uncached: bool) -> Option<Arc<DmaBuf>> {
    let frames = bytes.div_ceil(PAGE as usize);
    if frames == 0 || frames > (256 << 20) / PAGE as usize {
        return None;
    }
    let seg = crate::mem::frame::alloc_segment(frames, crate::mem::frame::Purpose::Other)?;
    #[cfg(target_arch = "aarch64")]
    if uncached {
        crate::arch::cpu::flush_dcache(crate::mem::phys_to_virt(seg.start()), seg.len());
    }
    Some(Arc::new(DmaBuf { seg, uncached }))
}

/// A firmware call on a driver host's behalf (Qualcomm's SCM: remote
/// processors, secure buffers, GPU zap shaders). Only SMCCC calls to the
/// SoC vendor's service ("SiP", owner 2) are passed on; the rest of the
/// firmware (PSCI: CPUs, power off) stays the kernel's.
pub fn firmware_call(a: [u64; 8]) -> Option<([u64; 4], u64)> {
    let owner = (a[0] >> 24) & 0x3F;
    // Qualcomm's secure monitor answers a long SiP call (loading a remote
    // processor's image) with "interrupted" (1) and a session in x6; the
    // caller resumes it with function ID 1. Refusing that left the call
    // half-done in the secure world: the image was reported refused and
    // the next such call hung the phone.
    const QCOM_SCM_RESUME: u64 = 1;
    if owner != 2 && a[0] != QCOM_SCM_RESUME {
        return None;
    }
    // Only where firmware takes SMCs (PSCI over SMC: there is an EL3); on
    // machines without one, SMC is an undefined instruction.
    if !platform::with(|b| matches!(b.poweroff, platform::PowerOff::PsciSmc)) {
        return None;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: a SiP call the driver host asked for; the kernel's own
        // state is not the SiP service's (PSCI and the secure monitor's
        // standard services are refused above).
        Some(unsafe { crate::arch::cpu::smc(a) })
    }
    #[cfg(not(target_arch = "aarch64"))]
    None
}
