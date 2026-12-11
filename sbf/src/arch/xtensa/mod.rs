//! Xtensa arch backend (TRUSTED) for Sunbeam-M on the ESP32-S3.
//!
//! Xtensa LX7, core 0 only (core 1 stays parked), CALL0 ABI, entered from
//! the ESP-IDF 2nd-stage bootloader. Code runs from internal SRAM (IRAM),
//! data from the same SRAM through its data-bus alias (see
//! linker/esp32s3.ld). Exceptions and level-1 interrupts share one entry
//! (entry.s); trap frames live on task stacks, so preemption switches
//! inline as on RISC-V. Static board file below (no device tree).

pub(crate) mod cpu;
#[path = "../riscv/console.rs"]
pub(crate) mod console;

use super::esp_common::{rd, systimer, wr};
use crate::platform::{BootData, DeviceDesc, DeviceKind, MemKind, RegSpace};
use crate::trap;
use core::sync::atomic::{AtomicU32, Ordering};

core::arch::global_asm!(include_str!("entry.s"));

pub(crate) const NAME: &str = "xtensa";
pub(crate) const MAX_PHYS: u64 = 1 << 32;
/// Physical addresses are kernel pointers here (no MMU).
pub(crate) const PHYS_OFFSET: usize = 0;

/// Board file: every ESP32-S3 board (XIAO ESP32S3, WROOM-1 N16R8 DevKit).
/// Base addresses and interrupt sources from Espressif's esp32s3 PAC 0.38.
mod board {
    pub(crate) const NAME: &str = "ESP32-S3 (XIAO ESP32S3 / WROOM-1 DevKit)";
    pub(crate) const UART0: u64 = 0x6000_0000;
    pub(crate) const USB_SERIAL_JTAG: u64 = 0x6003_8000;
    pub(crate) const RTC_CNTL: usize = 0x6000_8000;
    pub(crate) const TIMG0: usize = 0x6001_F000;
    pub(crate) const TIMG1: usize = 0x6002_0000;
    /// Interrupt matrix, core 0: one map register per source.
    pub(crate) const INTC: usize = 0x600C_2000;
    pub(crate) const SRC_UART0: u32 = 27;
    pub(crate) const SRC_SYSTIMER_TARGET0: u32 = 57;
    pub(crate) const SRC_USB_SERIAL_JTAG: u32 = 96;
    pub(crate) const NUM_SOURCES: u32 = 99;
    /// Internal SRAM1 on the data bus. The image is loaded at its bottom
    /// (code through the IRAM alias); the region above DRAM_END is left to
    /// the bootloader and ROM, as on the C3.
    pub(crate) const DRAM_BASE: u64 = 0x3FC8_8000;
    pub(crate) const DRAM_END: u64 = 0x3FCD_B000;
}

/// CPU interrupt lines that are level-1 and level-triggered on the
/// ESP32-S3 core (the others are edge, internal or higher-priority).
const LINES: [u32; 12] = [0, 1, 2, 3, 4, 5, 8, 9, 12, 13, 17, 18];
/// Line of the system tick.
const TICK_LINE: u32 = 1;
/// Unused sources are mapped here: line 6 is the core-internal CCOMPARE0
/// timer line, so a matrix source on it never fires (ESP-IDF does the same,
/// INT_MUX_DISABLED_INTNO).
const PARKED: u32 = 6;

unsafe extern "C" {
    fn sbf_switch(save_sp: *mut usize, load_sp: usize);
    fn sbf_task_trampoline();
    fn sbf_xt_pending() -> u32;
    fn sbf_xt_intenable_set(lines: u32);
    fn sbf_xt_intenable_clear(lines: u32);
}

