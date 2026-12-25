//! /dev/fb0 (29:0): the screen the boot loader left on, for a program that
//! draws it whole (a UI). Opening it stops the kernel console drawing
//! (panics still show); FBIOPAN_DISPLAY sends the frame to command-mode
//! panels. /dev/kmsg (1:11): writes go to the kernel log, not the screen.

use crate::fd::{Mapping, Special};
use crate::process::Thread;
use alloc::sync::Arc;
use alloc::vec;
use sunbeam_kernel::vfs::{self, errno::*, Dev, Inode};

pub const FB_MAJOR: u16 = 29;
pub const MEM_MAJOR: u16 = 1;
pub const KMSG_MINOR: u16 = 11;

const FBIOGET_VSCREENINFO: usize = 0x4600;
const FBIOPUT_VSCREENINFO: usize = 0x4601;
const FBIOGET_FSCREENINFO: usize = 0x4602;
const FBIO_SUNBEAM_FLIP: usize = 0x4010_5301; // _IOW('S', 1, 16 bytes)
const FBIOPAN_DISPLAY: usize = 0x4606;
const FBIOBLANK: usize = 0x4611;
const FBIO_WAITFORVSYNC: usize = 0x4004_4620;

pub fn populate() {
    if let Ok(dev) = vfs::lookup("/dev", true) {
        if sbf::fbcon::present() {
            let _ = dev.link("fb0", Inode::new_dev(Dev::Char(FB_MAJOR, 0)));
        }
        let _ = dev.link("kmsg", Inode::new_dev(Dev::Char(MEM_MAJOR, KMSG_MINOR)));
    }
}

pub fn open_fb() -> Result<Arc<dyn Special>, Errno> {
    let s = sbf::fbcon::Screen::open().ok_or(ENODEV)?;
    Ok(Arc::new(Fb { s }))
}

pub fn open_kmsg() -> Result<Arc<dyn Special>, Errno> {
    Ok(Arc::new(Kmsg))
}

struct Fb {
    s: Arc<sbf::fbcon::Screen>,
}

fn put32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

impl Fb {
    fn var(&self) -> alloc::vec::Vec<u8> {
        let d = &self.s.desc;
        let mut v = vec![0u8; 160];
        put32(&mut v, 0, d.width);
        put32(&mut v, 4, d.height);
        put32(&mut v, 8, d.stride / d.bpp);
        put32(&mut v, 12, d.height);
        put32(&mut v, 24, d.bpp * 8);
        // red, green, blue, transp: {offset, length, msb_right}
        let (r, g, b, a) = match d.bpp {
            2 => ((11, 5), (5, 6), (0, 5), (0, 0)),
            3 => ((16, 8), (8, 8), (0, 8), (0, 0)),
            _ => ((16, 8), (8, 8), (0, 8), (24, 8)),
        };
        for (i, (o, l)) in [r, g, b, a].into_iter().enumerate() {
            put32(&mut v, 32 + i * 12, o);
            put32(&mut v, 36 + i * 12, l);
        }
        put32(&mut v, 88, 0xFFFF_FFFF); // height (mm): unknown
        put32(&mut v, 92, 0xFFFF_FFFF); // width (mm)
        v
    }

    fn fix(&self) -> alloc::vec::Vec<u8> {
        let d = &self.s.desc;
        let mut f = vec![0u8; 80];
        f[..8].copy_from_slice(b"sunbeam\0");
        f[16..24].copy_from_slice(&d.base.to_le_bytes());
        put32(&mut f, 24, d.size as u32);
        put32(&mut f, 36, 2); // FB_VISUAL_TRUECOLOR
        put32(&mut f, 48, d.stride);
        f
    }
}

impl Special for Fb {
    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> Result<isize, Errno> {
        match req {
            FBIOGET_VSCREENINFO => t.write_mem(arg, &self.var()).map(|_| 0),
            FBIOGET_FSCREENINFO => t.write_mem(arg, &self.fix()).map(|_| 0),
            FBIOPUT_VSCREENINFO | FBIOBLANK | FBIO_WAITFORVSYNC => Ok(0),
            // {u64 physical address, u32 stride, u32 0}: page flipping
            // between buffers in the display's reserved memory.
            FBIO_SUNBEAM_FLIP => {
                let b = t.read_mem(arg, 16)?;
                let phys = u64::from_le_bytes(b[..8].try_into().map_err(|_| EFAULT)?);
                let stride = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
                if sbf::fbcon::flip(phys, stride) { Ok(0) } else { Err(EIO) }
            }
            FBIOPAN_DISPLAY => {
                sbf::fbcon::present_frame();
                Ok(0)
            }
            _ => Err(ENOTTY),
        }
    }

    /// Writes past the end are refused; any write presents the frame.
    fn write(&self, _t: &Thread, data: &[u8]) -> Result<usize, Errno> {
        sbf::fbcon::present_frame();
        Ok(data.len())
    }

    fn mmap(&self, off: u64, len: usize) -> Result<Mapping, Errno> {
        if off != 0 || len as u64 > self.s.desc.size.next_multiple_of(4096) {
            return Err(EINVAL);
        }
        Ok(Mapping::Fb { screen: self.s.clone() })
    }
}

struct Kmsg;

impl Special for Kmsg {
    fn write(&self, _t: &Thread, data: &[u8]) -> Result<usize, Errno> {
        // "<6>text": the priority prefix is Linux syntax, not text.
        let mut d = data;
        if d.first() == Some(&b'<') {
            if let Some(i) = d.iter().take(5).position(|&c| c == b'>') {
                d = &d[i + 1..];
            }
        }
        sbf::console::log_bytes(d);
        if !d.ends_with(b"\n") {
            sbf::console::log_bytes(b"\n");
        }
        Ok(data.len())
    }

    fn read(&self, _t: &Thread, _buf: &mut [u8], _nonblock: bool) -> Result<usize, Errno> {
        Ok(0)
    }
}
