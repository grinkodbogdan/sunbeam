//! Unified platform description (HW-1). Built once from whatever the
//! loader provided (Multiboot today; ACPI / device tree later). Nothing
//! above OXF sees the original format.

use crate::arch;
use crate::sync::SpinLock;

pub const MAX_REGIONS: usize = 32;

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

pub struct BootData {
    pub(crate) regions: [MemRegion; MAX_REGIONS],
    pub(crate) nregions: usize,
    pub(crate) cmdline: [u8; 128],
    pub(crate) cmdline_len: usize,
    pub(crate) loader: &'static str,
}

impl BootData {
    pub(crate) const fn empty() -> Self {
        BootData {
            regions: [MemRegion { base: 0, len: 0, kind: MemKind::Reserved }; MAX_REGIONS],
            nregions: 0,
            cmdline: [0; 128],
            cmdline_len: 0,
            loader: "",
        }
    }
}

static PLATFORM: SpinLock<BootData> = SpinLock::new(BootData::empty());

pub(crate) fn init(b: BootData) {
    *PLATFORM.lock() = b;
}

/// Calls `f` with the firmware memory map.
pub fn with_memory_map<R>(f: impl FnOnce(&[MemRegion]) -> R) -> R {
    let p = PLATFORM.lock();
    f(&p.regions[..p.nregions])
}

/// Calls `f` with the kernel command line.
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

pub fn loader() -> &'static str {
    PLATFORM.lock().loader
}

pub fn arch_name() -> &'static str {
    arch::NAME
}

/// CPU vendor string, e.g. "GenuineIntel".
pub fn cpu_vendor() -> [u8; 12] {
    arch::cpu::vendor()
}
