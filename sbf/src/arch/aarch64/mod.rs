//! AArch64 arch backend (TRUSTED): phones and ARM boards.
//!
//! EL1, 4 GiB identity map with 1 GiB blocks (boot.s), GICv3, the
//! virtual generic timer, PL011 early console, PSCI power control.
//! Devices and the GIC come from the device tree.

pub(crate) mod console;
pub(crate) mod cpu;
mod gic;
pub(crate) mod msm8996;
pub(crate) mod paging;
pub(crate) mod power;
pub(crate) mod user;

use crate::fdt::Fdt;
use crate::platform::{BootData, DeviceKind};
use crate::trap;
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

core::arch::global_asm!(include_str!("boot.s"));
core::arch::global_asm!(include_str!("vectors.s"));
core::arch::global_asm!(include_str!("switch.s"));
core::arch::global_asm!(include_str!("user.s"));

pub(crate) const NAME: &str = "aarch64";
/// boot.s direct-maps the first 4 GiB.
#[cfg(not(feature = "board-mi5"))]
pub(crate) const MAX_PHYS: u64 = 1 << 32;
/// The direct map reaches 8 GiB: 3 GB of RAM from 2 GiB.
#[cfg(feature = "board-mi5")]
pub(crate) const MAX_PHYS: u64 = 1 << 33;
/// Kernel virtual address of physical address 0 (TTBR1 direct map).
pub(crate) const PHYS_OFFSET: usize = 0xFFFF_FF80_0000_0000;

/// Virtual timer PPI.
const TIMER_INTID: u32 = 27;
/// QEMU virt puts the DTB at the base of RAM for non-Linux images.
/// Where to look if x0 holds no device tree: QEMU virt puts it at the base
/// of RAM; the Mi 5 image's QEMU test loads it at Qualcomm's tags address.
#[cfg(not(feature = "board-mi5"))]
const DTB_FALLBACK: [usize; 1] = [0x4000_0000];
#[cfg(feature = "board-mi5")]
const DTB_FALLBACK: [usize; 1] = [0x8200_0000];

unsafe extern "C" {
    fn sbf_switch(save_sp: *mut usize, load_sp: usize);
    fn sbf_task_trampoline();
}

// SAFETY: unique symbol name, called once by boot.s.
#[unsafe(no_mangle)]
extern "C" fn sbf_a64_entry(dtb: usize, entry_cycles: u64) -> ! {
    let mut b = BootData::empty();
    b.loader = "EL1 + device tree";
    b.board = "QEMU virt";
    // SAFETY: firmware passes a DTB in x0 or places it at the base of RAM;
    // from_addr validates the header before reading further.
    let fdt = unsafe { Fdt::from_addr(dtb).or_else(|| DTB_FALLBACK.iter().find_map(|&a| Fdt::from_addr(a))) };
    let found = fdt.is_some();
    if let Some(f) = fdt {
        f.fill(&mut b);
    }
    // Consoles first, so that anything going wrong below is seen.
    if let Some((i, d)) = b.first_device(|d| d.kind == DeviceKind::Pl011) {
        console::early_init(&d);
        b.early_console = Some(i);
    }
    if b.msm8996 {
        msm8996::early(&mut b);
    }
    if let Some(fb) = b.fb {
        crate::fbcon::init(fb);
    }
    if found {
        refine_direct_map(&mut b);
    }
    if !found {
        panic!("no device tree found");
    }
    crate::entry::start(b, entry_cycles)
}

#[repr(C)]
struct Frame {
    x: [u64; 31],
    elr: u64,
    spsr: u64,
    sp_el0: u64,
}

impl Frame {
    fn words(&self) -> [u64; 34] {
        let mut w = [0u64; 34];
        w[..31].copy_from_slice(&self.x);
        w[31] = self.elr;
        w[32] = self.spsr;
        w[33] = self.sp_el0;
        w
    }
}

fn handle_irqs() {
    while let Some(intid) = gic::ack() {
        if intid == TIMER_INTID {
            trap::tick(); // programs the next deadline, which lowers the line
        } else {
            trap::irq(intid);
        }
        gic::eoi(intid);
    }
}

