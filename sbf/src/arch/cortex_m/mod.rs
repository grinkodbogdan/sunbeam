//! Cortex-M (ARMv7-M) arch backend (TRUSTED) for Sunbeam-M.
//!
//! Board: Arm MPS2 AN386 (Cortex-M4), as emulated by QEMU. MCUs have no
//! device tree, so the board file below is the platform description
//! source (HW-1). NVIC, SysTick, PendSV-based switching, CMSDK UART.
//! The MPU (per-task stack guards) is the next Sunbeam-M item.

pub(crate) mod console;
pub(crate) mod cpu;
pub(crate) mod power;

use crate::platform::{BootData, DeviceDesc, DeviceKind, MemKind, RegSpace};
use crate::trap;
use core::sync::atomic::{AtomicU32, Ordering};

core::arch::global_asm!(include_str!("boot.s"));

pub(crate) const NAME: &str = "cortex-m";
pub(crate) const MAX_PHYS: u64 = 1 << 32;
/// Physical addresses are kernel pointers here (no direct-map offset).
pub(crate) const PHYS_OFFSET: usize = 0;

/// Board file: Arm MPS2 AN386.
mod board {
    pub(crate) const NAME: &str = "Arm MPS2 AN386";
    pub(crate) const RAM_BASE: u64 = 0x2000_0000;
    pub(crate) const RAM_SIZE: u64 = 4 << 20;
    pub(crate) const UART0: u64 = 0x4000_4000;
    pub(crate) const UART0_RX_IRQ: u32 = 0;
    pub(crate) const SYSCLK_HZ: u64 = 25_000_000;
    pub(crate) const NUM_IRQ: u32 = 32;
}

const SCB_ICSR: usize = 0xE000_ED04;
const SCB_SHPR2: usize = 0xE000_ED1C;
const SCB_SHPR3: usize = 0xE000_ED20;
const SCB_SHCSR: usize = 0xE000_ED24;
const NVIC_ISER: usize = 0xE000_E100;
const NVIC_ICER: usize = 0xE000_E180;
const NVIC_IPR: usize = 0xE000_E400;
const SYST_CSR: usize = 0xE000_E010;
const SYST_RVR: usize = 0xE000_E014;
const SYST_CVR: usize = 0xE000_E018;

/// # Safety
/// `addr` must be a System Control Space register SBF owns.
unsafe fn scs_write(addr: usize, v: u32) {
    // SAFETY: forwarded to caller.
    unsafe { (addr as *mut u32).write_volatile(v) }
}

/// # Safety
/// See [`scs_write`].
unsafe fn scs_read(addr: usize) -> u32 {
    // SAFETY: forwarded to caller.
    unsafe { (addr as *const u32).read_volatile() }
}

unsafe extern "C" {
    fn sbf_switch(save_sp: *mut usize, load_sp: usize);
    fn sbf_task_trampoline();
}

// SAFETY: unique symbol name, called once by the reset handler.
#[unsafe(no_mangle)]
extern "C" fn sbf_m_entry() -> ! {
    let mut b = BootData::empty();
    b.loader = "reset vector (no firmware)";
    b.board = board::NAME;
    b.add_region(board::RAM_BASE, board::RAM_SIZE, MemKind::Usable);
    let uart = DeviceDesc {
        kind: DeviceKind::CmsdkUart,
        regs: RegSpace::Mmio { base: board::UART0, len: 0x1000 },
        irq: Some(board::UART0_RX_IRQ),
        reg_shift: 0,
    };
    console::early_init(&uart);
    b.early_console = b.add_device(uart);
    crate::entry::start(b, 0)
}

pub(crate) fn init_cpu() {
    // SAFETY: boot-time SCB setup, interrupts disabled. PendSV gets the
    // lowest priority so switches happen only after all other handlers;
    // fault handlers are enabled for precise diagnostics.
    unsafe {
        scs_write(SCB_SHPR3, (0x40 << 24) | (0xFF << 16)); // SysTick 0x40, PendSV 0xFF
        scs_write(SCB_SHPR2, 0x40 << 24); // SVCall 0x40
        scs_write(SCB_SHCSR, scs_read(SCB_SHCSR) | (0b111 << 16));
    }
}

// SAFETY: unique symbol name, referenced only by the vector table.
#[unsafe(no_mangle)]
extern "C" fn sbf_m_systick() {
    timer::TICKS.fetch_add(1, Ordering::Relaxed);
    trap::enter();
    trap::tick();
    trap::exit();
    trap::preempt_point();
}

// SAFETY: unique symbol name, referenced only by the vector table.
#[unsafe(no_mangle)]
extern "C" fn sbf_m_irq() {
    let irq = cpu::ipsr().saturating_sub(16);
    trap::enter();
    trap::irq(irq);
    trap::exit();
    trap::preempt_point();
}

// SAFETY: unique symbol name, referenced only by the vector table.
#[unsafe(no_mangle)]
extern "C" fn sbf_m_svc() {
    trap::enter();
    crate::kprintln!("[sbf] SVC trap (Sunbeam-M debug exception), resuming");
    trap::exit();
}

