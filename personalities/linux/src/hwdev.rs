//! /dev/sunbeam-hw: the board's device-tree hardware for driver hosts.
//!
//! A driver host (Linux's drivers as a library) gets from it, with the
//! kernel deciding what may be handed out (sbf::hw):
//!
//! * the device tree (read): the board description its drivers bind to;
//! * register windows (SBHW_MAP, then mmap at the window's physical
//!   address): device registers and no-map carve-outs, never RAM;
//! * interrupts (SBHW_IRQ): an eventfd per line, which fires once per
//!   interrupt with the line masked until SBHW_IRQ_MASK unmasks it;
//! * DMA memory (SBHW_DMA, then mmap at its physical address): contiguous
//!   RAM with known physical addresses, cached or uncached;
//! * firmware calls (SBHW_SMC): SMCCC calls to the SoC vendor's service.
//!
//! Everything claimed is released when the file is closed (or the driver
//! host dies). The node exists when the kernel is booted with `hw=1`.

use crate::eventfd::EventFd;
use crate::fd::{Mapping, Special};
use crate::process::Thread;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use sbf::hw::{IrqClaim, MmioClaim};
use sbf::sync::SpinLock;
use sunbeam_kernel::vfs::{self, errno::*, Dev, Inode};

pub const MINOR: u16 = 250;
const SBHW_MAP: usize = 0xC018_5301; // _IOWR('S', 1, {u64 pa, len, mmap offset})
const SBHW_IRQ: usize = 0x4008_5302; // _IOW('S', 2, {u32 intid, i32 eventfd})
const SBHW_IRQ_MASK: usize = 0x4008_5303; // _IOW('S', 3, {u32 intid, u32 op}): 0 unmask, 1 mask, 2 level, 3 edge
const SBHW_IRQ_FREE: usize = 0x4004_5304; // _IOW('S', 4, u32 intid)
const SBHW_DMA: usize = 0xC018_5305; // _IOWR('S', 5, {u64 size, u32 flags, u32 _, u64 pa})
const SBHW_SMC: usize = 0xC060_5306; // _IOWR('S', 6, {u64 in[8], u64 out[4]})
const DMA_UNCACHED: u32 = 1;
const DMA_MMAP_UNCACHED: u64 = 1 << 62;

pub fn enabled() -> bool {
    sbf::platform::cmdline_has("hw=1")
}

pub fn populate() {
    if enabled() && sbf::hw::device_tree().is_some() {
        if let Ok(dev) = vfs::lookup("/dev", true) {
            let _ = dev.link("sunbeam-hw", Inode::new_dev(Dev::Char(crate::devices::MISC_MAJOR, MINOR)));
        }
    }
}

struct Irq {
    claim: Arc<IrqClaim>,
    _efd: Arc<EventFd>,
}

struct Hw {
    windows: SpinLock<Vec<Arc<MmioClaim>>>,
    dma: SpinLock<Vec<Arc<sbf::hw::DmaBuf>>>,
    irqs: SpinLock<Vec<Irq>>,
    pos: SpinLock<usize>,
}

pub fn open() -> Result<Arc<dyn Special>, Errno> {
    if !enabled() {
        return Err(ENXIO);
    }
    Ok(Arc::new(Hw {
        windows: SpinLock::new(Vec::new()),
        dma: SpinLock::new(Vec::new()),
        irqs: SpinLock::new(Vec::new()),
        pos: SpinLock::new(0),
    }))
}

impl Drop for Hw {
    fn drop(&mut self) {
        self.irqs.lock().clear();
        sbf::hw::EVENTS.wake_all();
    }
}

/// Moves interrupts from the claim into the eventfd until either goes.
fn forward(claim: Weak<IrqClaim>, efd: Weak<EventFd>) {
    loop {
        sbf::hw::EVENTS.wait_until(|| {
            claim.strong_count() == 0 || efd.strong_count() == 0 || claim.upgrade().is_some_and(|c| c.pending() > 0)
        });
        let (Some(c), Some(e)) = (claim.upgrade(), efd.upgrade()) else { return };
        let n = c.take();
        if n > 0 {
            e.signal(n);
        }
    }
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]))
}

impl Special for Hw {
    fn read(&self, _t: &Thread, buf: &mut [u8], _nonblock: bool) -> Result<usize, Errno> {
        let dt = sbf::hw::device_tree().ok_or(ENXIO)?;
        let mut pos = self.pos.lock();
        let n = buf.len().min(dt.len().saturating_sub(*pos));
        buf[..n].copy_from_slice(&dt[*pos..*pos + n]);
        *pos += n;
        Ok(n)
    }

