//! Multiboot v1 info parser (TRUSTED: reads firmware-provided memory).
//! Converts loader data into the arch-neutral platform description (HW-1).

use crate::platform::{BootData, MemKind, MemRegion, MAX_REGIONS};

const MAGIC: u32 = 0x2BAD_B002;

/// # Safety
/// `addr` must be readable physical (identity-mapped) memory.
unsafe fn rd32(addr: usize) -> u32 {
    // SAFETY: forwarded to caller.
    unsafe { (addr as *const u32).read_unaligned() }
}

/// # Safety
/// See [`rd32`].
unsafe fn rd64(addr: usize) -> u64 {
    // SAFETY: forwarded to caller.
    unsafe { (addr as *const u64).read_unaligned() }
}

pub(crate) fn parse(magic: u32, info: usize) -> BootData {
    assert_eq!(magic, MAGIC, "not started by a Multiboot loader");
    let mut b = BootData::empty();
    b.loader = "multiboot";

    // SAFETY: a Multiboot loader passes a valid info block in EBX, and the
    // memory map / cmdline it points to lie in low memory, which is
    // identity-mapped by boot.s. Nothing has overwritten it yet: this runs
    // before the frame allocator exists.
    unsafe {
        let flags = rd32(info);
        if flags & (1 << 6) != 0 {
            let len = rd32(info + 44) as usize;
            let addr = rd32(info + 48) as usize;
            let mut p = addr;
            while p + 24 <= addr + len && b.nregions < MAX_REGIONS {
                let size = rd32(p) as usize;
                let base = rd64(p + 4);
                let length = rd64(p + 12);
                let kind = match rd32(p + 20) {
                    1 => MemKind::Usable,
                    3 => MemKind::AcpiReclaimable,
                    4 => MemKind::AcpiNvs,
                    5 => MemKind::Bad,
                    _ => MemKind::Reserved,
                };
                b.regions[b.nregions] = MemRegion { base, len: length, kind };
                b.nregions += 1;
                p += size + 4;
            }
        } else if flags & 1 != 0 {
            let lower = rd32(info + 4) as u64 * 1024;
            let upper = rd32(info + 8) as u64 * 1024;
            b.regions[0] = MemRegion { base: 0, len: lower, kind: MemKind::Usable };
            b.regions[1] = MemRegion { base: 0x10_0000, len: upper, kind: MemKind::Usable };
            b.nregions = 2;
        }
        if flags & (1 << 2) != 0 {
            let mut p = rd32(info + 16) as usize;
            while b.cmdline_len < b.cmdline.len() {
                let c = *(p as *const u8);
                if c == 0 {
                    break;
                }
                b.cmdline[b.cmdline_len] = c;
                b.cmdline_len += 1;
                p += 1;
            }
        }
    }
    b
}
