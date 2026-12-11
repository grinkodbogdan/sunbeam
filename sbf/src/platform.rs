//! Unified platform description (HW-1).
//!
//! Built once at boot from whatever the firmware provided (Multiboot on
//! x86 PCs, a device tree on RISC-V and ARM, a static board file on MCUs).
//! Nothing above SBF sees the original format.

use crate::io::{ClaimError, Regs};
use crate::irq::IrqLine;
use crate::sync::SpinLock;
use crate::{arch, profile};
use alloc::vec::Vec;

pub const MAX_REGIONS: usize = 32;
/// Phones list many firmware carve-outs (about 25 on a Snapdragon 820).
pub const MAX_RESERVED: usize = if crate::profile::MICRO { 16 } else { 48 };
pub const MAX_DEVICES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemKind {
    Usable,
    Reserved,
    AcpiReclaimable,
    AcpiNvs,
    Bad,
}

impl MemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MemKind::Usable => "usable",
            MemKind::Reserved => "reserved",
            MemKind::AcpiReclaimable => "acpi-reclaim",
            MemKind::AcpiNvs => "acpi-nvs",
            MemKind::Bad => "bad",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MemRegion {
    pub base: u64,
    pub len: u64,
    pub kind: MemKind,
}

/// Device classes SBF knows how to describe. Drivers live in services.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    /// NS16550-compatible UART (PCs, RISC-V boards).
    Uart16550,
    /// ARM PL011 UART (AArch64 boards and phones).
    Pl011,
    /// ARM CMSDK APB UART (Cortex-M boards).
    CmsdkUart,
    /// Espressif UART (ESP32-C3/S3 UART0, behind the USB-UART bridge on
    /// dev boards).
    EspUart,
    /// Espressif USB Serial/JTAG controller (the native USB port; the only
    /// console on XIAO ESP32C3/S3).
    EspUsbSerialJtag,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Uart16550 => "ns16550",
            DeviceKind::Pl011 => "pl011",
            DeviceKind::CmsdkUart => "cmsdk-uart",
            DeviceKind::EspUart => "esp-uart",
            DeviceKind::EspUsbSerialJtag => "esp-usb-serial-jtag",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegSpace {
    Mmio { base: u64, len: u64 },
    Port { base: u16, len: u16 },
}

#[derive(Clone, Copy, Debug)]
pub struct DeviceDesc {
    pub kind: DeviceKind,
    pub regs: RegSpace,
    pub irq: Option<u32>,
    /// Register stride as a shift (16550 on some SoCs uses 4-byte stride).
    pub reg_shift: u8,
}

/// How firmware lets us power off; parsed from the boot data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerOff {
    None,
    /// QEMU/SiFive test finisher at this MMIO address.
    SifiveTest(u64),
    PsciHvc,
    PsciSmc,
}