// SAFETY: unique symbol name, called by sbf_m_fault with the stacked frame.
#[unsafe(no_mangle)]
extern "C" fn sbf_m_fault_rust(frame: *const u32, ipsr: u32) -> ! {
    // SAFETY: the hardware pushed an 8-word frame at `frame`; PC is word 6.
    let pc = unsafe { frame.add(6).read_volatile() };
    // SAFETY: CFSR/HFSR/MMFAR/BFAR are read-only status registers.
    let (cfsr, hfsr, bfar) = unsafe { (scs_read(0xE000_ED28), scs_read(0xE000_ED2C), scs_read(0xE000_ED38)) };
    panic!("CPU fault (exception {}) pc={:#x} CFSR={:#x} HFSR={:#x} BFAR={:#x}", ipsr, pc, cfsr, hfsr, bfar);
}

// SAFETY: unique symbol name, called only from sbf_m_pendsv with the
// outgoing task's saved stack pointer.
#[unsafe(no_mangle)]
extern "C" fn sbf_m_preempt(cur_sp: usize) -> usize {
    crate::task::preempt_from_exception(cur_sp)
}

pub(crate) mod intc {
    use super::*;

    pub(crate) fn claimable(irq: u32) -> bool {
        irq < board::NUM_IRQ
    }

    pub(crate) fn enable(irq: u32) {
        let n = irq as usize;
        // SAFETY: NVIC registers owned by SBF; irq < NUM_IRQ (claimable).
        unsafe {
            let ipr = NVIC_IPR + (n & !3);
            let sh = 8 * (n % 4);
            scs_write(ipr, (scs_read(ipr) & !(0xFF << sh)) | (0x40 << sh));
            scs_write(NVIC_ISER + 4 * (n / 32), 1 << (n % 32));
        }
    }

    pub(crate) fn disable(irq: u32) {
        let n = irq as usize;
        // SAFETY: NVIC registers owned by SBF.
        unsafe { scs_write(NVIC_ICER + 4 * (n / 32), 1 << (n % 32)) };
    }
}

pub(crate) mod timer {
    use super::*;

    pub(crate) static TICKS: AtomicU32 = AtomicU32::new(0);
    static RELOAD: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn init(tick_hz: u64) -> u64 {
        let reload = (board::SYSCLK_HZ / tick_hz - 1) as u32;
        RELOAD.store(reload, Ordering::Relaxed);
        // SAFETY: SBF owns SysTick; processor clock, interrupt on wrap.
        unsafe {
            scs_write(SYST_RVR, reload);
            scs_write(SYST_CVR, 0);
            scs_write(SYST_CSR, 0b111);
        }
        board::SYSCLK_HZ
    }

    /// SysTick-extended 64-bit cycle count (0 before the timer starts).
    pub(crate) fn cycles() -> u64 {
        let reload = RELOAD.load(Ordering::Relaxed) as u64;
        if reload == 0 {
            return 0;
        }
        loop {
            let t1 = TICKS.load(Ordering::Relaxed);
            // SAFETY: reading SysTick and ICSR has no side effects.
            let (cvr, pending) = unsafe { (scs_read(SYST_CVR) as u64, scs_read(SCB_ICSR) & (1 << 26) != 0) };
            let t2 = TICKS.load(Ordering::Relaxed);
            if t1 == t2 {
                let periods = t1 as u64 + pending as u64;
                return periods * (reload + 1) + (reload - cvr.min(reload));
            }
        }
    }
}

/// # Safety
/// See `crate::task::reschedule`.
pub(crate) unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded to caller.
    unsafe { sbf_switch(save, load) }
}

/// Preemption on Cortex-M always goes through PendSV.
pub(crate) fn request_switch() {
    // SAFETY: setting PENDSVSET only pends the switch exception.
    unsafe { scs_write(SCB_ICSR, 1 << 28) };
}

/// Initial frame: r4-r11, then the hardware exception frame that PendSV's
/// exception return pops (r0 = arg, pc = trampoline, Thumb xPSR).
///
/// # Safety
/// `[top - 64, top)` must be writable memory owned by the new task.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let sp = (top & !7) - 16 * 4;
    let p = sp as *mut u32;
    let pc = (sbf_task_trampoline as unsafe extern "C" fn() as usize as u32) & !1;
    let words: [u32; 16] = [0, 0, 0, 0, 0, 0, 0, 0, arg as u32, 0, 0, 0, 0, 0xFFFF_FFFF, pc, 0x0100_0000];
    for (i, w) in words.iter().enumerate() {
        // SAFETY: caller guarantees the 16 words below top are ours.
        unsafe { p.add(i).write(*w) };
    }
    sp
}

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Physical range of the kernel image (linker-script symbols; only their
/// addresses are taken).
pub(crate) fn kernel_image() -> (usize, usize) {
    (core::ptr::addr_of!(__kernel_start) as usize, core::ptr::addr_of!(__kernel_end) as usize)
}

/// Device memory outside the direct map cannot be reached here.
pub(crate) fn map_device_window(pa: u64, len: u64) -> bool {
    pa.checked_add(len).is_some_and(|e| e <= MAX_PHYS)
}
