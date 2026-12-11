//! PCI (TRUSTED): configuration space access and device enumeration.
//!
//! Configuration space can turn on bus mastering (DMA), move register
//! windows over RAM or route interrupts, so only this module touches it.
//! Services see a read-only list of devices; the windows of a device are
//! handed out as `Regs` capabilities when it is claimed. Bus mastering is
//! never enabled here: DMA waits for IOMMU domains (HW-4).
//!
//! Access goes through ECAM (device tree `pci-host-ecam-generic`, ACPI
//! MCFG) or, on PCs without MCFG, the legacy 0xCF8/0xCFC ports. Firmware
//! on PCs assigns BARs; on QEMU virt (AArch64, RISC-V) nobody does, so
//! BARs left at zero get addresses from the host bridge's 32-bit window.

use crate::platform::{self, PciHost};
use crate::sync::SpinLock;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarKind {
    Mem32,
    Mem64,
    Io,
}

#[derive(Clone, Copy, Debug)]
pub struct Bar {
    /// CPU physical address (MMIO) or port number (I/O); 0 if unassigned.
    pub base: u64,
    pub size: u64,
    pub kind: BarKind,
    pub prefetchable: bool,
}

#[derive(Clone, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    /// class << 16 | subclass << 8 | prog-if
    pub class: u32,
    pub revision: u8,
    pub header_type: u8,
    pub subsystem_vendor: u16,
    pub subsystem_device: u16,
    pub bars: [Option<Bar>; 6],
    /// Interrupt pin (1 = INTA) and the platform interrupt it reaches.
    pub pin: u8,
    pub irq: Option<u32>,
}

impl PciDevice {
    /// "0000:00:03.0"
    pub fn slot_name(&self) -> alloc::string::String {
        alloc::format!("0000:{:02x}:{:02x}.{:x}", self.bus, self.dev, self.func)
    }
}

struct State {
    host: PciHost,
    devices: Vec<PciDevice>,
    /// Next free address in the 32-bit memory window (CPU address).
    next_mem: u64,
}

static STATE: SpinLock<Option<State>> = SpinLock::new(None);

fn ecam_addr(host: &PciHost, bus: u8, dev: u8, func: u8, off: u16) -> Option<usize> {
    let (base, len, b0, b1) = host.ecam?;
    if bus < b0 || bus > b1 || dev > 31 || func > 7 || off > 0xFFC {
        return None;
    }
    let o = ((bus - b0) as u64) << 20 | (dev as u64) << 15 | (func as u64) << 12 | off as u64;
    (o + 4 <= len).then(|| crate::mem::phys_to_virt((base + o) as usize))
}

