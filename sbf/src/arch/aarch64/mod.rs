//! AArch64 arch backend (TRUSTED): phones and ARM boards.
//!
//! EL1, 4 GiB identity map with 1 GiB blocks (boot.s), GICv3, the
//! virtual generic timer, PL011 early console, PSCI power control.
//! Devices and the GIC come from the device tree.

pub(crate) mod console;
pub(crate) mod cpu;
mod gic;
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
pub(crate) const MAX_PHYS: u64 = 1 << 32;
/// Kernel virtual address of physical address 0 (TTBR1 direct map).
pub(crate) const PHYS_OFFSET: usize = 0xFFFF_FF80_0000_0000;

/// Virtual timer PPI.
const TIMER_INTID: u32 = 27;
/// QEMU virt puts the DTB at the base of RAM for non-Linux images.
const DTB_FALLBACK: usize = 0x4000_0000;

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
    let fdt = unsafe { Fdt::from_addr(dtb).or_else(|| Fdt::from_addr(DTB_FALLBACK)) };
    let found = fdt.is_some();
    if let Some(f) = fdt {
        f.fill(&mut b);
    }
    if let Some((i, d)) = b.first_device(|d| d.kind == DeviceKind::Pl011) {
        console::early_init(&d);
        b.early_console = Some(i);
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
            timer::rearm();
            trap::tick();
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
            user::preempt_from_user();
            return;
        }
        8 | 10 | 11 => {
            // synchronous exception (SVC, fault), FIQ or SError from EL0
            let (esr, far): (u64, u64);
            // SAFETY: reading the syndrome/fault-address registers has no side effects.
            unsafe { asm!("mrs {}, esr_el1", "mrs {}, far_el1", out(reg) esr, out(reg) far) };
            trap::exit();
            let reason = if kind == 8 && esr >> 26 == 0x15 { user::REASON_SYSCALL } else { user::REASON_EXCEPTION };
            user::exit_to_kernel(&f.words(), esr, far, reason)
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
    ".quad __kernel_start, __kernel_end, sbf_empty_l1, sbf_boot_l1",
);

unsafe extern "C" {
    static sbf_phys_symbols: [u64; 4];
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
    let l1 = crate::mem::phys_to_virt(phys_symbol(3)) as *mut u64;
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
}

pub(crate) mod timer {
    use super::*;

    static INTERVAL: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn init(tick_hz: u64) -> u64 {
        let hz: u64;
        // SAFETY: reading the counter frequency has no side effects.
        unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz) };
        INTERVAL.store(hz / tick_hz, Ordering::Relaxed);
        rearm();
        // SAFETY: enables the EL1 virtual timer; its PPI has a handler.
        unsafe { asm!("msr cntv_ctl_el0, {}", in(reg) 1u64) };
        gic::enable(TIMER_INTID, true);
        hz
    }

    pub(crate) fn rearm() {
        // SAFETY: programs the next timer deadline; SBF owns the timer.
        unsafe { asm!("msr cntv_tval_el0, {}", in(reg) INTERVAL.load(Ordering::Relaxed)) };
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