#[allow(dead_code)] // some fields are used only by some arch backends
pub struct BootData {
    pub(crate) regions: [MemRegion; MAX_REGIONS],
    pub(crate) nregions: usize,
    pub(crate) reserved: [(u64, u64); MAX_RESERVED],
    pub(crate) nreserved: usize,
    /// Reserved memory that must not be mapped at all ("no-map": firmware,
    /// modem and DSP carve-outs; touching them, even speculatively through
    /// a cacheable mapping, can reset a Qualcomm SoC).
    pub(crate) nomap: [(u64, u64); MAX_RESERVED],
    pub(crate) nnomap: usize,
    pub(crate) devices: [Option<DeviceDesc>; MAX_DEVICES],
    pub(crate) claimed: [bool; MAX_DEVICES],
    pub(crate) ndevices: usize,
    /// Device the arch early console is using, retired when claimed.
    pub(crate) early_console: Option<usize>,
    pub(crate) cmdline: [u8; 128],
    pub(crate) cmdline_len: usize,
    pub(crate) loader: &'static str,
    pub(crate) board: &'static str,
    /// Interrupt controller registers (PLIC base / GICD, GICR).
    pub(crate) intc: [u64; 2],
    /// Timer block (CLINT) base, if any.
    pub(crate) timer_base: u64,
    /// Timer counter frequency from firmware (RISC-V timebase), if given.
    pub(crate) timebase_hz: u64,
    pub(crate) poweroff: PowerOff,
    /// Initial RAM disk (boot module), physical range.
    pub(crate) initrd: Option<(u64, u64)>,
    /// PCI host bridge, if any (device tree or ACPI MCFG; PCs without
    /// MCFG use the legacy configuration ports).
    pub(crate) pci: Option<PciHost>,
    /// Framebuffer left running by the boot loader (simple-framebuffer).
    pub(crate) fb: Option<crate::fbcon::FbDesc>,
    /// Qualcomm MSM8996 (Snapdragon 820/821): see board/msm8996.rs.
    pub(crate) msm8996: bool,
    /// The secure firmware forbids GICR_WAKER (hangs the CPU): leave it.
    pub(crate) gic_no_waker: bool,
    /// Watchdog the boot loader leaves running (qcom,msm-watchdog).
    pub(crate) wdt_base: u64,
    /// A "no-map" RAM range the kernel itself uses (the RAM log in
    /// Android's ramoops zone): mapped anyway, kept from the allocator.
    pub(crate) keep_mapped: (u64, u64),
    /// The firmware's device tree (physical address, bytes in use),
    /// reserved and kept for driver hosts.
    pub(crate) dtb: (u64, u64),
}

/// Interrupt-map entries kept (none on microcontrollers: no PCI, and the
/// boot data lives on a small boot stack there).
pub(crate) const MAX_PCI_IMAP: usize = if crate::profile::MICRO { 0 } else { 32 };

/// How to reach PCI configuration space and where devices may live.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PciHost {
    /// ECAM window (base, length, first bus, last bus); None: x86 ports.
    pub ecam: Option<(u64, u64, u8, u8)>,
    /// 32-bit memory window for BARs: (PCI address, CPU address, size).
    pub mem32: Option<(u64, u64, u64)>,
    /// Interrupt routing (device tree interrupt-map): (masked device
    /// address high cell, pin, platform interrupt number).
    pub imap: [(u32, u32, u32); MAX_PCI_IMAP],
    pub nimap: usize,
    /// interrupt-map-mask: (address high cell, pin).
    pub imask: (u32, u32),
}

#[allow(dead_code)]
impl BootData {
    pub(crate) const fn empty() -> Self {
        BootData {
            regions: [MemRegion { base: 0, len: 0, kind: MemKind::Reserved }; MAX_REGIONS],
            nregions: 0,
            reserved: [(0, 0); MAX_RESERVED],
            nreserved: 0,
            nomap: [(0, 0); MAX_RESERVED],
            nnomap: 0,
            devices: [None; MAX_DEVICES],
            claimed: [false; MAX_DEVICES],
            ndevices: 0,
            early_console: None,
            cmdline: [0; 128],
            cmdline_len: 0,
            loader: "",
            board: "",
            intc: [0; 2],
            timer_base: 0,
            timebase_hz: 0,
            poweroff: PowerOff::None,
            initrd: None,
            pci: None,
            fb: None,
            msm8996: false,
            gic_no_waker: false,
            wdt_base: 0,
            keep_mapped: (0, 0),
            dtb: (0, 0),
        }
    }

    pub(crate) fn add_region(&mut self, base: u64, len: u64, kind: MemKind) {
        if self.nregions < MAX_REGIONS && len > 0 {
            self.regions[self.nregions] = MemRegion { base, len, kind };
            self.nregions += 1;
        }
    }

    pub(crate) fn add_reserved(&mut self, base: u64, len: u64) {
        if self.nreserved < MAX_RESERVED && len > 0 {
            self.reserved[self.nreserved] = (base, len);
            self.nreserved += 1;
        }
    }

