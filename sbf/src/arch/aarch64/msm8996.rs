//! Qualcomm MSM8996 (Snapdragon 820/821) board support (TRUSTED): the
//! state Qualcomm's LK boot loader leaves the phone in, which no device
//! tree property describes. Found on a real Xiaomi Mi 5 by earlier ports
//! (rpiios, and the DragonFly arm64 port's boot log):
//!
//! * LK leaves the APSS watchdog running: unless it is stopped, the phone
//!   resets a few seconds into boot.
//! * LK leaves the panel on, scanning out its splash/fastboot screen. The
//!   buffer's address, stride and depth must be read back from the display
//!   controller (MDP); they differ between panels.
//! * The Mi 5's panels are command-mode ones: they show nothing new until
//!   each frame is sent with a "start" request.
//! * LK loads the boot image's ramdisk at 0x82a00000 whatever the header
//!   says; a ramdisk over ~10 MB reaches the splash buffer at 0x83401000,
//!   so the display gets a buffer of its own after the ramdisk.
//! * The secure firmware forbids GICR_WAKER (gic.rs skips it).
//! * Android's ramoops console zone at 0x92920000 survives a warm reset:
//!   the console is copied there, readable later from TWRP
//!   (/sys/fs/pstore/console-ramoops-0) when the screen shows nothing.

use crate::platform::BootData;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const WDT_EN: u64 = 0x08;

const MDP: u64 = 0x0090_1000;
const MDP_INTR_STATUS: u64 = MDP + 0x14;
const MDP_INTR_CLEAR: u64 = MDP + 0x18;
const PP0_DONE: u32 = 1 << 8;
const CTL0_LAYER0: u64 = 0x0090_2000;
const CTL0_OP: u64 = 0x0090_2014;
const CTL0_OP_CMD_MODE: u32 = 1 << 17;
const CTL0_FLUSH: u64 = 0x0090_2018;
const CTL0_START: u64 = 0x0090_201c;
const FLUSH_LM0: u32 = 1 << 6;
const FLUSH_CTL: u32 = 1 << 17;
const SSPP_SRC_SIZE: u64 = 0x00;
const SSPP_SRC0_ADDR: u64 = 0x14;
const SSPP_SRC_YSTRIDE: u64 = 0x24;
const SSPP_SRC_FORMAT: u64 = 0x30;

/// LK's splash reservation on the Mi 5 (downstream cont_splash_mem).
const SPLASH: (u64, u64) = (0x8340_1000, 0x023F_F000);
const RAMOOPS_ZONE: (u64, u64) = (0x9290_0000, 0x0010_0000);
const RAMOOPS_CONSOLE: u64 = 0x9292_0000;
const PRZ_DATA_MAX: usize = 0x8_0000 - 12;
const PRZ_SIG: u32 = 0x4347_4244; // "DBGC"

static CMD_MODE: AtomicBool = AtomicBool::new(false);
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static RAMLOG: AtomicUsize = AtomicUsize::new(0);

fn rd(pa: u64) -> u32 {
    // SAFETY: MSM8996 MMIO register below 1 GiB, inside the boot map's
    // device block; only reached when the device tree says MSM8996.
    unsafe { (crate::mem::phys_to_virt(pa as usize) as *const u32).read_volatile() }
}

fn wr(pa: u64, v: u32) {
    // SAFETY: as in rd.
    unsafe { (crate::mem::phys_to_virt(pa as usize) as *mut u32).write_volatile(v) }
}

