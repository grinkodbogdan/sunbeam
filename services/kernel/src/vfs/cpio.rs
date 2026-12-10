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

/// Unpacks `data` into the root file system; returns (files, bytes).
pub fn unpack(data: &[u8]) -> Result<(usize, usize)> {
    let (mut off, mut files, mut bytes) = (0usize, 0usize, 0usize);
    loop {
        let hdr = data.get(off..off + 110).ok_or(EINVAL)?;
        if &hdr[..6] != b"070701" && &hdr[..6] != b"070702" {
            return Err(EINVAL);
        }
        let field = |i: usize| hex(&hdr[6 + 8 * i..14 + 8 * i]);
        let mode = field(1)?;
        let size = field(6)? as usize;
        let namesize = field(11)? as usize;
        let name_bytes = data.get(off + 110..off + 110 + namesize).ok_or(EINVAL)?;
        let name = core::str::from_utf8(name_bytes.strip_suffix(&[0]).unwrap_or(name_bytes)).map_err(|_| EINVAL)?;
        let body_off = align4(off + 110 + namesize);
        let body = data.get(body_off..body_off + size).ok_or(EINVAL)?;
        off = align4(body_off + size);
        if name == "TRAILER!!!" {
            return Ok((files, bytes));
        }
        let path = name.trim_start_matches("./").trim_start_matches('/');
        if path.is_empty() || path == "." {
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
            _ => continue, // device nodes etc. are created by populate_dev
        }
        files += 1;
    }
}
