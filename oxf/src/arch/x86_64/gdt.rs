//! GDT, TSS and interrupt stacks (TRUSTED).

use crate::cell::SyncCell;
use core::arch::asm;
use core::mem::size_of;
use core::ptr::addr_of_mut;

pub(crate) const IST_TRAP: u8 = 1; // all exceptions and IRQs
pub(crate) const IST_DOUBLE_FAULT: u8 = 2;
pub(crate) const IST_NMI: u8 = 3;

const IST_SIZE: usize = 16 * 1024;

#[repr(C, packed)]
struct Tss {
    _r0: u32,
    rsp: [u64; 3],
    _r1: u64,
    ist: [u64; 7],
    _r2: u64,
    _r3: u16,
    iomap: u16,
}

#[repr(C, align(16))]
struct IstStacks([[u8; IST_SIZE]; 3]);

#[repr(C, packed)]
struct DescPtr {
    limit: u16,
    base: u64,
}

static TSS: SyncCell<Tss> = SyncCell::new(Tss {
    _r0: 0,
    rsp: [0; 3],
    _r1: 0,
    ist: [0; 7],
    _r2: 0,
    _r3: 0,
    iomap: 0,
});
static GDT: SyncCell<[u64; 5]> = SyncCell::new([0; 5]);
static IST_STACKS: SyncCell<IstStacks> = SyncCell::new(IstStacks([[0; IST_SIZE]; 3]));

pub(crate) fn init() {
    let stacks = IST_STACKS.get() as usize;
    let mut ist = [0u64; 7];
    for (i, slot) in ist.iter_mut().take(3).enumerate() {
        *slot = (stacks + (i + 1) * IST_SIZE) as u64; // stacks grow down
    }
    let tss_base = TSS.get() as u64;
    let tss_limit = (size_of::<Tss>() - 1) as u64;

    // SAFETY: runs once on the boot CPU before interrupts are enabled, so
    // nothing else references TSS or GDT. Packed fields are written with
    // write_unaligned through raw pointers (no references to packed fields).
    unsafe {
        addr_of_mut!((*TSS.get()).ist).write_unaligned(ist);
        addr_of_mut!((*TSS.get()).iomap).write_unaligned(size_of::<Tss>() as u16);

        let gdt = &mut *GDT.get();
        gdt[0] = 0;
        gdt[1] = 0x00AF_9A00_0000_FFFF; // 0x08 kernel code (64-bit)
        gdt[2] = 0x00CF_9200_0000_FFFF; // 0x10 kernel data
        gdt[3] = (tss_limit & 0xFFFF)
            | ((tss_base & 0xFF_FFFF) << 16)
            | (0x89 << 40)
            | (((tss_limit >> 16) & 0xF) << 48)
            | (((tss_base >> 24) & 0xFF) << 56);
        gdt[4] = tss_base >> 32;
    }

    let ptr = DescPtr { limit: (size_of::<[u64; 5]>() - 1) as u16, base: GDT.get() as u64 };
    // SAFETY: the GDT above is valid and 'static; reloading CS via a far
    // return to the next instruction keeps execution in the same code.
    // 0x48 0xCB = REX.W RETF (pops RIP then CS).
    unsafe {
        asm!(
            "lgdt [{gdtr}]",
            "push 0x08",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            ".byte 0x48, 0xcb",
            "2:",
            "mov {tmp:e}, 0x10",
            "mov ds, {tmp:x}",
            "mov es, {tmp:x}",
            "mov ss, {tmp:x}",
            "mov {tmp:e}, 0x18",
            "ltr {tmp:x}",
            gdtr = in(reg) &ptr,
            tmp = out(reg) _,
        );
    }
}
