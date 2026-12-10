//! Pieces shared by the Espressif chips (TRUSTED): the ESP-IDF application
//! descriptor and the SYSTIMER, which are identical on the ESP32-C3
//! (RISC-V) and the ESP32-S3 (Xtensa). Register offsets were checked
//! against Espressif's esp32c3 PAC 0.35 and esp32s3 PAC 0.38.

/// ESP-IDF application descriptor (esp_app_desc_t, 256 bytes). The
/// bootloader and espflash require it at the start of the flash data.
#[repr(C)]
pub(crate) struct AppDesc {
    magic: u32,
    secure_version: u32,
    reserv1: [u32; 2],
    version: [u8; 32],
    project_name: [u8; 32],
    time: [u8; 16],
    date: [u8; 16],
    idf_ver: [u8; 32],
    app_elf_sha256: [u8; 32],
    min_efuse_blk_rev_full: u16,
    max_efuse_blk_rev_full: u16,
    mmu_page_size: u8,
    reserv3: [u8; 3],
    reserv2: [u32; 18],
}

const fn field<const N: usize>(s: &str) -> [u8; N] {
    let b = s.as_bytes();
    let mut out = [0u8; N];
    let mut i = 0;
    while i < b.len() && i < N - 1 {
        out[i] = b[i];
        i += 1;
    }
    out
}

// SAFETY: unique symbol name; a plain data structure placed where the
// bootloader and espflash look for it. Never read by the kernel.
#[unsafe(no_mangle)]
#[used]
#[unsafe(link_section = ".flash.appdesc")]
static esp_app_desc: AppDesc = AppDesc {
    magic: 0xABCD_5432,
    secure_version: 0,
    reserv1: [0; 2],
    version: field(env!("CARGO_PKG_VERSION")),
    project_name: field("sunbeam-m"),
    time: field("00:00:00"),
    date: field("2026-12-10"),
    idf_ver: field("sunbeam (no IDF)"),
    app_elf_sha256: [0; 32], // filled in by espflash
    min_efuse_blk_rev_full: 0,
    max_efuse_blk_rev_full: u16::MAX,
    mmu_page_size: 16, // 64 KiB flash MMU pages
    reserv3: [0; 3],
    reserv2: [0; 18],
};

/// # Safety
/// `addr` must be a peripheral register SBF owns.
pub(crate) unsafe fn wr(addr: usize, v: u32) {
    // SAFETY: forwarded to caller.
    unsafe { (addr as *mut u32).write_volatile(v) }
}

/// # Safety
/// See [`wr`].
pub(crate) unsafe fn rd(addr: usize) -> u32 {
    // SAFETY: forwarded to caller.
    unsafe { (addr as *const u32).read_volatile() }
}

/// SYSTIMER: unit 0 is the 52-bit system counter, target 0 the tick.
pub(crate) mod systimer {
    use super::{rd, wr};

    const BASE: usize = 0x6002_3000;
    /// Counts at 16 MHz (XTAL 40 MHz * 2/5) on both chips.
    pub(crate) const HZ: u64 = 16_000_000;

    /// Turns on the register clock and unit 0 (the counter).
    pub(crate) fn start() {
        // SAFETY: SYSTIMER owned by SBF: CLK_EN and TIMER_UNIT0_WORK_EN.
        unsafe { wr(BASE, rd(BASE) | 1 << 31 | 1 << 30) };
    }

    /// Target 0 in period mode on unit 0, interrupt enabled.
    pub(crate) fn start_periodic(tick_hz: u64) {
        let period = (HZ / tick_hz) as u32 & 0x03FF_FFFF;
        // SAFETY: SYSTIMER owned by SBF: set the period with period mode
        // off, then on; load it, enable the comparator and its interrupt.
        unsafe {
            wr(BASE + 0x34, period); // TARGET0_CONF
            wr(BASE + 0x34, period | 1 << 30);
            wr(BASE + 0x50, 1); // COMP0_LOAD
            wr(BASE, rd(BASE) | 1 << 24); // TARGET0_WORK_EN
            wr(BASE + 0x6C, 1); // INT_CLR
            wr(BASE + 0x64, rd(BASE + 0x64) | 1); // INT_ENA target 0
        }
    }

    /// Acknowledges the target-0 interrupt.
    pub(crate) fn ack() {
        // SAFETY: INT_CLR only clears the target-0 interrupt flag.
        unsafe { wr(BASE + 0x6C, 1) };
    }

    /// Unit 0 counter value.
    pub(crate) fn cycles() -> u64 {
        // SAFETY: UPDATE latches the counter into VALUE_HI/LO; VALUE_VALID
        // says the latch is done. No other effects.
        unsafe {
            wr(BASE + 0x04, 1 << 30);
            let mut n = 0;
            while rd(BASE + 0x04) & (1 << 29) == 0 && n < 1000 {
                n += 1;
            }
            ((rd(BASE + 0x40) as u64 & 0xF_FFFF) << 32) | rd(BASE + 0x44) as u64
        }
    }
}
