//! AArch64 arch backend (TRUSTED): phones and ARM boards.
//!
//! EL1, 4 GiB identity map with 1 GiB blocks (boot.s), GICv3, the
//! virtual generic timer, PL011 early console, PSCI power control.
//! Devices and the GIC come from the device tree.

pub(crate) mod console;
pub(crate) mod cpu;
mod gic;
pub(crate) mod power;

use crate::fdt::Fdt;
use crate::platform::{BootData, DeviceKind};
use crate::trap;
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

core::arch::global_asm!(include_str!("boot.s"));
core::arch::global_asm!(include_str!("vectors.s"));
core::arch::global_asm!(include_str!("switch.s"));

pub(crate) const NAME: &str = "aarch64";
/// boot.s maps the first 4 GiB.
pub(crate) const MAX_PHYS: u64 = 1 << 32;
/// Physical addresses are kernel pointers here (no direct-map offset).
pub(crate) const PHYS_OFFSET: usize = 0;

/// Virtual timer PPI.
const TIMER_INTID: u32 = 27;
/// QEMU virt puts the DTB at the base of RAM for non-Linux images.
const DTB_FALLBACK: usize = 0x4000_0000;

unsafe extern "C" {
    fn oxf_switch(save_sp: *mut usize, load_sp: usize);
    fn oxf_task_trampoline();
}

// SAFETY: unique symbol name, called once by boot.s.
#[unsafe(no_mangle)]
extern "C" fn oxf_a64_entry(dtb: usize, entry_cycles: u64) -> ! {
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
    _pad: u64,
}

// SAFETY: unique symbol name, called only by oxf_a64_trap_common with the
// frame it just pushed.
#[unsafe(no_mangle)]
extern "C" fn oxf_a64_trap(kind: u64, f: &mut Frame) {
    trap::enter();
    match kind {
        5 => {
            // IRQ, current EL with SP_ELx
            while let Some(intid) = gic::ack() {
                if intid == TIMER_INTID {
                    timer::rearm();
                    trap::tick();
                } else {
                    trap::irq(intid);
                }
                gic::eoi(intid);
            }
            trap::exit();
            trap::preempt_point(); // may switch tasks; we resume here later
            return;
        }
        4 => {
            let esr: u64;
            // SAFETY: reading the syndrome register has no side effects.
            unsafe { asm!("mrs {}, esr_el1", out(reg) esr) };
            if esr >> 26 == 0x3C {
                crate::kprintln!("[oxf] breakpoint at pc={:#x}, resuming", f.elr);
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

pub(crate) fn init_cpu() {
    gic::init();
}

pub(crate) mod intc {
    pub(crate) fn claimable(irq: u32) -> bool {
        (32..1020).contains(&irq) // SPIs; PPIs/SGIs belong to OXF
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
        // SAFETY: programs the next timer deadline; OXF owns the timer.
        unsafe { asm!("msr cntv_tval_el0, {}", in(reg) INTERVAL.load(Ordering::Relaxed)) };
    }
}

/// # Safety
/// See `crate::task::reschedule`.
pub(crate) unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded to caller.
    unsafe { oxf_switch(save, load) }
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
        p.add(11).write(oxf_task_trampoline as unsafe extern "C" fn() as usize as u64); // x30
    }
    sp
}
