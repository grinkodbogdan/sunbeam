//! cpio "newc" archive reader (initramfs format). Input is untrusted:
//! every field is bounds-checked; a malformed archive stops unpacking.
//! Planned: verified Low* parser (spec section 4).

use super::{errno::*, lookup_parent, mkdir_p, FileData, Inode, Result, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use sbf::vm::SharedFrames;

fn hex(field: &[u8]) -> Result<u32> {
    let s = core::str::from_utf8(field).map_err(|_| EINVAL)?;
    u32::from_str_radix(s, 16).map_err(|_| EINVAL)
}

fn align4(x: usize) -> usize {
    (x + 3) & !3
}

/// Where an archive comes from: read at an offset, and told when
/// everything before an offset has been consumed (so it can be freed).
pub trait Source {
    /// The bytes from `off` on.
    fn from(&self, off: usize) -> Option<&[u8]>;
    fn consumed(&mut self, _off: usize) {}
}

impl Source for &[u8] {
    fn from(&self, off: usize) -> Option<&[u8]> {
        self.get(off..)
    }
}

/// Unpacks the archive into the root file system; returns (files, bytes).
pub fn unpack(src: &mut dyn Source) -> Result<(usize, usize)> {
    let (mut off, mut files, mut bytes) = (0usize, 0usize, 0usize);
    loop {
        src.consumed(off);
        let data = src.from(off).ok_or(EINVAL)?;
        let hdr = data.get(..110).ok_or(EINVAL)?;
        if &hdr[..6] != b"070701" && &hdr[..6] != b"070702" {
            return Err(EINVAL);
        }
        let field = |i: usize| hex(&hdr[6 + 8 * i..14 + 8 * i]);
        let mode = field(1)?;
        let size = field(6)? as usize;
        let namesize = field(11)? as usize;
        let name_bytes = data.get(110..110 + namesize).ok_or(EINVAL)?;
        let name = core::str::from_utf8(name_bytes.strip_suffix(&[0]).unwrap_or(name_bytes)).map_err(|_| EINVAL)?;
        // Offsets inside the archive are 4-aligned from its start.
        let body_off = align4(off + 110 + namesize) - off;
        let body = data.get(body_off..body_off + size).ok_or(EINVAL)?;
        let next = align4(off + body_off + size);
        if name == "TRAILER!!!" {
            return Ok((files, bytes));
        }
        let path = name.trim_start_matches("./").trim_start_matches('/');
        if path.is_empty() || path == "." {
            off = next;
            continue;
        }
        let abs = alloc::format!("/{}", path);
        match mode & S_IFMT {
            S_IFDIR => {
                mkdir_p(&abs)?.set_perm(mode);
            }
            S_IFREG => {
                let frames = SharedFrames::from_bytes(body).map_err(|_| ENOMEM)?;
                let (dir, leaf) = lookup_parent(&abs)?;
                dir.link(&leaf, Inode::new_file(mode, FileData::Frames(frames)))?;
                bytes += size;
            }
            S_IFLNK => {
                let target = core::str::from_utf8(body).map_err(|_| EINVAL)?;
                let (dir, leaf) = lookup_parent(&abs)?;
                dir.link(&leaf, Inode::new_symlink(target))?;
            }
            _ => {
                off = next;
                continue; // device nodes etc. are created by populate_dev
            }
        }
        files += 1;
        off = next;
    }
}