fn read32(host: &PciHost, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
    let off = off & !3;
    if host.ecam.is_some() {
        match ecam_addr(host, bus, dev, func, off) {
            // SAFETY: inside the ECAM window, which `init` checked is
            // mapped (map_device_window) and which belongs to nobody else.
            Some(a) => unsafe { (a as *const u32).read_volatile() },
            None => 0xFFFF_FFFF,
        }
    } else {
        #[cfg(target_arch = "x86_64")]
        {
            if off > 0xFC || dev > 31 || func > 7 {
                return 0xFFFF_FFFF;
            }
            let a = 0x8000_0000 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | off as u32;
            // SAFETY: the PCI configuration ports belong to this module
            // only; the address/data pair is used with interrupts off.
            let _g = crate::sync::IrqGuard::new();
            unsafe {
                crate::arch::cpu::outl(0xCF8, a);
                crate::arch::cpu::inl(0xCFC)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        0xFFFF_FFFF
    }
}

fn write32(host: &PciHost, bus: u8, dev: u8, func: u8, off: u16, v: u32) {
    let off = off & !3;
    if host.ecam.is_some() {
        if let Some(a) = ecam_addr(host, bus, dev, func, off) {
            // SAFETY: as in read32.
            unsafe { (a as *mut u32).write_volatile(v) };
        }
    } else {
        #[cfg(target_arch = "x86_64")]
        {
            if off > 0xFC || dev > 31 || func > 7 {
                return;
            }
            let a = 0x8000_0000 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | off as u32;
            // SAFETY: as in read32.
            let _g = crate::sync::IrqGuard::new();
            unsafe {
                crate::arch::cpu::outl(0xCF8, a);
                crate::arch::cpu::outl(0xCFC, v);
            }
        }
    }
}

const COMMAND: u16 = 0x04;
const CMD_IO: u32 = 1;
const CMD_MEM: u32 = 2;
const CMD_BUS_MASTER: u32 = 4;

/// Sizes the BARs (decoding off meanwhile) and gives unassigned memory
/// BARs an address from the host's window.
fn probe_bars(st: &mut State, bus: u8, dev: u8, func: u8) -> [Option<Bar>; 6] {
    let host = st.host;
    let mut bars = [None; 6];
    let cmd = read32(&host, bus, dev, func, COMMAND);
    write32(&host, bus, dev, func, COMMAND, cmd & !(CMD_IO | CMD_MEM | CMD_BUS_MASTER));
    let mut i = 0;
    while i < 6 {
        let off = 0x10 + 4 * i as u16;
        let orig = read32(&host, bus, dev, func, off);
        write32(&host, bus, dev, func, off, 0xFFFF_FFFF);
        let mask = read32(&host, bus, dev, func, off);
        write32(&host, bus, dev, func, off, orig);
        if mask == 0 || mask == 0xFFFF_FFFF && orig == 0xFFFF_FFFF {
            i += 1;
            continue;
        }
        if orig & 1 == 1 {
            let size = (!(mask & !3) as u64 + 1) & 0xFFFF;
            bars[i] = Some(Bar { base: (orig & !3) as u64, size, kind: BarKind::Io, prefetchable: false });
            i += 1;
            continue;
        }
        let is64 = (orig >> 1) & 3 == 2;
        let mut size_mask = (mask & !0xF) as u64;
        let mut base = (orig & !0xF) as u64;
        if is64 && i < 5 {
            let hi_off = off + 4;
            let orig_hi = read32(&host, bus, dev, func, hi_off);
            write32(&host, bus, dev, func, hi_off, 0xFFFF_FFFF);
            let mask_hi = read32(&host, bus, dev, func, hi_off);
            write32(&host, bus, dev, func, hi_off, orig_hi);
            size_mask |= (mask_hi as u64) << 32;
            base |= (orig_hi as u64) << 32;
        } else {
            size_mask |= 0xFFFF_FFFF_0000_0000;
        }
        let size = (!size_mask).wrapping_add(1);
        let prefetchable = orig & 8 != 0;
        if base == 0 && size != 0 {
            // Assign from the 32-bit window (also for 64-bit BARs: their
            // high half is zero).
            if let Some((pci, cpu, wsize)) = host.mem32 {
                let at = st.next_mem.next_multiple_of(size.max(16));
                if at + size <= cpu + wsize {
                    let pci_addr = at - cpu + pci;
                    write32(&host, bus, dev, func, off, pci_addr as u32 | (orig & 0xF));
                    if is64 {
                        write32(&host, bus, dev, func, off + 4, (pci_addr >> 32) as u32);
                    }
                    st.next_mem = at + size;
                    base = at;
                }
            }
        } else if let Some((pci, cpu, _)) = host.mem32 {
            base = base - pci + cpu; // bus address -> CPU address
        }
        bars[i] = Some(Bar { base, size, kind: if is64 { BarKind::Mem64 } else { BarKind::Mem32 }, prefetchable });
        i += if is64 { 2 } else { 1 };
    }
    // Decode what has an address; never bus mastering (no IOMMU yet).
    let mut on = cmd & !CMD_BUS_MASTER;
    if bars.iter().flatten().any(|b| b.kind == BarKind::Io && b.base != 0) {
        on |= CMD_IO;
    }
    if bars.iter().flatten().any(|b| b.kind != BarKind::Io && b.base != 0) {
        on |= CMD_MEM;
    }
    write32(&host, bus, dev, func, COMMAND, on);
    bars
}

fn route_irq(host: &PciHost, bus: u8, dev: u8, func: u8, pin: u8, line: u8) -> Option<u32> {
    if pin == 0 || pin > 4 {
        return None;
    }
    if host.nimap == 0 {
        // PCs: the firmware wrote the routed ISA interrupt here.
        return (line != 0 && line != 0xFF).then_some(line as u32);
    }
    let hi = ((bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8) & host.imask.0;
    let p = pin as u32 & host.imask.1;
    host.imap[..host.nimap].iter().find(|e| e.0 == hi && e.1 == p).map(|e| e.2)
}

fn scan_bus(st: &mut State, bus: u8, depth: u32) {
    let host = st.host;
    for dev in 0..32u8 {
        let id = read32(&host, bus, dev, 0, 0);
        if id & 0xFFFF == 0xFFFF {
            continue;
        }
        let multi = (read32(&host, bus, dev, 0, 0x0C) >> 16) & 0x80 != 0;
        for func in 0..if multi { 8u8 } else { 1 } {
            let id = read32(&host, bus, dev, func, 0);
            if id & 0xFFFF == 0xFFFF {
                continue;
            }
            let cls = read32(&host, bus, dev, func, 0x08);
            let hdr = ((read32(&host, bus, dev, func, 0x0C) >> 16) & 0x7F) as u8;
            let (bars, subsys) = if hdr == 0 {
                (probe_bars(st, bus, dev, func), read32(&host, bus, dev, func, 0x2C))
            } else {
                ([None; 6], 0)
            };
            let intr = read32(&host, bus, dev, func, 0x3C);
            let (line, pin) = ((intr & 0xFF) as u8, ((intr >> 8) & 0xFF) as u8);
            let irq = route_irq(&host, bus, dev, func, pin, line);
            st.devices.push(PciDevice {
                bus,
                dev,
                func,
                vendor: id as u16,
                device: (id >> 16) as u16,
                class: cls >> 8,
                revision: cls as u8,
                header_type: hdr,
                subsystem_vendor: subsys as u16,
                subsystem_device: (subsys >> 16) as u16,
                bars,
                pin,
                irq,
            });
            // PCI-to-PCI bridge: scan its secondary bus (firmware-numbered).
            if hdr == 1 && depth < 8 {
                let secondary = ((read32(&host, bus, dev, func, 0x18) >> 8) & 0xFF) as u8;
                if secondary > bus {
                    scan_bus(st, secondary, depth + 1);
                }
            }
        }
    }
}

/// Enumerates the PCI hierarchy once. Returns the number of devices.
pub fn init() -> usize {
    let mut g = STATE.lock();
    if let Some(st) = g.as_ref() {
        return st.devices.len();
    }
    let Some(host) = platform::pci_host() else { return 0 };
    if let Some((base, len, ..)) = host.ecam {
        if !crate::arch::map_device_window(base, len) {
            crate::kprintln!("[sbf] pci: ECAM at {:#x} cannot be mapped", base);
            return 0;
        }
    }
    let mut st = State { host, devices: Vec::new(), next_mem: host.mem32.map(|m| m.1).unwrap_or(0) };
    let first = host.ecam.map(|e| e.2).unwrap_or(0);
    scan_bus(&mut st, first, 0);
    let n = st.devices.len();
    *g = Some(st);
    n
}

/// Every PCI function found.
pub fn devices() -> Vec<PciDevice> {
    init();
    STATE.lock().as_ref().map(|s| s.devices.clone()).unwrap_or_default()
}

/// The first 256 bytes of a function's configuration space (read-only
/// view, as /sys/bus/pci/devices/*/config gives unprivileged readers).
pub fn config(bus: u8, dev: u8, func: u8) -> Option<[u8; 256]> {
    let g = STATE.lock();
    let st = g.as_ref()?;
    st.devices.iter().find(|d| d.bus == bus && d.dev == dev && d.func == func)?;
    let mut out = [0u8; 256];
    for off in (0..256).step_by(4) {
        out[off..off + 4].copy_from_slice(&read32(&st.host, bus, dev, func, off as u16).to_le_bytes());
    }
    Some(out)
}

// ---------------------------------------------------------------- claims

/// Functions claimed by a driver (one owner each).
static CLAIMED: SpinLock<Vec<(u8, u8, u8)>> = SpinLock::new(Vec::new());

/// INTx forwarding: interrupts that fired per line, and who waits.
static FIRED: SpinLock<Vec<(u32, u64)>> = SpinLock::new(Vec::new());
pub static INTX_EVENTS: crate::task::WaitQueue = crate::task::WaitQueue::new();

fn intx_handler(irq: u32) {
    // Level-triggered and possibly still asserted: keep the line masked
    // until the driver has handled it and unmasks (`PciClaim::unmask`).
    crate::irq::mask_line(irq);
    if let Some(e) = FIRED.lock().iter_mut().find(|e| e.0 == irq) {
        e.1 += 1;
    }
    INTX_EVENTS.wake_all();
}

/// Exclusive use of one PCI function by a driver (native, or a foreign
/// driver component through the personality's VFIO interface).
///
/// What the owner can do is limited to the device itself:
/// * register windows: its own BARs, mapped uncached and never executable;
///   BARs cannot be moved (the BAR registers are emulated: sizing works,
///   new addresses are ignored);
/// * configuration space: reads anywhere; writes to the command register
///   (I/O and memory decode, INTx disable; never bus mastering, as there
///   is no IOMMU domain yet) and to device-specific registers, except the
///   MSI and MSI-X capabilities (an MSI is a DMA write) and extended space;
/// * its INTx line, delivered as a count of interrupts.
pub struct PciClaim {
    info: PciDevice,
    /// Emulated BAR registers: true while the owner is sizing that BAR.
    sizing: SpinLock<[bool; 7]>,
    /// Config ranges the owner may not write (MSI, MSI-X capabilities).
    blocked: Vec<(u16, u16)>,
    irq: Option<crate::irq::IrqLine>,
}

/// Claims the function at bus/dev/func, with its interrupt line.
pub fn claim(bus: u8, dev: u8, func: u8) -> Option<PciClaim> {
    let info = devices().into_iter().find(|d| d.bus == bus && d.dev == dev && d.func == func)?;
    {
        let mut c = CLAIMED.lock();
        if c.contains(&(bus, dev, func)) {
            return None;
        }
        c.push((bus, dev, func));
    }
    let host = STATE.lock().as_ref().map(|s| s.host)?;
    // MSI (5) and MSI-X (0x11) capability structures stay read-only.
    let mut blocked = Vec::new();
    if read32(&host, bus, dev, func, 0x04) >> 16 & 0x10 != 0 {
        let mut ptr = (read32(&host, bus, dev, func, 0x34) & 0xFC) as u16;
        let mut n = 0;
        while ptr >= 0x40 && n < 48 {
            let h = read32(&host, bus, dev, func, ptr);
            let id = h & 0xFF;
            if id == 0x05 {
                blocked.push((ptr, ptr + 24));
            } else if id == 0x11 {
                blocked.push((ptr, ptr + 12));
            }
            ptr = ((h >> 8) & 0xFC) as u16;
            n += 1;
        }
    }
    // A previous owner's release left INTx disabled at the device: a new
    // owner starts with it enabled (and still no bus mastering).
    let cmd = read32(&host, bus, dev, func, 0x04);
    write32(&host, bus, dev, func, 0x04, cmd & 0xFFFF & !(0x0400 | CMD_BUS_MASTER));
    let irq = info.irq.and_then(crate::irq::IrqLine::claim);
    if let Some(l) = &irq {
        FIRED.lock().push((l.number(), 0));
        l.set_handler_irq(intx_handler);
        l.mask();
    }
    Some(PciClaim { info, sizing: SpinLock::new([false; 7]), blocked, irq })
}

impl PciClaim {
    pub fn info(&self) -> &PciDevice {
        &self.info
    }

    fn host(&self) -> Option<PciHost> {
        STATE.lock().as_ref().map(|s| s.host)
    }

    /// Reads `size` (1, 2, 4) bytes of configuration space.
    pub fn config_read(&self, off: u16, size: u8) -> u32 {
        let Some(host) = self.host() else { return !0 };
        let d = &self.info;
        let word_off = off & !3;
        let mut word = read32(&host, d.bus, d.dev, d.func, word_off);
        // Emulated BARs: report the size mask while the owner sizes one.
        let bar = match word_off {
            0x10..=0x27 => Some(((word_off - 0x10) / 4) as usize),
            0x30 => Some(6),
            _ => None,
        };
        if let Some(i) = bar {
            if self.sizing.lock()[i] {
                word = self.size_mask(i, word);
            }
        }
        let shift = (off & 3) * 8;
        let mask = match size {
            1 => 0xFF,
            2 => 0xFFFF,
            _ => 0xFFFF_FFFF,
        };
        (word >> shift) & mask
    }

    fn size_mask(&self, i: usize, current: u32) -> u32 {
        if i == 6 {
            return 0; // no expansion ROM exposed
        }
        // The high half of a 64-bit BAR sits in the next register.
        if i > 0 {
            if let Some(b) = self.info.bars[i - 1].filter(|b| b.kind == BarKind::Mem64) {
                return (!(b.size - 1) >> 32) as u32;
            }
        }
        match self.info.bars[i] {
            Some(b) if b.kind == BarKind::Io => (!(b.size as u32 - 1)) | 1,
            Some(b) => (!(b.size - 1) as u32 & !0xF) | (current & 0xF),
            None => 0,
        }
    }

    /// Writes configuration space, within the limits above.
    pub fn config_write(&self, off: u16, size: u8, val: u32) {
        let Some(host) = self.host() else { return };
        let d = &self.info;
        let (word_off, shift) = (off & !3, (off & 3) * 8);
        let mask: u32 = match size {
            1 => 0xFF,
            2 => 0xFFFF,
            4 => 0xFFFF_FFFF,
            _ => return,
        } << shift;
        let merge = |old: u32| (old & !mask) | ((val << shift) & mask);
        match word_off {
            0x04 => {
                // command: I/O (0), memory (1), INTx disable (10); status
                // bits are write-1-to-clear and harmless.
                let old = read32(&host, d.bus, d.dev, d.func, 0x04);
                let new = merge(old);
                let allowed = 0x0001 | 0x0002 | 0x0400;
                let cmd = (old & 0xFFFF & !allowed) | (new & allowed);
                write32(&host, d.bus, d.dev, d.func, 0x04, cmd & !CMD_BUS_MASTER | (new & 0xFFFF_0000 & mask));
            }
            0x10..=0x27 | 0x30 => {
                let i = if word_off == 0x30 { 6 } else { ((word_off - 0x10) / 4) as usize };
                // Writing all ones starts sizing; anything else (a new
                // address) ends it and is ignored: windows never move.
                self.sizing.lock()[i] = size == 4 && val == 0xFFFF_FFFF || size == 4 && val == 0xFFFF_F800 && i == 6;
            }
            0x0C | 0x3C => {
                // cache line size, latency timer; interrupt line (a note)
                let old = read32(&host, d.bus, d.dev, d.func, word_off);
                write32(&host, d.bus, d.dev, d.func, word_off, merge(old));
            }
            0x40..=0xFF => {
                if self.blocked.iter().any(|&(a, b)| word_off < b && word_off + 4 > a) {
                    return;
                }
                let old = read32(&host, d.bus, d.dev, d.func, word_off);
                write32(&host, d.bus, d.dev, d.func, word_off, merge(old));
            }
            _ => {} // header fields, extended space: read-only
        }
    }

    /// The CPU physical range `[offset, offset + len)` of memory BAR `bar`,
    /// if it lies inside the BAR and outside RAM.
    pub(crate) fn bar_window(&self, bar: usize, offset: usize, len: usize) -> Option<u64> {
        let b = self.info.bars.get(bar).copied().flatten()?;
        if b.kind == BarKind::Io || b.base == 0 || offset.checked_add(len)? as u64 > b.size {
            return None;
        }
        let start = b.base + offset as u64;
        let end = start + len as u64;
        let overlaps_ram = platform::with_memory_map(|m| {
            m.iter().any(|r| r.kind == platform::MemKind::Usable && start < r.base + r.len && r.base < end)
        });
        (!overlaps_ram).then_some(start)
    }

    /// A register window for BAR `bar` (kernel-side access: pread/pwrite).
    pub fn bar_regs(&self, bar: usize) -> Option<crate::io::Regs> {
        let b = self.info.bars.get(bar).copied().flatten()?;
        if b.base == 0 {
            return None;
        }
        let space = match b.kind {
            BarKind::Io => platform::RegSpace::Port { base: b.base as u16, len: b.size as u16 },
            _ => {
                self.bar_window(bar, 0, b.size as usize)?;
                if !crate::arch::map_device_window(b.base, b.size) {
                    return None;
                }
                platform::RegSpace::Mmio { base: b.base, len: b.size }
            }
        };
        crate::io::Regs::new(space)
    }

    /// Interrupts that fired and were not yet taken.
    pub fn pending_interrupts(&self) -> u64 {
        let Some(l) = &self.irq else { return 0 };
        FIRED.lock().iter().find(|e| e.0 == l.number()).map(|e| e.1).unwrap_or(0)
    }

    /// Interrupts that fired since the last call (0 if none).
    pub fn take_interrupts(&self) -> u64 {
        let Some(l) = &self.irq else { return 0 };
        FIRED.lock().iter_mut().find(|e| e.0 == l.number()).map(|e| core::mem::take(&mut e.1)).unwrap_or(0)
    }

    pub fn has_irq(&self) -> bool {
        self.irq.is_some()
    }

    /// Re-enables the line after the driver handled an interrupt.
    pub fn unmask(&self) {
        if let Some(l) = &self.irq {
            l.unmask();
        }
    }

    pub fn mask(&self) {
        if let Some(l) = &self.irq {
            l.mask();
        }
    }
}

impl Drop for PciClaim {
    fn drop(&mut self) {
        let d = &self.info;
        if let Some(host) = self.host() {
            // Quiesce: interrupts off at the device (INTx disable), no DMA.
            let cmd = read32(&host, d.bus, d.dev, d.func, 0x04);
            write32(&host, d.bus, d.dev, d.func, 0x04, (cmd & 0xFFFF & !CMD_BUS_MASTER) | 0x0400);
        }
        if let Some(l) = &self.irq {
            FIRED.lock().retain(|e| e.0 != l.number());
        }
        CLAIMED.lock().retain(|c| *c != (d.bus, d.dev, d.func));
    }
}
