//! GICv3 interrupt controller (TRUSTED): distributor and redistributor
//! from the device tree, CPU interface via system registers.

use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

static GICD: AtomicUsize = AtomicUsize::new(0);
static GICR: AtomicUsize = AtomicUsize::new(0);

fn rd(base: &AtomicUsize, off: usize) -> u32 {
    // SAFETY: GIC register blocks from the device tree are owned by SBF
    // and mapped as device memory by boot.s.
    unsafe { ((crate::mem::phys_to_virt(base.load(Ordering::Relaxed)) + off) as *const u32).read_volatile() }
}

fn wr(base: &AtomicUsize, off: usize, v: u32) {
    // SAFETY: as in rd.
    unsafe { ((crate::mem::phys_to_virt(base.load(Ordering::Relaxed)) + off) as *mut u32).write_volatile(v) }
}

fn wr64(base: &AtomicUsize, off: usize, v: u64) {
    // SAFETY: as in rd.
    unsafe { ((crate::mem::phys_to_virt(base.load(Ordering::Relaxed)) + off) as *mut u64).write_volatile(v) }
}

const SGI_FRAME: usize = 0x1_0000;

pub(crate) fn init() {
    let (d, r) = crate::platform::with(|b| (b.intc[0], b.intc[1]));
    assert!(d != 0 && r != 0, "no GICv3 in the device tree (run QEMU with gic-version=3)");
    GICD.store(d as usize, Ordering::Relaxed);
    GICR.store(r as usize, Ordering::Relaxed);

    // Boot loaders hand over a live controller (Qualcomm's LK: enabled,
    // with its timer interrupt pending). Quiesce it first: distributor
    // off, every SPI disabled and its pending/active state cleared.
    wr(&GICD, 0x0, 0);
    while rd(&GICD, 0x0) & (1 << 31) != 0 {}
    let lines = (rd(&GICD, 0x4) & 0x1F) as usize; // ITLinesNumber: 32 * (n + 1) INTIDs
    for i in 1..=lines {
        wr(&GICD, 0x180 + 4 * i, u32::MAX); // ICENABLER
        wr(&GICD, 0x280 + 4 * i, u32::MAX); // ICPENDR
        wr(&GICD, 0x380 + 4 * i, u32::MAX); // ICACTIVER
    }

    // Distributor: affinity routing + group 1.
    wr(&GICD, 0x0, (1 << 4) | (1 << 1) | 1);
    while rd(&GICD, 0x0) & (1 << 31) != 0 {}

    // Wake this CPU's redistributor, except where the secure firmware
    // forbids the register (MSM8996: touching GICR_WAKER hangs the CPU;
    // the firmware has it awake already).
    if !crate::platform::with(|b| b.gic_no_waker) {
        let waker = rd(&GICR, 0x14);
        wr(&GICR, 0x14, waker & !(1 << 1));
        while rd(&GICR, 0x14) & (1 << 2) != 0 {}
    }

    // SGIs/PPIs: all off and idle, then group 1, priority 0x80.
    wr(&GICR, SGI_FRAME + 0x180, u32::MAX);
    wr(&GICR, SGI_FRAME + 0x280, u32::MAX);
    wr(&GICR, SGI_FRAME + 0x380, u32::MAX);
    wr(&GICR, SGI_FRAME + 0x80, u32::MAX);
    for i in 0..8 {
        wr(&GICR, SGI_FRAME + 0x400 + 4 * i, 0x8080_8080);
    }

    // SAFETY: enable the system-register CPU interface, accept all
    // priorities and group-1 interrupts.
    unsafe {
        let mut sre: u64;
        asm!("mrs {}, S3_0_C12_C12_5", out(reg) sre); // ICC_SRE_EL1
        sre |= 1;
        asm!("msr S3_0_C12_C12_5, {}", "isb", in(reg) sre);
        asm!("msr S3_0_C4_C6_0, {}", in(reg) 0xFFu64); // ICC_PMR_EL1
        asm!("msr S3_0_C12_C12_7, {}", "isb", in(reg) 1u64); // ICC_IGRPEN1_EL1
    }
}

pub(crate) fn enable(intid: u32, on: bool) {
    let (n, bit) = (intid as usize, 1u32 << (intid % 32));
    if n < 32 {
        wr(&GICR, SGI_FRAME + if on { 0x100 } else { 0x180 }, bit);
        return;
    }
    if on {
        let g = 0x80 + 4 * (n / 32);
        wr(&GICD, g, rd(&GICD, g) | bit); // group 1
        let p = 0x400 + (n & !3);
        let shift = 8 * (n % 4);
        wr(&GICD, p, (rd(&GICD, p) & !(0xFF << shift)) | (0x80 << shift));
        wr64(&GICD, 0x6000 + 8 * n, 0); // route to CPU 0
        wr(&GICD, 0x100 + 4 * (n / 32), bit);
    } else {
        wr(&GICD, 0x180 + 4 * (n / 32), bit);
    }
}

/// Level (high) or edge (rising) sensing for an SPI, as its device tree
/// says. The boot loader may have left another setting, and an edge-set
/// line whose source stays asserted never fires again. Changed with the
/// line disabled, as the GIC requires.
pub(crate) fn set_edge(intid: u32, edge: bool) {
    let n = intid as usize;
    if n < 32 {
        return;
    }
    let bit = 1u32 << (n % 32);
    let was = rd(&GICD, 0x100 + 4 * (n / 32)) & bit != 0;
    wr(&GICD, 0x180 + 4 * (n / 32), bit);
    let r = 0xC00 + 4 * (n / 16);
    let f = 2 << (2 * (n % 16));
    wr(&GICD, r, if edge { rd(&GICD, r) | f } else { rd(&GICD, r) & !f });
    if was {
        wr(&GICD, 0x100 + 4 * (n / 32), bit);
    }
}

/// Acknowledge the highest-priority pending interrupt.
pub(crate) fn ack() -> Option<u32> {
    let id: u64;
    // SAFETY: reading ICC_IAR1_EL1 acknowledges one interrupt.
    unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) id) };
    let id = id as u32 & 0xFF_FFFF;
    (id < 1020).then_some(id)
}

pub(crate) fn eoi(intid: u32) {
    // SAFETY: ends the interrupt we acknowledged.
    unsafe { asm!("msr S3_0_C12_C12_1, {}", in(reg) intid as u64) };
}