/// The bootloader leaves the RTC watchdog, the super watchdog and the
/// TIMG0 flash-boot watchdog armed; they would reset us within seconds.
fn disable_watchdogs() {
    use board::*;
    // SAFETY: watchdog registers, written once at boot with the unlock
    // keys and sequences esp-hal uses; S3 offsets from the PAC.
    unsafe {
        wr(RTC_CNTL + 0xB0, 0x50D8_3AA1); // WDTWPROTECT unlock
        wr(RTC_CNTL + 0x98, 0); // WDTCONFIG0: off, no flash-boot mode
        wr(RTC_CNTL + 0xB0, 0);
        wr(RTC_CNTL + 0xB8, 0x8F1D_312A); // SWD_WPROTECT unlock
        wr(RTC_CNTL + 0xB4, rd(RTC_CNTL + 0xB4) | 1 << 31); // SWD_AUTO_FEED_EN
        wr(RTC_CNTL + 0xB8, 0);
        for tg in [TIMG0, TIMG1] {
            wr(tg + 0x64, 0x50D8_3AA1); // WDTWPROTECT unlock
            let c = rd(tg + 0x48) & !(1 << 31 | 1 << 14); // WDT_EN, FLASHBOOT_MOD_EN
            wr(tg + 0x48, c | 1 << 22); // WDT_CONF_UPDATE_EN latches it
            wr(tg + 0x64, 0);
        }
    }
}

// SAFETY: unique symbol name, called once by _start on core 0.
#[unsafe(no_mangle)]
extern "C" fn sbf_xt_entry() -> ! {
    disable_watchdogs();
    systimer::start();
    let entry = systimer::cycles();
    let mut b = BootData::empty();
    b.loader = "ESP-IDF 2nd-stage bootloader";
    b.board = board::NAME;
    b.add_region(board::DRAM_BASE, board::DRAM_END - board::DRAM_BASE, MemKind::Usable);
    let uart = DeviceDesc {
        kind: DeviceKind::EspUart,
        regs: RegSpace::Mmio { base: board::UART0, len: 0x84 },
        irq: Some(board::SRC_UART0),
        reg_shift: 0,
    };
    console::early_init_esp(&uart);
    b.early_console = b.add_device(uart);
    b.add_device(DeviceDesc {
        kind: DeviceKind::EspUsbSerialJtag,
        regs: RegSpace::Mmio { base: board::USB_SERIAL_JTAG, len: 0x84 },
        irq: Some(board::SRC_USB_SERIAL_JTAG),
        reg_shift: 0,
    });
    crate::entry::start(b, entry)
}

/// Saved by entry.s: a0-a15 (a1 = interrupted sp), then special registers.
#[repr(C)]
struct Frame {
    a: [u32; 16],
    pc: u32,
    ps: u32,
    sar: u32,
    lbeg: u32,
    lend: u32,
    lcount: u32,
    exccause: u32,
    excvaddr: u32,
}

const EXCCAUSE_SYSCALL: u32 = 1;
const EXCCAUSE_LEVEL1_INTERRUPT: u32 = 4;

// SAFETY: unique symbol name, called only by sbf_xt_exc_entry with the
// frame it just pushed, interrupts masked, exception mode left.
#[unsafe(no_mangle)]
extern "C" fn sbf_xt_exception(f: &mut Frame) {
    trap::enter();
    match f.exccause {
        EXCCAUSE_LEVEL1_INTERRUPT => {
            // SAFETY: reads INTERRUPT and INTENABLE; no side effects.
            let mut pending = unsafe { sbf_xt_pending() };
            while pending != 0 {
                let line = pending.trailing_zeros();
                pending &= pending - 1;
                interrupt(line);
            }
            trap::exit();
            trap::preempt_point(); // may switch tasks; we resume here later
        }
        EXCCAUSE_SYSCALL => {
            crate::kprintln!("[sbf] debug exception (syscall) at pc={:#x}, resuming", f.pc);
            f.pc += 3; // SYSCALL is a 3-byte instruction
            trap::exit();
        }
        cause => panic!(
            "CPU exception {} at pc={:#x} vaddr={:#x} sp={:#x}",
            cause, f.pc, f.excvaddr, f.a[1]
        ),
    }
}

// SAFETY: unique symbol name, called only by sbf_xt_fatal_entry.
#[unsafe(no_mangle)]
extern "C" fn sbf_xt_fatal(vector: u32, epc1: u32, cause: u32, vaddr: u32) -> ! {
    panic!("unexpected exception vector {:#x}: epc1={:#x} cause={} vaddr={:#x}", vector, epc1, cause, vaddr);
}

/// CPU line -> interrupt-matrix source (0 = unused).
static LINE_SOURCE: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];