    fn pread(&self, buf: &mut [u8], off: u64) -> Result<usize, Errno> {
        let dt = sbf::hw::device_tree().ok_or(ENXIO)?;
        let off = (off as usize).min(dt.len());
        let n = buf.len().min(dt.len() - off);
        buf[..n].copy_from_slice(&dt[off..off + n]);
        Ok(n)
    }

    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> Result<isize, Errno> {
        match req {
            SBHW_MAP => {
                let a = t.read_mem(arg, 24)?;
                let (pa, len) = (u64_at(&a, 0), u64_at(&a, 8));
                let w = sbf::hw::claim_mmio(pa, len).map_err(|e| match e {
                    sbf::hw::HwError::Busy => EBUSY,
                    sbf::hw::HwError::Kernel => EPERM,
                    sbf::hw::HwError::Range => EINVAL,
                })?;
                let (base, _) = w.range();
                self.windows.lock().push(w);
                t.write_mem(arg + 16, &base.to_le_bytes())?;
                Ok(0)
            }
            SBHW_IRQ => {
                let a = t.read_mem(arg, 8)?;
                let (intid, fd) = (u32_at(&a, 0), u32_at(&a, 4) as i32);
                let file = t.fds.get(fd as usize)?;
                let crate::fd::Kind::Special(s) = &file.kind else { return Err(EINVAL) };
                let efd = crate::eventfd::as_eventfd(s).ok_or(EINVAL)?;
                if self.irqs.lock().iter().any(|i| i.claim.number() == intid) {
                    return Err(EBUSY);
                }
                let claim = Arc::new(sbf::hw::claim_irq(intid).ok_or(EBUSY)?);
                let (c, e) = (Arc::downgrade(&claim), Arc::downgrade(&efd));
                sbf::task::spawn("hw-irq", move || forward(c, e)).map_err(|_| ENOMEM)?;
                self.irqs.lock().push(Irq { claim, _efd: efd });
                Ok(0)
            }
            SBHW_IRQ_MASK => {
                let a = t.read_mem(arg, 8)?;
                let (intid, masked) = (u32_at(&a, 0), u32_at(&a, 4));
                let irqs = self.irqs.lock();
                let i = irqs.iter().find(|i| i.claim.number() == intid).ok_or(EINVAL)?;
                match masked {
                    0 => i.claim.unmask(),
                    1 => i.claim.mask(),
                    2 | 3 => i.claim.set_edge(masked == 3),
                    _ => return Err(EINVAL),
                }
                Ok(0)
            }
            SBHW_DMA => {
                let a = t.read_mem(arg, 24)?;
                let (size, flags) = (u64_at(&a, 0), u32_at(&a, 8));
                #[cfg(target_arch = "aarch64")]
                let t0 = sbf::time::ticks();
                #[cfg(target_arch = "aarch64")]
                sbf::console::log_bytes(alloc::format!("[hw] DMA memory: {} KiB{}...\n", size >> 10, if flags & DMA_UNCACHED != 0 { " uncached" } else { "" }).as_bytes());
                let b = sbf::hw::alloc_dma(size as usize, flags & DMA_UNCACHED != 0).ok_or(ENOMEM)?;
                #[cfg(target_arch = "aarch64")]
                sbf::console::log_bytes(alloc::format!("[hw] ... at {:#x} ({} ticks)\n", b.phys(), sbf::time::ticks() - t0).as_bytes());
                t.write_mem(arg + 16, &b.phys().to_le_bytes())?;
                self.dma.lock().push(b);
                Ok(0)
            }
            // firmware calls exist only on aarch64 (SMCCC)
            #[cfg(target_arch = "aarch64")]
            SBHW_SMC => {
                let a = t.read_mem(arg, 64)?;
                let args: [u64; 8] = core::array::from_fn(|i| u64_at(&a, 8 * i));
                let (r, r6) = sbf::hw::firmware_call(args).ok_or(EPERM)?;
                let out: Vec<u8> = r.iter().flat_map(|v| v.to_le_bytes()).collect();
                t.write_mem(arg + 48, &r6.to_le_bytes())?;
                t.write_mem(arg + 64, &out)?;
                Ok(0)
            }
            SBHW_IRQ_FREE => {
                let intid = u32_at(&t.read_mem(arg, 4)?, 0);
                self.irqs.lock().retain(|i| i.claim.number() != intid);
                sbf::hw::EVENTS.wake_all();
                Ok(0)
            }
            _ => Err(ENOTTY),
        }
    }

    /// mmap at a claimed window's physical address (or inside it).
    fn mmap(&self, off: u64, len: usize) -> Result<Mapping, Errno> {
        let force_uncached = off & DMA_MMAP_UNCACHED != 0;
        let off = off & !DMA_MMAP_UNCACHED;
        if let Some(b) = self.dma.lock().iter().find(|b| off >= b.phys() && off + len as u64 <= b.phys() + b.len() as u64) {
            return Ok(Mapping::Dma { buf: b.clone(), offset: (off - b.phys()) as usize, uncached: b.uncached() || force_uncached });
        }
        let ws = self.windows.lock();
        let w = ws
            .iter()
            .find(|w| {
                let (b, l) = w.range();
                off >= b && off + len as u64 <= b + l
            })
            .ok_or(EINVAL)?;
        Ok(Mapping::Mmio { claim: w.clone(), offset: (off - w.range().0) as usize })
    }
}
