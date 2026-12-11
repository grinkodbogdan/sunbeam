//! ACPI tables (PCs): found once at boot and converted into the platform
//! description (HW-1). Only static tables are read; AML is left alone
//! until something needs it (BOOT-3).
//!
//! Firmware tables are input from outside the kernel: every length and
//! checksum is checked before a table is used.

use crate::platform::{BootData, PciHost, MAX_PCI_IMAP};
use crate::sync::SpinLock;
use alloc::vec::Vec;

const MAX_TABLES: usize = 32;

/// (signature, physical address, length) of every table found. A fixed
/// array: this runs before the heap exists.
struct Found {
    t: [([u8; 4], u64, u32); MAX_TABLES],
    n: usize,
}

impl Found {
    fn push(&mut self, e: ([u8; 4], u64, u32)) {
        if self.n < MAX_TABLES {
            self.t[self.n] = e;
            self.n += 1;
        }
    }
    fn all(&self) -> &[([u8; 4], u64, u32)] {
        &self.t[..self.n]
    }
}

static TABLES: SpinLock<Found> = SpinLock::new(Found { t: [([0; 4], 0, 0); MAX_TABLES], n: 0 });

/// Reads `len` bytes of firmware memory below 4 GiB (inside the direct map).
fn read(pa: u64, len: usize) -> Option<&'static [u8]> {
    if pa.checked_add(len as u64)? > crate::arch::MAX_PHYS || len > 1 << 20 {
        return None;
    }
    // SAFETY: the range is inside the kernel's direct map of physical
    // memory (checked above) and only read. Firmware tables live in RAM
    // the boot loader reports as reserved, so nothing frees or reuses
    // them; reads of anything else (a bad pointer) return garbage, which
    // the signature and checksum checks then reject.
    Some(unsafe { core::slice::from_raw_parts(crate::mem::phys_to_virt(pa as usize) as *const u8, len) })
}

fn checksum_ok(b: &[u8]) -> bool {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x)) == 0
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u32_at(b, o) as u64 | (u32_at(b, o + 4) as u64) << 32
}

/// A checked table at `pa`.
fn table(pa: u64) -> Option<&'static [u8]> {
    let hdr = read(pa, 36)?;
    let len = u32_at(hdr, 4) as usize;
    if len < 36 {
        return None;
    }
    let t = read(pa, len)?;
    checksum_ok(t).then_some(t)
}

/// The RSDP: in the EBDA's first KiB or in 0xE0000–0xFFFFF, 16-aligned.
fn find_rsdp() -> Option<&'static [u8]> {
    let ebda = read(0x40E, 2).map(|b| (u16::from_le_bytes([b[0], b[1]]) as u64) << 4).unwrap_or(0);
    let areas = [(ebda, 1024u64), (0xE0000, 0x20000)];
    for (start, len) in areas {
        if start == 0 {
            continue;
        }
        let Some(area) = read(start, len as usize) else { continue };
        for off in (0..area.len().saturating_sub(20)).step_by(16) {
            if &area[off..off + 8] == b"RSD PTR " && checksum_ok(&area[off..off + 20]) {
                return Some(&area[off..]);
            }
        }
    }
    None
}

/// Finds the ACPI tables and records what the platform needs from them.
pub(crate) fn parse(b: &mut BootData) {
    let Some(rsdp) = find_rsdp() else { return };
    let rev = rsdp[15];
    let (root, entry) = if rev >= 2 && rsdp.len() >= 36 && u64_at(rsdp, 24) != 0 {
        (u64_at(rsdp, 24), 8)
    } else {
        (u32_at(rsdp, 16) as u64, 4)
    };
    let Some(root_t) = table(root) else { return };
    let mut tables = TABLES.lock();
    tables.push(([root_t[0], root_t[1], root_t[2], root_t[3]], root, root_t.len() as u32));
    for i in 0..(root_t.len() - 36) / entry {
        let o = 36 + i * entry;
        let pa = if entry == 8 { u64_at(root_t, o) } else { u32_at(root_t, o) as u64 };
        let Some(t) = table(pa) else { continue };
        let sig = [t[0], t[1], t[2], t[3]];
        tables.push((sig, pa, t.len() as u32));
        if &sig == b"MCFG" && t.len() >= 44 + 16 {
            // First allocation: base(8) segment(2) start bus(1) end bus(1).
            let a = &t[44..60];
            let (base, seg, b0, b1) = (u64_at(a, 0), u16::from_le_bytes([a[8], a[9]]), a[10], a[11]);
            if seg == 0 && b1 >= b0 {
                let len = ((b1 - b0) as u64 + 1) << 20;
                b.pci = Some(PciHost { ecam: Some((base, len, b0, b1)), mem32: None, imap: [(0, 0, 0); MAX_PCI_IMAP], nimap: 0, imask: (0, 0) });
            }
        }
        if &sig == b"FACP" && t.len() >= 44 {
            // The FADT names the DSDT; record it too (not interpreted).
            let dsdt = if t.len() >= 148 && u64_at(t, 140) != 0 { u64_at(t, 140) } else { u32_at(t, 40) as u64 };
            if let Some(d) = table(dsdt) {
                tables.push((*b"DSDT", dsdt, d.len() as u32));
            }
        }
    }
}

/// Signatures and lengths of the tables found (/sys/firmware/acpi/tables).
pub fn tables() -> Vec<([u8; 4], u32)> {
    TABLES.lock().all().iter().map(|t| (t.0, t.2)).collect()
}

/// A copy of the first table with this signature.
pub fn table_bytes(sig: &[u8; 4]) -> Option<Vec<u8>> {
    let pa = TABLES.lock().all().iter().find(|t| &t.0 == sig)?.1;
    table(pa).map(|t| t.to_vec())
}
