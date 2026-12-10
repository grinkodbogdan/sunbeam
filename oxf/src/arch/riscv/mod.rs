//! RISC-V arch backend (TRUSTED).
//!
//! * RV64: supervisor mode under OpenSBI (Oxide, full profile). Timer via
//!   SBI, external interrupts via the PLIC S-mode context.
//! * RV32: machine mode with no firmware (Oxide-M). Timer via the CLINT,
//!   external interrupts via the PLIC M-mode context.
//!
//! Both run with translation off (satp = 0 / M-mode): physical addresses
//! are kernel pointers. Sv39/Sv48 paging arrives with VmSpace.

pub(crate) mod console;
pub(crate) mod cpu;
mod plic;
pub(crate) mod power;

use crate::fdt::Fdt;
use crate::platform::{BootData, DeviceKind};
use crate::trap;
use core::sync::atomic::{AtomicUsize, Ordering};

// One assembly unit: the mode header defines macros used by all three.
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(concat!(
    include_str!("rv64s.inc"), include_str!("boot.s"), include_str!("trap.s"), include_str!("switch.s")
));
#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(concat!(
    include_str!("rv32m.inc"), include_str!("boot.s"), include_str!("trap.s"), include_str!("switch.s")
));

/// CSR name for the current privilege mode: `xcsr!("status")` is
/// `sstatus` on RV64 (S-mode) and `mstatus` on RV32 (M-mode).
#[cfg(target_arch = "riscv64")]
macro_rules! xcsr {
    ($n:literal) => {
        concat!("s", $n)
    };
}
#[cfg(target_arch = "riscv32")]
macro_rules! xcsr {
    ($n:literal) => {
        concat!("m", $n)
    };
}
pub(crate) use xcsr;

#[cfg(target_arch = "riscv64")]
mod mode {
    pub(crate) const NAME: &str = "riscv64";
    pub(crate) const MAX_PHYS: u64 = 1 << 56;
    pub(crate) const STATUS_IE: usize = 1 << 1; // SIE
    pub(crate) const IE_TIMER: usize = 1 << 5; // STIE
    pub(crate) const IE_EXT: usize = 1 << 9; // SEIE
    pub(crate) const CAUSE_TIMER: usize = 5;
    pub(crate) const CAUSE_EXT: usize = 9;
    pub(crate) const PLIC_CONTEXT: usize = 1; // hart 0, S-mode
    pub(crate) const LOADER: &str = "OpenSBI + device tree";
    pub(crate) const CPU: &str = "RV64IMAC hart (S-mode)";
}
#[cfg(target_arch = "riscv32")]
mod mode {
    pub(crate) const NAME: &str = "riscv32";
    pub(crate) const MAX_PHYS: u64 = 1 << 32;
    pub(crate) const STATUS_IE: usize = 1 << 3; // MIE
    pub(crate) const IE_TIMER: usize = 1 << 7; // MTIE
    pub(crate) const IE_EXT: usize = 1 << 11; // MEIE
    pub(crate) const CAUSE_TIMER: usize = 7;
    pub(crate) const CAUSE_EXT: usize = 11;
    pub(crate) const PLIC_CONTEXT: usize = 0; // hart 0, M-mode
    pub(crate) const LOADER: &str = "bare M-mode + device tree";
    pub(crate) const CPU: &str = "RV32IMAC hart (M-mode)";
}
pub(crate) use mode::{MAX_PHYS, NAME};

unsafe extern "C" {
    fn oxf_switch(save_sp: *mut usize, load_sp: usize);
    fn oxf_task_trampoline();
}

// SAFETY: unique symbol name, called once by boot.s with the device tree
// pointer and the entry timer value.
#[unsafe(no_mangle)]
extern "C" fn oxf_rv_entry(dtb: usize, entry_time: usize) -> ! {
    let mut b = BootData::empty();
    b.loader = mode::LOADER;
    b.board = "QEMU virt";
    // SAFETY: the firmware (OpenSBI, or QEMU's reset stub in M-mode)
    // passes the address of a valid device tree in a1.
    let fdt = unsafe { Fdt::from_addr(dtb) };
    let found = fdt.is_some();
    if let Some(f) = fdt {
        f.fill(&mut b);
    }
    if let Some((i, d)) = b.first_device(|d| d.kind == DeviceKind::Uart16550) {
        console::early_init(&d);
        b.early_console = Some(i);
    }
    if !found {
        panic!("no device tree from firmware");
    }
    crate::entry::start(b, entry_time as u64)
}

