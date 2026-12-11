//! VFIO: Linux's interface for giving a PCI device to a user process.
//!
//! This is how foreign drivers get hardware (spec section 6): the driver
//! host (Linux's own drivers running in a process, through LKL's VFIO
//! PCI backend) or any other VFIO user (DPDK, a test program) opens
//! /dev/vfio/<group>, takes the device and then
//! * reads and writes configuration space (pread/pwrite, filtered by
//!   `sbf::pci::PciClaim`: no bus mastering, BARs cannot move, MSI
//!   capabilities read-only),
//! * maps memory BARs (mmap: uncached, never executable),
//! * gets INTx as an eventfd (masked until it unmasks, as with VFIO's
//!   automasked INTx).
//!
//! Which devices may be given away is the machine owner's choice: the
//! `vfio=` boot argument lists PCI slots (`vfio=0000:00:03.0,...`); each
//! becomes IOMMU group N in listing order. There are no IOMMU domains yet,
//! so DMA mappings are accepted but the device can never master the bus:
//! drivers that need DMA see their device fail, safely (HW-4).
//!
//! When the process dies, its descriptors and mappings go away, the
//! claim is dropped (the device is quiesced: INTx off, no DMA) and the
//! device can be handed out again: a crashed driver host is restarted by
//! running it again (DRV-2).

use crate::eventfd::EventFd;
use crate::fd::{Mapping, OpenFile, Special};
use crate::process::Thread;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use sbf::pci::{BarKind, PciClaim};
use sbf::sync::SpinLock;
use sunbeam_kernel::vfs::{self, errno::*, Dev, Inode};

const VFIO_GET_API_VERSION: usize = 0x3B64;
const VFIO_CHECK_EXTENSION: usize = 0x3B65;
const VFIO_SET_IOMMU: usize = 0x3B66;
const VFIO_GROUP_GET_STATUS: usize = 0x3B67;
const VFIO_GROUP_SET_CONTAINER: usize = 0x3B68;
const VFIO_GROUP_UNSET_CONTAINER: usize = 0x3B69;
const VFIO_GROUP_GET_DEVICE_FD: usize = 0x3B6A;
const VFIO_DEVICE_GET_INFO: usize = 0x3B6B;
const VFIO_DEVICE_GET_REGION_INFO: usize = 0x3B6C;
const VFIO_DEVICE_GET_IRQ_INFO: usize = 0x3B6D;
const VFIO_DEVICE_SET_IRQS: usize = 0x3B6E;
const VFIO_DEVICE_RESET: usize = 0x3B6F;
const VFIO_IOMMU_GET_INFO: usize = 0x3B70;
const VFIO_IOMMU_MAP_DMA: usize = 0x3B71;
const VFIO_IOMMU_UNMAP_DMA: usize = 0x3B72;

const VFIO_TYPE1_IOMMU: usize = 1;
const VFIO_TYPE1V2_IOMMU: usize = 3;

const CONFIG_REGION: usize = 7;
const NUM_REGIONS: u32 = 9;
const NUM_IRQS: u32 = 5;
const INTX_INDEX: u32 = 0;
const REGION_SHIFT: u32 = 40;

/// The slots the boot arguments give away, in group order.
fn granted() -> Vec<(u8, u8, u8)> {
    let mut out = Vec::new();
    sbf::platform::with_cmdline(|c| {
        for arg in c.split(' ') {
            let Some(list) = arg.strip_prefix("vfio=") else { continue };
            for slot in list.split(',') {
                // DDDD:BB:DD.F
                let p: Vec<&str> = slot.split([':', '.']).collect();
                if p.len() == 4 {
                    let h = |s: &str| u8::from_str_radix(s, 16).ok();
                    if let (Some(b), Some(d), Some(f)) = (h(p[1]), h(p[2]), h(p[3])) {
                        out.push((b, d, f));
                    }
                }
            }
        }
    });
    out
}

/// IOMMU group of a PCI slot, if it was given away.
pub fn group_of(bus: u8, dev: u8, func: u8) -> Option<usize> {
    granted().iter().position(|&s| s == (bus, dev, func))
}

