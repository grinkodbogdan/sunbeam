//! 8254 PIT: TSC calibration and the one-shot timer (TRUSTED).

use super::cpu::{cycles as rdtsc, inb, outb};

const PIT_HZ: u64 = 1_193_182;

/// Measures TSC frequency against PIT channel 2 over a 2 ms window.
pub(crate) fn calibrate_tsc() -> u64 {
    const WINDOW_DIV: u64 = 500; // 1/500 s = 2 ms
    let latch = (PIT_HZ / WINDOW_DIV) as u16;
    // SAFETY: SBF owns the PIT and port 0x61 gate bits during boot.
    let (t0, t1) = unsafe {
        let gate = inb(0x61);
        outb(0x61, (gate & !0x02) | 0x01); // gate ch2 on, speaker off
        outb(0x43, 0xB0); // ch2, lo/hi byte, mode 0
        outb(0x42, latch as u8);
        outb(0x42, (latch >> 8) as u8);
        let t0 = rdtsc();
        let mut spins: u64 = 0;
        while inb(0x61) & 0x20 == 0 && spins < 50_000_000 {
            spins += 1;
        }
        let t1 = rdtsc();
        outb(0x61, gate);
        (t0, t1)
    };
    let hz = (t1 - t0) * WINDOW_DIV;
    if hz == 0 { 1_000_000_000 } else { hz }
}

/// One interrupt `us` from now (at most ~54 ms: a 16-bit count).
pub(crate) fn arm(us: u64) {
    let n = (us * PIT_HZ).div_ceil(1_000_000).clamp(2, 0xFFFF) as u16;
    // SAFETY: SBF owns the PIT.
    unsafe {
        outb(0x43, 0x30); // ch0, lo/hi, mode 0: interrupt on terminal count
        outb(0x40, n as u8);
        outb(0x40, (n >> 8) as u8);
    }
}
