//! ESP32-C3 (TRUSTED): RV32IMC, single core, M-mode, entered from the
//! ESP-IDF 2nd-stage bootloader with flash mapped through the cache
//! (code at 0x4200_0000, read-only data at 0x3C00_0000).
//!
//! Board file for every ESP32-C3 board (Seeed XIAO ESP32C3, DevKitM-1,
//! ...): the chip's RAM plus both console paths, UART0 and the native
//! USB Serial/JTAG port. Register offsets were checked against
//! Espressif's esp32c3 PAC 0.35 and esp-hal 1.3.

use super::super::esp_common::{rd, systimer, wr};
use crate::platform::{BootData, DeviceDesc, DeviceKind, MemKind, RegSpace};
use core::sync::atomic::{AtomicU32, Ordering};

pub(crate) const CPU: &str = "ESP32-C3 (RV32IMC, M-mode)";

const UART0: u64 = 0x6000_0000;
const USB_SERIAL_JTAG: u64 = 0x6004_3000;
const RTC_CNTL: usize = 0x6000_8000;
const TIMG0: usize = 0x6001_F000;
const TIMG1: usize = 0x6002_0000;
const INTC: usize = 0x600C_2000;

/// Interrupt-matrix source numbers.
const SRC_UART0: u32 = 21;
const SRC_USB_SERIAL_JTAG: u32 = 26;
const SRC_SYSTIMER_TARGET0: u32 = 37;
const NUM_SOURCES: u32 = 62;

/// Internal SRAM as seen on the data bus. The top 8 KiB stay with the ROM
/// (its .bss and stack, used by ROM routines and the bootloader).
const DRAM_BASE: u64 = 0x3FC8_0000;
const DRAM_END: u64 = 0x3FCD_E000;

/// The bootloader leaves the RTC watchdog, the super watchdog and the
/// TIMG0 flash-boot watchdog armed; they would reset us within seconds.
fn disable_watchdogs() {
    // SAFETY: watchdog registers, written once at boot with the unlock
    // keys and sequences esp-hal uses for this chip.
    unsafe {
        wr(RTC_CNTL + 0xA8, 0x50D8_3AA1); // WDTWPROTECT unlock
        wr(RTC_CNTL + 0x90, 0); // WDTCONFIG0: off, no flash-boot mode
        wr(RTC_CNTL + 0xA8, 0);
        wr(RTC_CNTL + 0xB0, 0x8F1D_312A); // SWD_WPROTECT unlock
        wr(RTC_CNTL + 0xAC, rd(RTC_CNTL + 0xAC) | 1 << 31); // SWD_AUTO_FEED_EN
        wr(RTC_CNTL + 0xB0, 0);
        for tg in [TIMG0, TIMG1] {
            wr(tg + 0x64, 0x50D8_3AA1); // WDTWPROTECT unlock
            let c = rd(tg + 0x48) & !(1 << 31 | 1 << 14); // WDT_EN, FLASHBOOT_MOD_EN
            wr(tg + 0x48, c | 1 << 22); // WDT_CONF_UPDATE_EN latches it
            wr(tg + 0x64, 0);
        }
    }
}

pub(crate) fn boot(_dtb: usize, _entry_time: u64) -> (BootData, u64) {
    disable_watchdogs();
    systimer::start();
    let entry = systimer::cycles();

    let mut b = BootData::empty();
    b.loader = "ESP-IDF 2nd-stage bootloader";
    b.board = "ESP32-C3 (XIAO ESP32C3 / DevKitM-1)";
    b.add_region(DRAM_BASE, DRAM_END - DRAM_BASE, MemKind::Usable);
    let uart = DeviceDesc {
        kind: DeviceKind::EspUart,
        regs: RegSpace::Mmio { base: UART0, len: 0x84 },
        irq: Some(SRC_UART0),
        reg_shift: 0,
    };
    super::console::early_init_esp(&uart);
    b.early_console = b.add_device(uart);
    b.add_device(DeviceDesc {
        kind: DeviceKind::EspUsbSerialJtag,
        regs: RegSpace::Mmio { base: USB_SERIAL_JTAG, len: 0x84 },
        irq: Some(SRC_USB_SERIAL_JTAG),
        reg_shift: 0,
    });
    (b, entry)
}

/// CPU interrupt line -> interrupt-matrix source (0 = unused). Line 1 is
/// the system timer; drivers get lines 2..31 in order of claiming.
static LINE_SOURCE: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];

fn route(source: u32) -> Option<u32> {
    let line = (1..32u32).find(|&l| {
        let s = LINE_SOURCE[l as usize].load(Ordering::Relaxed);
        s == source || s == 0
    })?;
    LINE_SOURCE[line as usize].store(source, Ordering::Relaxed);
    // SAFETY: interrupt matrix owned by SBF: map the source to the line,
    // level-triggered, priority 1, enabled.
    unsafe {
        wr(INTC + 4 * source as usize, line);
        wr(INTC + 0x114 + 4 * line as usize, 1);
        wr(INTC + 0x108, rd(INTC + 0x108) & !(1 << line));
        wr(INTC + 0x104, rd(INTC + 0x104) | 1 << line);
    }
    Some(line)
}

pub(crate) fn init_cpu() {
    // SAFETY: interrupt matrix owned by SBF: priority threshold 1 lets
    // every enabled line (priority 1) through.
    unsafe { wr(INTC + 0x194, 1) };
}

pub(crate) fn interrupt(line: usize) {
    let source = LINE_SOURCE.get(line).map(|s| s.load(Ordering::Relaxed)).unwrap_or(0);
    if source == SRC_SYSTIMER_TARGET0 {
        systimer::ack();
        crate::trap::tick();
    } else if source != 0 {
        crate::trap::irq(source);
    }
}

pub(crate) mod intc {
    use super::*;

    pub(crate) fn claimable(irq: u32) -> bool {
        irq < NUM_SOURCES && irq != SRC_SYSTIMER_TARGET0
    }

    pub(crate) fn enable(irq: u32) {
        route(irq);
    }

    pub(crate) fn disable(irq: u32) {
        // SAFETY: unmapping a source from the matrix only masks it.
        unsafe { wr(INTC + 4 * irq as usize, 0) };
    }
}

pub(crate) mod timer {
    use super::*;

    pub(crate) fn init(tick_hz: u64) -> u64 {
        systimer::start_periodic(tick_hz);
        LINE_SOURCE[1].store(SRC_SYSTIMER_TARGET0, Ordering::Relaxed);
        route(SRC_SYSTIMER_TARGET0);
        systimer::HZ
    }

    /// SYSTIMER unit 0 (52 bits at 16 MHz).
    pub(crate) fn cycles() -> u64 {
        systimer::cycles()
    }
}

pub(crate) mod power {
    use super::*;

    /// No power-off on an MCU: park the core.
    pub(crate) fn shutdown() -> ! {
        super::super::cpu::halt_forever()
    }

    pub(crate) fn reset() -> ! {
        // SAFETY: RTC_CNTL OPTIONS0.SW_SYS_RST (bit 31) resets the chip.
        unsafe { wr(RTC_CNTL, rd(RTC_CNTL) | 1 << 31) };
        super::super::cpu::halt_forever()
    }

    pub(crate) fn panic_exit() -> ! {
        super::super::cpu::halt_forever()
    }
}
