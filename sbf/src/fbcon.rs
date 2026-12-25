//! Framebuffer console (TRUSTED): text on a framebuffer the boot loader
//! left running ("simple-framebuffer" in the device tree). On phones this
//! is the boot splash; it shows the boot log and panics when there is no
//! serial port to read them from. Lock-free (the panic path uses it);
//! callers serialize through the console lock.

use core::sync::atomic::{AtomicUsize, Ordering}; // loads and stores only
use crate::font;

#[derive(Clone, Copy, Debug)]
pub struct FbDesc {
    pub base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Bytes per pixel: 2 (r5g6b5), 3 (r8g8b8), 4 (a8r8g8b8 / x8r8g8b8).
    pub bpp: u32,
}

static VA: AtomicUsize = AtomicUsize::new(0);
static LEN: AtomicUsize = AtomicUsize::new(0);
static WIDTH: AtomicUsize = AtomicUsize::new(0);
static HEIGHT: AtomicUsize = AtomicUsize::new(0);
static STRIDE: AtomicUsize = AtomicUsize::new(0);
static BPP: AtomicUsize = AtomicUsize::new(0);
static COL: AtomicUsize = AtomicUsize::new(0);
static ROW: AtomicUsize = AtomicUsize::new(0);
/// 0: text, 1: after ESC, 2: inside an escape sequence (skipped).
static ESC: AtomicUsize = AtomicUsize::new(0);
/// 1: the console draws nothing (`quiet`, or a program owns the screen);
/// panics still do (`force`).
static QUIET: AtomicUsize = AtomicUsize::new(0);
static OWNED: AtomicUsize = AtomicUsize::new(0);
static DESC_BASE: AtomicUsize = AtomicUsize::new(0);

const FG: (u8, u8, u8) = (0xE8, 0xE8, 0xE8);
const SCALE: usize = 1;

pub(crate) fn init(d: FbDesc) {
    let need = d.stride as u64 * d.height as u64;
    if d.width == 0 || d.height == 0 || !(2..=4).contains(&d.bpp) || need > d.size || need == 0 {
        return;
    }
    if d.base.checked_add(need).is_none_or(|e| e > crate::arch::MAX_PHYS) {
        return;
    }
    VA.store(crate::mem::phys_to_virt(d.base as usize), Ordering::Relaxed);
    LEN.store(need as usize, Ordering::Relaxed);
    WIDTH.store(d.width as usize, Ordering::Relaxed);
    HEIGHT.store(d.height as usize, Ordering::Relaxed);
    STRIDE.store(d.stride as usize, Ordering::Relaxed);
    BPP.store(d.bpp as usize, Ordering::Release);
    DESC_BASE.store(d.base as usize, Ordering::Relaxed);
    #[cfg(target_arch = "aarch64")]
    if crate::platform::cmdline_has("quiet") {
        QUIET.store(1, Ordering::Relaxed);
    }
    clear();
}

/// The framebuffer, for a program that draws the whole screen (the
/// console stops drawing; panics still appear on top).
#[cfg(target_arch = "aarch64")]
pub fn claim() -> Option<FbDesc> {
    if !present() {
        return None;
    }
    OWNED.store(1, Ordering::Release);
    Some(FbDesc {
        base: DESC_BASE.load(Ordering::Relaxed) as u64,
        size: LEN.load(Ordering::Relaxed) as u64,
        width: WIDTH.load(Ordering::Relaxed) as u32,
        height: HEIGHT.load(Ordering::Relaxed) as u32,
        stride: STRIDE.load(Ordering::Relaxed) as u32,
        bpp: BPP.load(Ordering::Relaxed) as u32,
    })
}

/// The owner closed it: the console draws again (unless quiet).
#[cfg(target_arch = "aarch64")]
pub fn release() {
    OWNED.store(0, Ordering::Release);
}

/// A program's hold on the screen (/dev/fb0): released when the last
/// mapping and descriptor go.
#[cfg(target_arch = "aarch64")]
pub struct Screen {
    pub desc: FbDesc,
}

#[cfg(target_arch = "aarch64")]
impl Screen {
    pub fn open() -> Option<alloc::sync::Arc<Screen>> {
        claim().map(|desc| alloc::sync::Arc::new(Screen { desc }))
    }
}

#[cfg(target_arch = "aarch64")]
impl Drop for Screen {
    fn drop(&mut self) {
        release();
    }
}

/// Shows what the owner drew (command-mode panels need a transfer).
#[cfg(target_arch = "aarch64")]
pub fn present_frame() {
    crate::arch::msm8996::present();
}

/// Shows another buffer, at physical address `phys` in the memory set
/// aside for the display (page flipping: draw one while the other is
/// shown). False if the display cannot, or is stuck: draw into the
/// framebuffer and `present_frame` then.
#[cfg(target_arch = "aarch64")]
pub fn flip(phys: u64, stride: u32) -> bool {
    present() && crate::arch::msm8996::flip(phys, stride, HEIGHT.load(Ordering::Relaxed) as u32)
}

#[cfg(target_arch = "aarch64")]
fn silent() -> bool {
    QUIET.load(Ordering::Relaxed) != 0 || OWNED.load(Ordering::Acquire) != 0
}

/// Stops drawing (a driver now owns the display).
pub(crate) fn detach() {
    BPP.store(0, Ordering::Release);
}

pub fn present() -> bool {
    BPP.load(Ordering::Acquire) != 0
}

fn fb() -> Option<&'static mut [u8]> {
    if !present() {
        return None;
    }
    let (va, len) = (VA.load(Ordering::Relaxed), LEN.load(Ordering::Relaxed));
    // SAFETY: [va, va+len) is the firmware framebuffer, inside the direct
    // map (checked against MAX_PHYS in init) and reserved from the frame
    // allocator by its reserved-memory node; only this module touches it,
    // under the console lock or on the panic path with interrupts off.
    Some(unsafe { core::slice::from_raw_parts_mut(va as *mut u8, len) })
}