    pub(crate) fn add_device(&mut self, d: DeviceDesc) -> Option<usize> {
        if self.ndevices < MAX_DEVICES {
            self.devices[self.ndevices] = Some(d);
            self.ndevices += 1;
            Some(self.ndevices - 1)
        } else {
            None
        }
    }

    pub(crate) fn set_cmdline(&mut self, s: &[u8]) {
        let n = s.len().min(self.cmdline.len());
        self.cmdline[..n].copy_from_slice(&s[..n]);
        self.cmdline_len = n;
    }

    pub(crate) fn first_device(&self, pred: impl Fn(&DeviceDesc) -> bool) -> Option<(usize, DeviceDesc)> {
        self.devices[..self.ndevices].iter().enumerate().find_map(|(i, d)| d.filter(|d| pred(d)).map(|d| (i, d)))
    }
}

static PLATFORM: SpinLock<BootData> = SpinLock::new(BootData::empty());

pub(crate) fn init(b: BootData) {
    *PLATFORM.lock() = b;
}

#[allow(dead_code)]
pub(crate) fn with<R>(f: impl FnOnce(&BootData) -> R) -> R {
    f(&PLATFORM.lock())
}

/// Calls `f` with the firmware memory map.
pub fn with_memory_map<R>(f: impl FnOnce(&[MemRegion]) -> R) -> R {
    let p = PLATFORM.lock();
    f(&p.regions[..p.nregions])
}

/// Calls `f` with ranges firmware asked us not to touch.
pub fn with_reserved<R>(f: impl FnOnce(&[(u64, u64)]) -> R) -> R {
    let p = PLATFORM.lock();
    f(&p.reserved[..p.nreserved])
}

pub fn with_cmdline<R>(f: impl FnOnce(&str) -> R) -> R {
    let p = PLATFORM.lock();
    f(core::str::from_utf8(&p.cmdline[..p.cmdline_len]).unwrap_or(""))
}

/// True if a whitespace-separated word of the command line equals `flag`.
pub fn cmdline_has(flag: &str) -> bool {
    match PLATFORM.try_lock() {
        Some(p) => core::str::from_utf8(&p.cmdline[..p.cmdline_len])
            .unwrap_or("")
            .split_whitespace()
            .any(|w| w == flag),
        None => false,
    }
}

/// The firmware's device tree blob (the part in use), if there was one.
pub fn dtb() -> Option<&'static [u8]> {
    let (pa, len) = PLATFORM.lock().dtb;
    if len == 0 {
        return None;
    }
    // SAFETY: [pa, pa+len) was reserved from the frame allocator at boot
    // (it is never handed out) and lies in the direct map.
    Some(unsafe { core::slice::from_raw_parts(crate::mem::phys_to_virt(pa as usize) as *const u8, len as usize) })
}

pub fn loader() -> &'static str {
    PLATFORM.lock().loader
}

pub fn board() -> &'static str {
    PLATFORM.lock().board
}

pub fn arch_name() -> &'static str {
    arch::NAME
}

pub fn profile_name() -> &'static str {
    profile::NAME
}

pub fn cpu_name() -> &'static str {
    arch::cpu::name()
}

#[derive(Clone, Copy, Debug)]
pub struct DeviceInfo {
    pub index: usize,
    pub kind: DeviceKind,
    pub irq: Option<u32>,
    pub claimed: bool,
}

pub fn devices() -> Vec<DeviceInfo> {
    let p = PLATFORM.lock();
    (0..p.ndevices)
        .filter_map(|i| p.devices[i].map(|d| DeviceInfo { index: i, kind: d.kind, irq: d.irq, claimed: p.claimed[i] }))
        .collect()
}