fn interrupt(line: u32) {
    let source = LINE_SOURCE[line as usize].load(Ordering::Relaxed);
    if source == board::SRC_SYSTIMER_TARGET0 {
        systimer::ack();
        trap::tick();
    } else if source != 0 {
        trap::irq(source);
    }
}

/// Maps `source` to a free level-1 line (or the one it already has) and
/// enables the line.
fn route(source: u32, line: Option<u32>) -> Option<u32> {
    let line = line.or_else(|| {
        LINES.iter().copied().filter(|&l| l != TICK_LINE).find(|&l| {
            let s = LINE_SOURCE[l as usize].load(Ordering::Relaxed);
            s == source || s == 0
        })
    })?;
    LINE_SOURCE[line as usize].store(source, Ordering::Relaxed);
    // SAFETY: interrupt matrix owned by SBF: map the source to the line;
    // INTENABLE is updated with interrupts masked by our callers.
    unsafe {
        wr(board::INTC + 4 * source as usize, line);
        sbf_xt_intenable_set(1 << line);
    }
    Some(line)
}

pub(crate) fn init_cpu() {
    // Park every source: after reset they all point at line 0, which we
    // hand out to drivers.
    for s in 0..board::NUM_SOURCES {
        // SAFETY: interrupt matrix owned by SBF; see PARKED.
        unsafe { wr(board::INTC + 4 * s as usize, PARKED) };
    }
}

pub(crate) mod intc {
    use super::*;

    pub(crate) fn claimable(irq: u32) -> bool {
        irq < board::NUM_SOURCES && irq != board::SRC_SYSTIMER_TARGET0
    }

    pub(crate) fn enable(irq: u32) {
        route(irq, None);
    }

    pub(crate) fn disable(irq: u32) {
        if let Some(l) = LINES.iter().find(|&&l| LINE_SOURCE[l as usize].load(Ordering::Relaxed) == irq) {
            // SAFETY: masking a line has no other effect.
            unsafe { sbf_xt_intenable_clear(1 << l) };
        }
        // SAFETY: parking a source (see PARKED) only masks it.
        unsafe { wr(board::INTC + 4 * irq as usize, PARKED) };
    }
}

pub(crate) mod timer {
    use super::*;

    pub(crate) fn init(tick_hz: u64) -> u64 {
        systimer::start_periodic(tick_hz);
        route(board::SRC_SYSTIMER_TARGET0, Some(TICK_LINE));
        systimer::HZ
    }

    pub(crate) fn cycles() -> u64 {
        systimer::cycles()
    }
}

pub(crate) mod power {
    use super::*;

    /// No power-off on an MCU: park the core.
    pub(crate) fn shutdown() -> ! {
        super::cpu::halt_forever()
    }

    pub(crate) fn reset() -> ! {
        // SAFETY: RTC_CNTL OPTIONS0.SW_SYS_RST (bit 31) resets the chip.
        unsafe { wr(board::RTC_CNTL, rd(board::RTC_CNTL) | 1 << 31) };
        super::cpu::halt_forever()
    }

    pub(crate) fn panic_exit() -> ! {
        super::cpu::halt_forever()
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

/// Initial frame popped by sbf_switch: a0 = trampoline, a12 = arg.
///
/// # Safety
/// `[top - 32, top)` must be writable memory owned by the new task.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let sp = (top & !0xF) - 32;
    let p = sp as *mut usize;
    // SAFETY: caller guarantees the 8 words below top are ours.
    unsafe {
        for i in 0..8 {
            p.add(i).write(0);
        }
        p.write(sbf_task_trampoline as unsafe extern "C" fn() as usize); // a0
        p.add(1).write(arg); // a12
    }
    sp
}

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Data-bus range of the kernel image, including the data-bus alias of
/// the code in IRAM (linker-script symbols; only addresses are taken).
pub(crate) fn kernel_image() -> (usize, usize) {
    (core::ptr::addr_of!(__kernel_start) as usize, core::ptr::addr_of!(__kernel_end) as usize)
}

/// Device memory outside the direct map cannot be reached here.
pub(crate) fn map_device_window(pa: u64, len: u64) -> bool {
    pa.checked_add(len).is_some_and(|e| e <= MAX_PHYS)
}