// SAFETY: unique symbol name, called only by sbf_a64_trap_common with the
// frame it just pushed.
#[unsafe(no_mangle)]
extern "C" fn sbf_a64_trap(kind: u64, f: &mut Frame) {
    trap::enter();
    match kind {
        5 => {
            // IRQ, current EL with SP_ELx
            handle_irqs();
            trap::exit();
            trap::preempt_point(); // may switch tasks; we resume here later
            return;
        }
        9 => {
            // IRQ from EL0
            handle_irqs();
            trap::exit();
            if trap::leave_user() {
                user::exit_to_kernel(&f.words(), 0, 0, user::REASON_INTERRUPTED);
            }
            user::preempt_from_user();
            return;
        }
        8 => {
            // synchronous exception (SVC, fault) from EL0
            let (esr, far): (u64, u64);
            // SAFETY: reading the syndrome/fault-address registers has no side effects.
            unsafe { asm!("mrs {}, esr_el1", "mrs {}, far_el1", out(reg) esr, out(reg) far) };
            trap::exit();
            let reason = if esr >> 26 == 0x15 { user::REASON_SYSCALL } else { user::REASON_EXCEPTION };
            user::exit_to_kernel(&f.words(), esr, far, reason)
        }
        10 | 11 => {
            // asynchronous FIQ or SError taken from EL0 (e.g. bus/XPU abort on a probed MMIO read):
            // log and mask/continue rather than killing user processes with SIGSEGV.
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let esr: u64;
            // SAFETY: reading the syndrome register has no side effects.
            unsafe { asm!("mrs {}, esr_el1", out(reg) esr) };
            if LOGGED.fetch_add(1, Ordering::Relaxed) < 8 {
                crate::kprintln!("[sbf] async abort vec={} esr={:#x} at user pc={:#x} (ignored)", kind, esr, f.elr);
            }
            if kind == 10 {
                f.spsr |= 1 << 6;
            }
            trap::exit();
            return;
        }
        4 => {
            let esr: u64;
            // SAFETY: reading the syndrome register has no side effects.
            unsafe { asm!("mrs {}, esr_el1", out(reg) esr) };
            if esr >> 26 == 0x3C {
                crate::kprintln!("[sbf] breakpoint at pc={:#x}, resuming", f.elr);
                f.elr += 4;
                trap::exit();
                return;
            }
            let far: u64;
            // SAFETY: reading the fault address register has no side effects.
            unsafe { asm!("mrs {}, far_el1", out(reg) far) };
            panic!("CPU exception: ESR={:#x} (EC {:#x}) pc={:#x} far={:#x}", esr, esr >> 26, f.elr, far);
        }
        k => panic!("unexpected exception vector {} at pc={:#x}", k, f.elr),
    }
}

// Physical addresses of low (boot) symbols. High-half code cannot reach
// them with adrp (+-4 GiB), so they are stored as absolute data words.
core::arch::global_asm!(
    ".section .rodata",
    ".balign 8",
    ".global sbf_phys_symbols",
    "sbf_phys_symbols:",
    ".quad __kernel_start, __kernel_end, sbf_empty_l1, sbf_boot_l1, sbf_kernel_l1, sbf_ram_l2, __ram_gib_start, __ram_gib_end",
);

unsafe extern "C" {
    static sbf_phys_symbols: [u64; 8];
}

/// The kernel's level-1 table (TTBR1): the boot one until
/// `refine_direct_map` installs its own.
static KERNEL_L1: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn kernel_l1() -> usize {
    match KERNEL_L1.load(core::sync::atomic::Ordering::Relaxed) {
        0 => phys_symbol(3),
        pa => pa,
    }
}