fn dsb() {
    // SAFETY: barrier only.
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Right after the device tree is read, before anything is printed.
pub(crate) fn early(b: &mut BootData) {
    // First of all the watchdog, before it bites (the Mi 5's tree from
    // boards/mi5 names it; at 0x09830000 on every MSM8996).
    if b.wdt_base != 0 {
        wr(b.wdt_base + WDT_EN, 0);
        dsb();
    }
    b.add_reserved(RAMOOPS_ZONE.0, RAMOOPS_ZONE.1);
    // The phone's tree marks the ramoops zone no-map; the RAM log needs it
    // mapped (it is ordinary RAM that Android itself writes).
    b.keep_mapped = RAMOOPS_ZONE;
    b.add_reserved(SPLASH.0, SPLASH.1);
    probe_display(b);
    ramlog_init(b);
    // The display subsystem is only borrowed: a driver host's display
    // driver takes it over, and the console stops drawing then.
    crate::hw::lend(0x0090_0000, 0x0010_0000, release_display);
}

/// The framebuffer LK is scanning out: the first source pipe staged on
/// layer mixer 0 that has a buffer address.
fn probe_display(b: &mut BootData) {
    // (field in CTL0_LAYER0, pipe registers, its CTL0_FLUSH bit)
    const STAGES: [(u32, u64, u32); 5] = [
        (0, MDP + 0x4000, 1 << 0),   // VIG0
        (3, MDP + 0x6000, 1 << 1),   // VIG1
        (9, MDP + 0x14000, 1 << 3),  // RGB0
        (12, MDP + 0x16000, 1 << 4), // RGB1
        (18, MDP + 0x24000, 1 << 11), // DMA0
    ];
    CMD_MODE.store(rd(CTL0_OP) & CTL0_OP_CMD_MODE != 0, Ordering::Relaxed);
    let layer = rd(CTL0_LAYER0);
    let Some(&(_, pipe, flush)) = STAGES.iter().find(|&&(shift, p, _)| (layer >> shift) & 7 != 0 && rd(p + SSPP_SRC0_ADDR) != 0)
    else {
        return; // keep the device tree's simple-framebuffer, if any
    };
    let addr = rd(pipe + SSPP_SRC0_ADDR) as u64;
    let stride = rd(pipe + SSPP_SRC_YSTRIDE) & 0xFFFF;
    let bytes = ((rd(pipe + SSPP_SRC_FORMAT) >> 9) & 3) + 1;
    let size = rd(pipe + SSPP_SRC_SIZE);
    let (mut w, mut h) = (1080, 1920);
    if (size & 0xFFFF) >= 320 && (size >> 16) >= 320 && (size & 0xFFFF) * bytes <= stride {
        (w, h) = (size & 0xFFFF, size >> 16);
    }
    if !(bytes == 3 || bytes == 4) || stride < w * bytes {
        return;
    }
    let len = stride as u64 * h as u64;
    let mut base = addr;
    // Give the display its own buffer if the ramdisk reaches LK's.
    if let Some((s, e)) = b.initrd.filter(|&(s, e)| s < addr + len && addr < e) {
        let _ = s;
        let new = (e + 0xF_FFFF) & !0xF_FFFF;
        if new + len <= SPLASH.0 + SPLASH.1 {
            let va = crate::mem::phys_to_virt(new as usize);
            // SAFETY: inside LK's splash reservation (reserved above,
            // past the ramdisk), mapped normal memory in the boot map.
            unsafe { core::ptr::write_bytes(va as *mut u8, 0, len as usize) };
            super::cpu::clean_dcache(va, len as usize);
            wr(pipe + SSPP_SRC0_ADDR, new as u32);
            wr(CTL0_FLUSH, flush | FLUSH_LM0 | FLUSH_CTL);
            dsb();
            base = new;
        }
    }
    b.fb = Some(crate::fbcon::FbDesc { base, size: len, width: w, height: h, stride, bpp: bytes });
}

/// Sends the framebuffer to a command-mode panel. A transfer waits for the
/// panel's tearing signal (up to ~32 ms) and must not overlap the next
/// one, so wait for "ping-pong done", bounded in case it never comes.
pub(crate) fn refresh() {
    if !CMD_MODE.load(Ordering::Relaxed) {
        return;
    }
    let f = super::cpu::counter_hz();
    // A frame still in flight (the last wait timed out): let it finish
    // first; a second start mid-frame desynchronizes this panel.
    if IN_FLIGHT.load(Ordering::Relaxed) {
        let t0 = super::cpu::cycles();
        while rd(MDP_INTR_STATUS) & PP0_DONE == 0 && super::cpu::cycles() - t0 < f / 10 {}
    }
    wr(MDP_INTR_CLEAR, PP0_DONE);
    dsb();
    wr(CTL0_START, 1);
    let t0 = super::cpu::cycles();
    while rd(MDP_INTR_STATUS) & PP0_DONE == 0 && super::cpu::cycles() - t0 < f / 10 {}
    IN_FLIGHT.store(rd(MDP_INTR_STATUS) & PP0_DONE == 0, Ordering::Relaxed);
}

fn release_display() {
    CMD_MODE.store(false, Ordering::Relaxed);
    crate::fbcon::detach();
    crate::kprintln!("[sbf] display handed to a driver host; console on the RAM log only");
}

/// The previous boot's log is kept past the console zone, in the rest of
/// the ramoops reservation (384 KiB, unused by Android's console).
const LAST_AT: u64 = RAMOOPS_CONSOLE + 0x8_0000;
const LAST_MAX: usize = 0x5_0000;
static LAST: AtomicUsize = AtomicUsize::new(0);
static LAST_LEN: AtomicUsize = AtomicUsize::new(0);

/// The end of the previous boot's log, if the RAM log survived the reset.
pub fn last_log() -> &'static [u8] {
    let (va, n) = (LAST.load(Ordering::Acquire), LAST_LEN.load(Ordering::Acquire));
    if va == 0 {
        return &[];
    }
    // SAFETY: [va, va+n) is inside the reserved, mapped ramoops zone,
    // written once in ramlog_init before LAST is published.
    unsafe { core::slice::from_raw_parts(va as *const u8, n) }
}

