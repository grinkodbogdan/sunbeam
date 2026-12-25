//! QEMU `virt` machine (TRUSTED): device tree, PLIC, SBI timer (RV64,
//! S-mode) or CLINT (RV32, M-mode), SBI / test-finisher power control.

use super::cpu;
use crate::fdt::Fdt;
use crate::platform::{BootData, DeviceKind};
use core::sync::atomic::{AtomicUsize, Ordering};

#[path = "chip_virt_plic.rs"]
mod plic;
#[path = "chip_virt_power.rs"]
pub(crate) mod power;

#[cfg(target_arch = "riscv64")]
mod m {
    pub(crate) const IE_TIMER: usize = 1 << 5; // STIE
    pub(crate) const IE_EXT: usize = 1 << 9; // SEIE
    pub(crate) const CAUSE_TIMER: usize = 5;
    pub(crate) const CAUSE_EXT: usize = 9;
    pub(crate) const PLIC_CONTEXT: usize = 1; // hart 0, S-mode
    pub(crate) const LOADER: &str = "OpenSBI + device tree";
    pub(crate) const CPU: &str = "RV64IMAC hart (S-mode)";
}
#[cfg(target_arch = "riscv32")]
mod m {
    pub(crate) const IE_TIMER: usize = 1 << 7; // MTIE
    pub(crate) const IE_EXT: usize = 1 << 11; // MEIE
    pub(crate) const CAUSE_TIMER: usize = 7;
    pub(crate) const CAUSE_EXT: usize = 11;
    pub(crate) const PLIC_CONTEXT: usize = 0; // hart 0, M-mode
    pub(crate) const LOADER: &str = "bare M-mode + device tree";
    pub(crate) const CPU: &str = "RV32IMAC hart (M-mode)";
}
pub(crate) use m::{CPU, PLIC_CONTEXT};

pub(crate) fn boot(dtb: usize, entry_time: u64) -> (BootData, u64) {
    let mut b = BootData::empty();
    b.loader = m::LOADER;
    b.board = "QEMU virt";
    // SAFETY: the firmware (OpenSBI, or QEMU's reset stub in M-mode)
    // passes the address of a valid device tree in a1.
    let fdt = unsafe { Fdt::from_addr(dtb) };
    let found = fdt.is_some();
    if let Some(f) = fdt {
        f.fill(&mut b);
    }
    if let Some((i, d)) = b.first_device(|d| d.kind == DeviceKind::Uart16550) {
        super::console::early_init_16550(&d);
        b.early_console = Some(i);
    }
    if !found {
        panic!("no device tree from firmware");
    }
    (b, entry_time)
}

pub(crate) fn init_cpu() {
    plic::init();
    cpu::set_ie(m::IE_EXT);
}

pub(crate) fn interrupt(code: usize) {
    match code {
        m::CAUSE_TIMER => {
            #[cfg(target_arch = "riscv32")]
            timer::rearm();
            crate::trap::tick();
        }
        m::CAUSE_EXT => {
            while let Some(src) = plic::claim() {
                crate::trap::irq(src);
                plic::complete(src);
            }
        }
        _ => {}
    }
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

    #[cfg(target_arch = "riscv32")]
    static INTERVAL: AtomicUsize = AtomicUsize::new(0);
    #[cfg(target_arch = "riscv64")]
    static HZ: AtomicUsize = AtomicUsize::new(0);
    #[cfg(target_arch = "riscv32")]
    static CLINT: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn init(tick_hz: u64) -> u64 {
        let hz = crate::platform::with(|b| b.timebase_hz).max(1);
        #[cfg(target_arch = "riscv32")]
        INTERVAL.store((hz / tick_hz) as usize, Ordering::Relaxed);
        #[cfg(target_arch = "riscv64")]
        HZ.store(hz as usize, Ordering::Relaxed);
        #[cfg(target_arch = "riscv32")]
        {
            let base = crate::platform::with(|b| b.timer_base);
            assert!(base != 0, "no CLINT in the device tree");
            CLINT.store(base as usize, Ordering::Relaxed);
        }
        set_deadline(cycles() + hz / tick_hz);
        cpu::set_ie(m::IE_TIMER);
        hz
    }

    #[cfg(target_arch = "riscv32")]
    pub(crate) fn rearm() {
        set_deadline(cycles() + INTERVAL.load(Ordering::Relaxed) as u64);
    }

    /// The next timer interrupt, `us` from now.
    #[cfg(target_arch = "riscv64")]
    pub(crate) fn arm(us: u64) {
        set_deadline(cycles() + (us * HZ.load(Ordering::Relaxed) as u64).div_ceil(1_000_000));
    }

    fn set_deadline(next: u64) {
        #[cfg(target_arch = "riscv64")]
        super::power::sbi_call(0x5449_4D45, 0, next as usize, 0);
        #[cfg(target_arch = "riscv32")]
        {
            let cmp = CLINT.load(Ordering::Relaxed) + 0x4000; // mtimecmp, hart 0
            // SAFETY: the CLINT is owned by SBF; the hi/lo/hi sequence avoids a
            // spurious early match while the 64-bit compare is half written.
            unsafe {
                ((cmp + 4) as *mut u32).write_volatile(u32::MAX);
                (cmp as *mut u32).write_volatile(next as u32);
                ((cmp + 4) as *mut u32).write_volatile((next >> 32) as u32);
            }
        }
    }

    /// The `time` CSR, `timebase-frequency` Hz.
    #[inline]
    pub(crate) fn cycles() -> u64 {
        #[cfg(target_arch = "riscv64")]
        {
            let t: u64;
            // SAFETY: reading the time CSR has no side effects.
            unsafe { core::arch::asm!("rdtime {0}", out(reg) t, options(nomem, nostack)) };
            t
        }
        #[cfg(target_arch = "riscv32")]
        loop {
            let (hi, lo, hi2): (u32, u32, u32);
            // SAFETY: reading the time CSRs has no side effects.
            unsafe {
                core::arch::asm!("rdtimeh {0}", "rdtime {1}", "rdtimeh {2}", out(reg) hi, out(reg) lo,
                                 out(reg) hi2, options(nomem, nostack))
            };
            if hi == hi2 {
                return ((hi as u64) << 32) | lo as u64;
            }
        }
    }
}