/// Replaces the boot direct map over RAM (1 GiB blocks) with 2 MiB blocks
/// that cover usable RAM only: "no-map" carve-outs (firmware, modem, DSPs)
/// and memory that is not RAM stay unmapped, so not even a speculative
/// access can reach them. The framebuffer is mapped non-cacheable (the
/// display controller does not snoop). Any 2 MiB block left out or used
/// for the framebuffer is reserved, so the frame allocator never hands out
/// memory without a mapping. Runs once, on the boot CPU, before memory init.
fn refine_direct_map(b: &mut BootData) {
    const GIB: u64 = 1 << 30;
    const BLK: u64 = 2 << 20;
    const NORMAL: u64 = 0x0040_0000_0000_0705; // block, attr1 WB, inner sh., AF, UXN
    const NONCACHED: u64 = 0x0040_0000_0000_0709; // block, attr2 NC, inner sh., AF, UXN
    let (first, last) = (phys_symbol(6) as u64, phys_symbol(7) as u64);
    let tables = (last - first) as usize;
    if tables > 8 {
        return;
    }
    let overlaps = |s: u64, e: u64, list: &[(u64, u64)]| list.iter().any(|&(a, l)| a < e && s < a.saturating_add(l));
    let usable: [(u64, u64); crate::platform::MAX_REGIONS] = core::array::from_fn(|i| {
        let r = b.regions[i];
        if i < b.nregions && r.kind == crate::platform::MemKind::Usable { (r.base, r.len) } else { (0, 0) }
    });
    let fb = b.fb.map(|f| (f.base, f.stride as u64 * f.height as u64));
    let mut skipped: [(u64, u64); 32] = [(0, 0); 32];
    let mut nskipped = 0;
    let mut lost = false;
    let l1 = crate::mem::phys_to_virt(phys_symbol(4)) as *mut u64;
    let boot = crate::mem::phys_to_virt(phys_symbol(3)) as *const u64;
    for i in 0..512 {
        // SAFETY: both are 4 KiB level-1 tables in the image's boot data
        // (512 entries); the kernel one is not live yet.
        unsafe { l1.add(i).write(boot.add(i).read()) };
    }
    for t in 0..tables {
        let gib = first + t as u64;
        let l2 = (phys_symbol(5) + t * 4096) as u64;
        let l2v = crate::mem::phys_to_virt(l2 as usize) as *mut u64;
        for i in 0..512u64 {
            let s = gib * GIB + i * BLK;
            let e = s + BLK;
            let is_fb = fb.is_some_and(|(a, l)| a < e && s < a + l);
            let (ka, kl) = b.keep_mapped;
            let keep = kl != 0 && ka < e && s < ka + kl;
            let entry = if is_fb {
                s | NONCACHED
            } else if keep {
                s | NORMAL
            } else if overlaps(s, e, &usable) && !overlaps(s, e, &b.nomap[..b.nnomap]) {
                s | NORMAL
            } else {
                0
            };
            // Usable memory this block leaves unmapped (or maps uncached)
            // must never reach the frame allocator: collect it, merging
            // neighbouring blocks into one range (carve-outs span many).
            let partial = entry == 0 && overlaps(s, e, &usable);
            if partial || is_fb || keep {
                if nskipped > 0 && skipped[nskipped - 1].0 + skipped[nskipped - 1].1 == s {
                    skipped[nskipped - 1].1 += BLK;
                } else if nskipped < skipped.len() {
                    skipped[nskipped] = (s, BLK);
                    nskipped += 1;
                } else {
                    lost = true;
                }
            }
            // SAFETY: the level-2 table belongs to this function (boot
            // data, 512 entries, i < 512).
            unsafe { l2v.add(i as usize).write(entry) };
        }
        // SAFETY: as above; gib < 512 (tables <= 8 from a small first index).
        unsafe { l1.add(gib as usize).write(l2 | 0b11) };
    }
    for &(s, l) in &skipped[..nskipped] {
        b.add_reserved(s, l);
    }
    // Cannot happen with sane firmware; refuse rather than run with RAM
    // the allocator could hand out unmapped.
    assert!(!lost && b.nreserved < b.reserved.len(), "too many memory holes for the boot data");
    // SAFETY: the new table maps the kernel image, stack and boot data
    // exactly as before (all are usable RAM); switching TTBR1 and then
    // invalidating the TLB leaves no stale 1 GiB entries behind.
    unsafe {
        asm!(
            "dsb ishst",
            "msr ttbr1_el1, {}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            in(reg) phys_symbol(4),
            options(nostack)
        )
    };
    KERNEL_L1.store(phys_symbol(4), core::sync::atomic::Ordering::Relaxed);
}

fn phys_symbol(i: usize) -> usize {
    // SAFETY: a read-only table emitted above and filled in by the linker.
    unsafe { core::ptr::addr_of!(sbf_phys_symbols).read()[i] as usize }
}