/// /dev/vfio/vfio and one node per group.
pub fn populate() {
    let groups = granted();
    let Ok(dir) = vfs::mkdir_p("/dev/vfio") else { return };
    let _ = dir.link("vfio", Inode::new_dev(Dev::Char(crate::devices::MISC_MAJOR, crate::devices::VFIO_MINOR)));
    for (i, _) in groups.iter().enumerate() {
        let _ = dir.link(&alloc::format!("{}", i), Inode::new_dev(Dev::Char(crate::devices::VFIO_GROUP_MAJOR, i as u16)));
    }
}

fn get_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

// ---------------------------------------------------------------- container

struct Container {
    iommu: SpinLock<Option<usize>>,
}

pub fn open_container() -> Arc<dyn Special> {
    Arc::new(Container { iommu: SpinLock::new(None) })
}

impl Special for Container {
    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> Result<isize, Errno> {
        match req {
            VFIO_GET_API_VERSION => Ok(0),
            VFIO_CHECK_EXTENSION => Ok(matches!(arg, VFIO_TYPE1_IOMMU | VFIO_TYPE1V2_IOMMU) as isize),
            VFIO_SET_IOMMU => {
                if !matches!(arg, VFIO_TYPE1_IOMMU | VFIO_TYPE1V2_IOMMU) {
                    return Err(EINVAL);
                }
                *self.iommu.lock() = Some(arg);
                Ok(0)
            }
            VFIO_IOMMU_GET_INFO => {
                // argsz, flags = PGSIZES, iova_pgsizes = 4 KiB
                let mut b = [0u8; 24];
                b[..4].copy_from_slice(&24u32.to_le_bytes());
                b[4..8].copy_from_slice(&1u32.to_le_bytes());
                b[8..16].copy_from_slice(&4096u64.to_le_bytes());
                t.write_mem(arg + 4, &b[4..16]).map(|_| 0)
            }
            // Accepted, but without an IOMMU the device cannot master the
            // bus, so no mapping is ever used for DMA.
            VFIO_IOMMU_MAP_DMA | VFIO_IOMMU_UNMAP_DMA => Ok(0),
            _ => Err(ENOTTY),
        }
    }
}

// ---------------------------------------------------------------- groups

struct Group {
    index: usize,
    slot: (u8, u8, u8),
    has_container: SpinLock<bool>,
}

pub fn open_group(index: usize) -> Result<Arc<dyn Special>, Errno> {
    let slot = *granted().get(index).ok_or(ENXIO)?;
    Ok(Arc::new(Group { index, slot, has_container: SpinLock::new(false) }))
}

impl Special for Group {
    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> Result<isize, Errno> {
        match req {
            VFIO_GROUP_GET_STATUS => {
                let flags = 1 | if *self.has_container.lock() { 2 } else { 0 }; // VIABLE, CONTAINER_SET
                t.write_u32(arg + 4, flags).map(|_| 0)
            }
            VFIO_GROUP_SET_CONTAINER => {
                *self.has_container.lock() = true;
                Ok(0)
            }
            VFIO_GROUP_UNSET_CONTAINER => {
                *self.has_container.lock() = false;
                Ok(0)
            }
            VFIO_GROUP_GET_DEVICE_FD => {
                let name = t.read_cstr(arg, 64)?;
                let (b, d, f) = self.slot;
                if name != alloc::format!("0000:{:02x}:{:02x}.{:x}", b, d, f) {
                    return Err(ENODEV);
                }
                if !*self.has_container.lock() {
                    return Err(EINVAL);
                }
                let claim = Arc::new(sbf::pci::claim(b, d, f).ok_or(EBUSY)?);
                let dev = Arc::new(Device { claim, intx: SpinLock::new(None) });
                let file = OpenFile::special(dev, crate::fd::O_RDWR, alloc::format!("vfio-device:{}", self.index));
                t.fds.alloc(file, 0, true).map(|fd| fd as isize)
            }
            _ => Err(ENOTTY),
        }
    }
}

// ---------------------------------------------------------------- devices

struct Device {
    claim: Arc<PciClaim>,
    /// INTx trigger: its eventfd, fed by a forwarding task.
    intx: SpinLock<Option<Arc<EventFd>>>,
}

impl Drop for Device {
    fn drop(&mut self) {
        // Let the forwarding task see that the device is gone.
        sbf::pci::INTX_EVENTS.wake_all();
    }
}