/// A claimed device: exclusive register window plus its interrupt line.
/// The claim lasts for the life of the kernel (driver unload and restart
/// arrive with the driver host, spec section 6).
pub struct Device {
    pub index: usize,
    pub kind: DeviceKind,
    pub regs: Regs,
    pub irq: Option<IrqLine>,
    pub reg_shift: u8,
}

/// Claims device `index` from the platform description. Each device can
/// be held by one driver at a time.
pub fn claim(index: usize) -> Result<Device, ClaimError> {
    let (desc, early) = {
        let mut p = PLATFORM.lock();
        let desc = p.devices.get(index).copied().flatten().ok_or(ClaimError::Unknown)?;
        if p.claimed[index] {
            return Err(ClaimError::AlreadyClaimed);
        }
        p.claimed[index] = true;
        (desc, p.early_console == Some(index))
    };
    let irq = match desc.irq {
        Some(n) => match IrqLine::claim(n) {
            Some(l) => Some(l),
            None => {
                PLATFORM.lock().claimed[index] = false;
                return Err(ClaimError::IrqBusy);
            }
        },
        None => None,
    };
    let regs = Regs::new(desc.regs).ok_or(ClaimError::Unsupported)?;
    if early {
        arch::console::retire_early();
    }
    Ok(Device { index, kind: desc.kind, regs, irq, reg_shift: desc.reg_shift })
}

/// The initial RAM disk the boot loader provided. Its frames stay
/// reserved until [`Initrd::release`], or [`Initrd::release_below`] for
/// the part already consumed.
pub struct Initrd {
    phys: usize,
    len: usize,
    /// Physical address below which frames were handed back (page
    /// aligned once anything was released; `phys` before).
    kept_from: usize,
}

impl Initrd {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes from offset `off` to the end, or None if `off` is in a
    /// part already released.
    pub fn bytes_from(&self, off: usize) -> Option<&[u8]> {
        if off > self.len || self.phys + off < self.kept_from {
            return None;
        }
        // SAFETY: [phys + off, phys + len) is at or above kept_from, so it
        // is still reserved in the frame allocator (nobody else owns it)
        // and stays so until release_below/release, which take self
        // mutably or by value and so end this borrow first.
        Some(unsafe { core::slice::from_raw_parts(crate::mem::phys_to_virt(self.phys + off) as *const u8, self.len - off) })
    }

    /// Hands back the whole frames below offset `off` (consumed input),
    /// so unpacking needs about one archive's worth of memory, not two.
    pub fn release_below(&mut self, off: usize) {
        let page = crate::mem::frame::FRAME_SIZE;
        let start = self.kept_from.max(self.phys.next_multiple_of(page));
        let end = (self.phys + off.min(self.len)) / page * page;
        if end > start {
            crate::mem::frame::unreserve(start as u64, end as u64);
            self.kept_from = end;
        }
    }

    /// Returns the rest of the RAM disk's frames to the allocator.
    pub fn release(self) {
        crate::mem::frame::unreserve(self.kept_from.max(self.phys) as u64, (self.phys + self.len) as u64);
    }
}

/// Takes the initial RAM disk, once.
/// A range the boot data puts outside usable RAM (a loader that placed
/// it past the end of memory, say) is refused rather than read.
pub fn take_initrd() -> Option<Initrd> {
    let mut p = PLATFORM.lock();
    let (start, end) = p.initrd.take()?;
    let inside = p.regions[..p.nregions]
        .iter()
        .any(|r| r.kind == MemKind::Usable && start >= r.base && end <= r.base.saturating_add(r.len));
    if !inside || end > crate::arch::MAX_PHYS {
        drop(p);
        crate::kprintln!("[sbf] initrd {:#x}..{:#x} is not in usable RAM: ignored", start, end);
        return None;
    }
    Some(Initrd { phys: start as usize, len: (end - start) as usize, kept_from: start as usize })
}

/// The PCI host bridge description (for `pci`).
pub(crate) fn pci_host() -> Option<PciHost> {
    PLATFORM.lock().pci
}