/// The display controller reads memory, not the cache: write back the
/// lines drawn.
fn flush(off: usize, len: usize) {
    #[cfg(target_arch = "aarch64")]
    crate::arch::cpu::clean_dcache(VA.load(Ordering::Relaxed) + off, len);
    #[cfg(not(target_arch = "aarch64"))]
    let _ = (off, len);
}

fn cols() -> usize {
    WIDTH.load(Ordering::Relaxed) / (font::W * SCALE)
}

fn rows() -> usize {
    HEIGHT.load(Ordering::Relaxed) / (font::H * SCALE)
}

fn clear() {
    if let Some(f) = fb() {
        f.fill(0);
        flush(0, f.len());
    }
    COL.store(0, Ordering::Relaxed);
    ROW.store(0, Ordering::Relaxed);
}

fn put_pixel(f: &mut [u8], x: usize, y: usize, on: bool) {
    let (stride, bpp) = (STRIDE.load(Ordering::Relaxed), BPP.load(Ordering::Relaxed));
    let o = y * stride + x * bpp;
    let (r, g, b) = if on { FG } else { (0, 0, 0) };
    if let Some(p) = f.get_mut(o..o + bpp) {
        match bpp {
            2 => p.copy_from_slice(&(((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)).to_le_bytes()),
            // simple-framebuffer "r8g8b8": blue in the lowest byte
            3 => p.copy_from_slice(&[b, g, r]),
            _ => p.copy_from_slice(&[b, g, r, 0xFF]),
        }
    }
}

fn glyph(f: &mut [u8], col: usize, row: usize, ch: u8) {
    let idx = if (0x20..0x7F).contains(&ch) { (ch - 0x20) as usize } else { (b'?' - 0x20) as usize };
    let g = &font::GLYPHS[idx];
    let (x0, y0) = (col * font::W * SCALE, row * font::H * SCALE);
    for (gy, bits) in g.iter().enumerate() {
        for gx in 0..font::W {
            let on = bits & (0x8000 >> gx) != 0;
            for sy in 0..SCALE {
                for sx in 0..SCALE {
                    put_pixel(f, x0 + gx * SCALE + sx, y0 + gy * SCALE + sy, on);
                }
            }
        }
    }
}

/// Moves the text up by a third of the screen (fewer, larger copies).
fn scroll(f: &mut [u8]) {
    let line = STRIDE.load(Ordering::Relaxed) * font::H * SCALE;
    let keep = rows() * 2 / 3;
    let by = rows() - keep;
    let used = rows() * line;
    f.copy_within(by * line..used, 0);
    f[keep * line..used].fill(0);
    flush(0, used);
    ROW.store(keep, Ordering::Relaxed);
}

fn newline(f: &mut [u8]) {
    COL.store(0, Ordering::Relaxed);
    let r = ROW.load(Ordering::Relaxed) + 1;
    if r >= rows() {
        scroll(f);
    } else {
        ROW.store(r, Ordering::Relaxed);
    }
}

pub(crate) fn write(bytes: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    if silent() {
        return;
    }
    draw(bytes);
}

/// Panics: always on screen, over whatever was there.
pub(crate) fn force(bytes: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    if silent() {
        ROW.store(0, Ordering::Relaxed);
        COL.store(0, Ordering::Relaxed);
        QUIET.store(0, Ordering::Relaxed);
        OWNED.store(0, Ordering::Relaxed);
    }
    draw(bytes);
}

#[inline(never)]
fn draw(bytes: &[u8]) {
    let Some(f) = fb() else { return };
    let line = STRIDE.load(Ordering::Relaxed) * font::H * SCALE;
    let first_row = ROW.load(Ordering::Relaxed);
    let mut scrolled = false;
    for &b in bytes {
        match ESC.load(Ordering::Relaxed) {
            1 => {
                ESC.store(if b == b'[' { 2 } else { 0 }, Ordering::Relaxed);
                continue;
            }
            2 => {
                if (0x40..=0x7E).contains(&b) {
                    ESC.store(0, Ordering::Relaxed);
                }
                continue;
            }
            _ => {}
        }
        match b {
            0x1B => ESC.store(1, Ordering::Relaxed),
            b'\n' => {
                let r = ROW.load(Ordering::Relaxed);
                newline(f);
                scrolled |= ROW.load(Ordering::Relaxed) <= r;
            }
            b'\r' => COL.store(0, Ordering::Relaxed),
            8 => COL.store(COL.load(Ordering::Relaxed).saturating_sub(1), Ordering::Relaxed),
            b'\t' => {
                let c = (COL.load(Ordering::Relaxed) + 8) & !7;
                COL.store(c.min(cols() - 1), Ordering::Relaxed);
            }
            0x20..=0x7E => {
                if COL.load(Ordering::Relaxed) >= cols() {
                    let r = ROW.load(Ordering::Relaxed);
                    newline(f);
                    scrolled |= ROW.load(Ordering::Relaxed) <= r;
                }
                let (c, r) = (COL.load(Ordering::Relaxed), ROW.load(Ordering::Relaxed));
                glyph(f, c, r, b);
                COL.store(c + 1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
    // write back the rows drawn (a scroll already flushed everything)
    let last = ROW.load(Ordering::Relaxed);
    let from = if scrolled { 0 } else { first_row };
    flush(from * line, (last + 1 - from) * line);
    // command-mode panels show nothing new until the frame is sent
    #[cfg(target_arch = "aarch64")]
    crate::arch::msm8996::refresh();
}