#[repr(C)]
struct Frame {
    x: [usize; 32],
    epc: usize,
    status: usize,
}

// SAFETY: unique symbol name, called only by oxf_rv_trap_entry with the
// frame it just pushed.
#[unsafe(no_mangle)]
extern "C" fn oxf_rv_trap(f: &mut Frame) {
    let cause: usize;
    // SAFETY: reading the trap cause CSR has no side effects.
    unsafe { core::arch::asm!(concat!("csrr {0}, ", xcsr!("cause")), out(reg) cause) };
    let interrupt = cause >> (usize::BITS - 1) == 1;
    let code = cause & !(1 << (usize::BITS - 1));
    trap::enter();
    if interrupt {
        match code {
            mode::CAUSE_TIMER => {
                timer::rearm();
                trap::tick();
            }
            mode::CAUSE_EXT => {
                while let Some(src) = plic::claim() {
                    trap::irq(src);
                    plic::complete(src);
                }
            }
            _ => {}
        }
        trap::exit();
        trap::preempt_point(); // may switch tasks; we resume here later
        return;
    }
    if code == 3 {
        crate::kprintln!("[oxf] breakpoint at pc={:#x}, resuming", f.epc);
        // SAFETY: epc is the address of the ebreak we just executed.
        let low = unsafe { (f.epc as *const u16).read_volatile() };
        f.epc += if low & 3 == 3 { 4 } else { 2 };
        trap::exit();
        return;
    }
    let tval: usize;
    // SAFETY: reading the trap value CSR has no side effects.
    unsafe { core::arch::asm!(concat!("csrr {0}, ", xcsr!("tval")), out(reg) tval) };
    panic!("CPU exception {} at pc={:#x} tval={:#x} sp={:#x}", code, f.epc, tval, f.x[2]);
}

pub(crate) fn init_cpu() {
    plic::init();
    cpu::set_ie(mode::IE_EXT);
}

pub(crate) mod intc {
    pub(crate) fn claimable(irq: u32) -> bool {
        super::plic::present() && (1..128).contains(&irq)
    }
    pub(crate) fn enable(irq: u32) {
        super::plic::enable(irq, true)
    }
    pub(crate) fn disable(irq: u32) {
        super::plic::enable(irq, false)
    }
}

pub(crate) mod timer {
    use super::*;

    static INTERVAL: AtomicUsize = AtomicUsize::new(0);
    #[cfg(target_arch = "riscv32")]
    static CLINT: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn init(tick_hz: u64) -> u64 {
        let hz = crate::platform::with(|b| b.timebase_hz).max(1);
        INTERVAL.store((hz / tick_hz) as usize, Ordering::Relaxed);
        #[cfg(target_arch = "riscv32")]
        {
            let base = crate::platform::with(|b| b.timer_base);
            assert!(base != 0, "no CLINT in the device tree");
            CLINT.store(base as usize, Ordering::Relaxed);
        }
        rearm();
        cpu::set_ie(mode::IE_TIMER);
        hz
    }

    pub(crate) fn rearm() {
        let next = cpu::cycles() + INTERVAL.load(Ordering::Relaxed) as u64;
        #[cfg(target_arch = "riscv64")]
        super::power::sbi_call(0x5449_4D45, 0, next as usize, 0);
        #[cfg(target_arch = "riscv32")]
        {
            let cmp = CLINT.load(Ordering::Relaxed) + 0x4000; // mtimecmp, hart 0
            // SAFETY: the CLINT is owned by OXF; the hi/lo/hi sequence avoids a
            // spurious early match while the 64-bit compare is half written.
            unsafe {
                ((cmp + 4) as *mut u32).write_volatile(u32::MAX);
                (cmp as *mut u32).write_volatile(next as u32);
                ((cmp + 4) as *mut u32).write_volatile((next >> 32) as u32);
            }
        }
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
/// `[top - 16 words, top)` must be writable memory owned by the new task.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let sp = (top & !0xF) - 16 * core::mem::size_of::<usize>();
    let p = sp as *mut usize;
    // SAFETY: caller guarantees the 16 words below top are ours.
    unsafe {
        for i in 0..16 {
            p.add(i).write(0);
        }
        p.write(oxf_task_trampoline as unsafe extern "C" fn() as usize); // ra
        p.add(1).write(arg); // s0
    }
    sp
}