pub(crate) fn kernel_image() -> (usize, usize) {
    (phys_symbol(0), phys_symbol(1))
}

/// Maps device memory beyond the boot direct map (0–4 GiB) into it, in
/// 1 GiB device blocks (PCIe ECAM above 4 GiB on QEMU virt, say).
/// Returns false if the range cannot be mapped (beyond 512 GiB).
pub(crate) fn map_device_window(pa: u64, len: u64) -> bool {
    const BLOCK: u64 = 1 << 30;
    let Some(end) = pa.checked_add(len) else { return false };
    if end > 1 << 39 {
        return false;
    }
    let l1 = crate::mem::phys_to_virt(kernel_l1()) as *mut u64;
    let mut changed = false;
    for idx in (pa / BLOCK)..end.div_ceil(BLOCK) {
        // SAFETY: the boot L1 table has 512 entries (idx < 512 checked
        // above) and is only edited here, with the direct map's own
        // entries (0–3) never touched since they are already present.
        unsafe {
            let e = l1.add(idx as usize);
            if e.read_volatile() == 0 {
                // block, attr0 (device nGnRnE), AF, never executable
                e.write_volatile((idx * BLOCK) | 0b01 | (1 << 10) | (1 << 53) | (1 << 54));
                changed = true;
            }
        }
    }
    if changed {
        // SAFETY: only new (previously invalid) entries were written.
        unsafe { asm!("dsb ishst", "tlbi vmalle1", "dsb ish", "isb", options(nostack)) };
    }
    true
}

/// Physical address of the empty level-1 table used as TTBR0 when no
/// user address space is active.
pub(crate) fn empty_user_root() -> usize {
    phys_symbol(2)
}

pub(crate) fn init_cpu() {
    // Drop the boot identity map: TTBR0 now belongs to user space.
    // SAFETY: we run from the TTBR1 half; the empty table maps nothing.
    unsafe {
        asm!("msr ttbr0_el1, {}", "isb", "tlbi vmalle1", "dsb ish", "isb", in(reg) empty_user_root());
    }
    gic::init();
}

pub(crate) mod intc {
    pub(crate) fn claimable(irq: u32) -> bool {
        (32..1020).contains(&irq) // SPIs; PPIs/SGIs belong to SBF
    }
    pub(crate) fn enable(irq: u32) {
        super::gic::enable(irq, true)
    }
    pub(crate) fn disable(irq: u32) {
        super::gic::enable(irq, false)
    }
    pub(crate) fn set_edge(irq: u32, edge: bool) {
        super::gic::set_edge(irq, edge)
    }
}

pub(crate) mod timer {
    use super::*;

    static HZ: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn init(tick_hz: u64) -> u64 {
        let hz = super::cpu::counter_hz();
        HZ.store(hz, Ordering::Relaxed);
        arm(1_000_000 / tick_hz);
        // SAFETY: enables the EL1 virtual timer; its PPI has a handler.
        unsafe { asm!("msr cntv_ctl_el0, {}", in(reg) 1u64) };
        gic::enable(TIMER_INTID, true);
        hz
    }

    /// The next timer interrupt, `us` from now (at most a time slice).
    pub(crate) fn arm(us: u64) {
        let n = (us * HZ.load(Ordering::Relaxed)).div_ceil(1_000_000);
        // SAFETY: programs the next timer deadline; SBF owns the timer.
        unsafe { asm!("msr cntv_tval_el0, {}", "isb", in(reg) n) };
    }
}

/// # Safety
/// See `crate::task::reschedule`.
pub(crate) unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded to caller.
    unsafe { sbf_switch(save, load) }
}

/// Trap frames live on task stacks, so we can switch right here.
pub(crate) fn request_switch() {
    crate::trap::preempt_now();
}

/// # Safety
/// `[top - 96, top)` must be writable memory owned by the new task.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let sp = (top & !0xF) - 96;
    let p = sp as *mut u64;
    // SAFETY: caller guarantees the 12 words below top are ours.
    unsafe {
        for i in 0..12 {
            p.add(i).write(0);
        }
        p.write(arg as u64); // x19
        p.add(11).write(sbf_task_trampoline as unsafe extern "C" fn() as usize as u64); // x30
    }
    sp
}