/// Moves interrupts from the claim into the eventfd until either goes.
fn forward_intx(claim: Weak<PciClaim>, efd: Weak<EventFd>) {
    loop {
        sbf::pci::INTX_EVENTS.wait_until(|| {
            claim.strong_count() == 0 || efd.strong_count() == 0 || claim.upgrade().is_some_and(|c| c.pending_interrupts() > 0)
        });
        let (Some(c), Some(e)) = (claim.upgrade(), efd.upgrade()) else { return };
        let n = c.take_interrupts();
        if n > 0 {
            e.signal(n);
        }
    }
}

impl Device {
    fn region(&self, off: u64) -> (usize, u64) {
        ((off >> REGION_SHIFT) as usize, off & ((1 << REGION_SHIFT) - 1))
    }

    fn access(&self, buf: &mut [u8], off: u64, write: bool) -> Result<usize, Errno> {
        let (index, at) = self.region(off);
        let size = buf.len();
        if index == CONFIG_REGION {
            if at >= 256 || !matches!(size, 1 | 2 | 4) || at % size as u64 != 0 {
                return Err(EINVAL);
            }
            if write {
                let mut v = [0u8; 4];
                v[..size].copy_from_slice(buf);
                self.claim.config_write(at as u16, size as u8, u32::from_le_bytes(v));
            } else {
                let v = self.claim.config_read(at as u16, size as u8);
                buf.copy_from_slice(&v.to_le_bytes()[..size]);
            }
            return Ok(size);
        }
        if index >= 6 {
            return Err(EINVAL);
        }
        let regs = self.claim.bar_regs(index).ok_or(EINVAL)?;
        let at = at as usize;
        // Regs asserts its bounds and alignment: check both here, so a bad
        // offset is an error for the caller, never a kernel panic.
        if at.checked_add(size).is_none_or(|e| e > regs.len()) || !matches!(size, 1 | 2 | 4 | 8) || at % size.min(4) != 0 {
            return Err(EINVAL);
        }
        match (size, write) {
            (1, false) => buf[0] = regs.read8(at),
            (1, true) => regs.write8(at, buf[0]),
            (2, false) => buf.copy_from_slice(&regs.read16(at).to_le_bytes()),
            (2, true) => regs.write16(at, u16::from_le_bytes([buf[0], buf[1]])),
            (4, false) if !regs.is_port_io() => buf.copy_from_slice(&regs.read32(at).to_le_bytes()),
            (4, true) if !regs.is_port_io() => regs.write32(at, u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
            _ => {
                // other widths: byte by byte (registers that tolerate it)
                for (i, b) in buf.iter_mut().enumerate() {
                    if write {
                        regs.write8(at + i, *b);
                    } else {
                        *b = regs.read8(at + i);
                    }
                }
            }
        }
        Ok(size)
    }
}

impl Special for Device {
    fn pread(&self, buf: &mut [u8], off: u64) -> Result<usize, Errno> {
        self.access(buf, off, false)
    }

    fn pwrite(&self, data: &[u8], off: u64) -> Result<usize, Errno> {
        let mut b = data.to_vec();
        self.access(&mut b, off, true)
    }