fn ramlog_init(b: &BootData) {
    let ram = b.regions[..b.nregions]
        .iter()
        .any(|r| r.kind == crate::platform::MemKind::Usable && RAMOOPS_CONSOLE >= r.base && RAMOOPS_CONSOLE + 0x8_0000 <= r.base + r.len);
    if !ram {
        return;
    }
    let va = crate::mem::phys_to_virt(RAMOOPS_CONSOLE as usize);
    // SAFETY: the ramoops zone is RAM, reserved above, mapped normal; LAST
    // is written here once, single-threaded, before anything reads it.
    unsafe {
        // The previous boot's log (survives a warm reset): kept for
        // /proc/last_kmsg before this boot overwrites it.
        let hdr = va as *const u32;
        if hdr.read_volatile() == PRZ_SIG {
            // a ring (pstore's layout): `start` is the next write, `size`
            // how much is valid; the newest LAST_MAX bytes, oldest first
            let start = (hdr.add(1).read_volatile() as usize).min(PRZ_DATA_MAX);
            let size = (hdr.add(2).read_volatile() as usize).min(PRZ_DATA_MAX);
            let keep = size.min(LAST_MAX);
            let data = (va + 12) as *const u8;
            let dst = crate::mem::phys_to_virt(LAST_AT as usize) as *mut u8;
            let first = (start + PRZ_DATA_MAX - keep) % PRZ_DATA_MAX;
            for i in 0..keep {
                dst.add(i).write(data.add((first + i) % PRZ_DATA_MAX).read_volatile());
            }
            LAST_LEN.store(keep, Ordering::Release);
            LAST.store(dst as usize, Ordering::Release);
        }
        (va as *mut u32).add(1).write_volatile(0);
        (va as *mut u32).add(2).write_volatile(0);
        (va as *mut u32).write_volatile(PRZ_SIG);
    }
    super::cpu::clean_dcache(va, 12);
    RAMLOG.store(va, Ordering::Release);
}

/// Appends console output to the RAM log (Linux persistent_ram_buffer
/// layout: signature, write position, size, data). Keeps the start of
/// the boot when full. Callers serialize (console lock, or panic).
pub(crate) fn ramlog(bytes: &[u8]) {
    let va = RAMLOG.load(Ordering::Acquire);
    if va == 0 {
        return;
    }
    // A ring, as pstore's: once full, the oldest text goes, so the end
    // of a boot that hung is what survives the reset.
    // SAFETY: see ramlog_init; writes stay inside the 512 KiB zone.
    unsafe {
        let hdr = va as *mut u32;
        let mut pos = (hdr.add(1).read_volatile() as usize).min(PRZ_DATA_MAX - 1);
        let mut size = (hdr.add(2).read_volatile() as usize).min(PRZ_DATA_MAX);
        let data = (va + 12) as *mut u8;
        let from = pos;
        let mut wrapped = false;
        for &c in bytes {
            data.add(pos).write_volatile(c);
            pos += 1;
            if pos == PRZ_DATA_MAX {
                pos = 0;
                wrapped = true;
            }
            size = (size + 1).min(PRZ_DATA_MAX);
        }
        hdr.add(1).write_volatile(pos as u32);
        hdr.add(2).write_volatile(size as u32);
        super::cpu::clean_dcache(va, 12);
        if wrapped || pos < from {
            super::cpu::clean_dcache(va + 12 + from, PRZ_DATA_MAX - from);
            super::cpu::clean_dcache(va + 12, pos);
        } else {
            super::cpu::clean_dcache(va + 12 + from, pos - from);
        }
    }
}

/// This boot's RAM log so far (the kernel log, for /proc/sbflog).
pub fn current_log() -> alloc::vec::Vec<u8> {
    let va = RAMLOG.load(Ordering::Acquire);
    if va == 0 {
        return alloc::vec::Vec::new();
    }
    // SAFETY: see ramlog_init; reads stay inside the zone.
    unsafe {
        let start = ((va as *const u32).add(1).read_volatile() as usize).min(PRZ_DATA_MAX);
        let size = ((va as *const u32).add(2).read_volatile() as usize).min(PRZ_DATA_MAX);
        let data = core::slice::from_raw_parts((va + 12) as *const u8, PRZ_DATA_MAX);
        if size < PRZ_DATA_MAX {
            data[..start.min(size)].to_vec()
        } else {
            let mut v = data[start..].to_vec();
            v.extend_from_slice(&data[..start]);
            v
        }
    }
}