    fn mmap(&self, off: u64, len: usize) -> Result<Mapping, Errno> {
        let (index, at) = self.region(off);
        let bar = self.claim.info().bars.get(index).copied().flatten().ok_or(EINVAL)?;
        if bar.kind == BarKind::Io || at as usize + len > bar.size as usize {
            return Err(EINVAL);
        }
        Ok(Mapping::Device { claim: self.claim.clone(), bar: index, offset: at as usize })
    }

    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> Result<isize, Errno> {
        match req {
            VFIO_DEVICE_GET_INFO => {
                // argsz, flags (PCI | RESET), num_regions, num_irqs
                let mut b = Vec::new();
                for v in [24u32, 0b11, NUM_REGIONS, NUM_IRQS] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
                t.write_mem(arg, &b).map(|_| 0)
            }
            VFIO_DEVICE_GET_REGION_INFO => {
                let hdr = t.read_mem(arg, 12)?;
                let index = get_u32(&hdr, 8) as usize;
                let (flags, size): (u32, u64) = match index {
                    0..=5 => match self.claim.info().bars[index] {
                        // mmap only whole pages (as Linux's vfio-pci):
                        // smaller BARs go through pread/pwrite.
                        Some(b) if b.base != 0 => {
                            let mappable = b.kind != BarKind::Io && b.size % 4096 == 0 && b.base % 4096 == 0;
                            (if mappable { 7 } else { 3 }, b.size)
                        }
                        _ => (0, 0),
                    },
                    CONFIG_REGION => (3, 256),
                    6 | 8 => (0, 0),
                    _ => return Err(EINVAL),
                };
                let mut b = Vec::new();
                b.extend_from_slice(&32u32.to_le_bytes());
                b.extend_from_slice(&flags.to_le_bytes());
                b.extend_from_slice(&(index as u32).to_le_bytes());
                b.extend_from_slice(&0u32.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                b.extend_from_slice(&((index as u64) << REGION_SHIFT).to_le_bytes());
                t.write_mem(arg, &b).map(|_| 0)
            }
            VFIO_DEVICE_GET_IRQ_INFO => {
                let hdr = t.read_mem(arg, 12)?;
                let index = get_u32(&hdr, 8);
                // INTx: EVENTFD | MASKABLE | AUTOMASKED; no MSI yet (an MSI
                // is a DMA write, which needs an IOMMU domain).
                let (flags, count) = if index == INTX_INDEX && self.claim.has_irq() { (7u32, 1u32) } else { (0, 0) };
                let mut b = Vec::new();
                for v in [16u32, flags, index, count] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
                t.write_mem(arg, &b).map(|_| 0)
            }
            VFIO_DEVICE_SET_IRQS => {
                let hdr = t.read_mem(arg, 20)?;
                let (flags, index, start, count) = (get_u32(&hdr, 4), get_u32(&hdr, 8), get_u32(&hdr, 12), get_u32(&hdr, 16));
                if index != INTX_INDEX || !self.claim.has_irq() {
                    return Err(EINVAL);
                }
                const DATA_NONE: u32 = 1;
                const DATA_EVENTFD: u32 = 4;
                const ACTION_MASK: u32 = 8;
                const ACTION_UNMASK: u32 = 16;
                const ACTION_TRIGGER: u32 = 32;
                if flags & ACTION_MASK != 0 {
                    self.claim.mask();
                } else if flags & ACTION_UNMASK != 0 {
                    self.claim.unmask();
                } else if flags & ACTION_TRIGGER != 0 {
                    if flags & DATA_NONE != 0 && count == 0 {
                        // disable
                        self.claim.mask();
                        *self.intx.lock() = None;
                        sbf::pci::INTX_EVENTS.wake_all();
                    } else if flags & DATA_EVENTFD != 0 && start == 0 && count == 1 {
                        let fd = t.read_mem(arg + 20, 4)?;
                        let fd = i32::from_le_bytes([fd[0], fd[1], fd[2], fd[3]]);
                        if fd < 0 {
                            *self.intx.lock() = None;
                            self.claim.mask();
                            sbf::pci::INTX_EVENTS.wake_all();
                            return Ok(0);
                        }
                        let f = t.fds.get(fd as usize)?;
                        let crate::fd::Kind::Special(s) = &f.kind else { return Err(EINVAL) };
                        let efd = crate::eventfd::as_eventfd(s).ok_or(EINVAL)?;
                        *self.intx.lock() = Some(efd.clone());
                        let (c, e) = (Arc::downgrade(&self.claim), Arc::downgrade(&efd));
                        sbf::task::spawn("vfio-intx", move || forward_intx(c, e)).map_err(|_| ENOMEM)?;
                        self.claim.unmask();
                    } else {
                        return Err(EINVAL);
                    }
                }
                Ok(0)
            }
            VFIO_DEVICE_RESET => Ok(0),
            _ => Err(ENOTTY),
        }
    }
}

/// /sys/bus/pci/devices/<slot>/iommu_group for given-away devices.
pub fn iommu_group_link(bus: u8, dev: u8, func: u8) -> Option<String> {
    group_of(bus, dev, func).map(|g| alloc::format!("../../../kernel/iommu_groups/{}", g))
}
