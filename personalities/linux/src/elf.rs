//! ELF loader for static Linux executables (and `#!` scripts): ELF64 on
//! the MMU targets, ELF32 on Sunbeam-M.
//!
//! With an MMU, read-only segments are mapped straight from the file's
//! page frames, so every process running the same program shares one copy
//! of its code, and writable segments get private pages. Without one
//! (`load_nommu`), the program must be position-independent (static-PIE):
//! the whole image, its stack and the signal trampoline go into one
//! region at whatever address the kernel finds, and the program relocates
//! itself (as musl's rcrt1 does).
//!
//! A dynamically linked program (PT_INTERP, MMU targets) gets its
//! interpreter (ld.so) loaded too, in the mmap area: execution starts
//! there, with AT_BASE, AT_ENTRY and AT_PHDR telling it where everything
//! is. The interpreter then maps the libraries itself with mmap.

use crate::mm::{page_down, page_up, Mm};
use alloc::string::{String, ToString};
#[cfg(target_pointer_width = "64")]
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use sbf::user::UserContext;
#[cfg(target_pointer_width = "64")]
use sbf::vm::SharedFrames;
use sbf::vm::{Perm, VmSpace, PAGE_SIZE};
use sunbeam_kernel::vfs::{self, errno::*, Inode, S_IFMT, S_IFREG};

pub struct Image {
    pub space: VmSpace,
    pub ctx: UserContext,
    pub mm: Mm,
    pub name: String,
    /// The ELF file that was loaded: the interpreter for a `#!` script
    /// (/proc/<pid>/exe; BusyBox re-execs itself through it).
    pub exe: String,
}

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
#[cfg_attr(target_pointer_width = "32", allow(dead_code))]
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
#[cfg(target_pointer_width = "64")]
/// Where a position-independent program goes: two thirds up the user
/// half, as on Linux (0x5555_5555_4000 on x86-64).
#[cfg(target_pointer_width = "64")]
const PIE_BASE: usize = (sbf::vm::USER_TOP / 3 * 2) & !(0x10_0000 - 1);
/// ELFCLASS64 or ELFCLASS32: the native word size.
const CLASS: u8 = if usize::BITS == 64 { 2 } else { 1 };
const WORD: usize = core::mem::size_of::<usize>();

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or([0; 4]))
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]))
}

struct Phdr {
    kind: u32,
    #[cfg_attr(target_pointer_width = "32", allow(dead_code))] // one RWX region without an MMU
    flags: u32,
    offset: usize,
    vaddr: usize,
    filesz: usize,
    memsz: usize,
}

struct Elf {
    etype: u16,
    entry: usize,
    phoff: usize,
    phentsize: usize,
    phdrs: Vec<Phdr>,
}

/// A native-width field (u32 in ELF32, u64 in ELF64).
fn word_at(b: &[u8], o: usize) -> usize {
    if WORD == 8 { u64_at(b, o) as usize } else { u32_at(b, o) as usize }
}

fn parse(path: &str, node: &Inode, head: &[u8]) -> Result<Elf, Errno> {
    let n = head.len();
    if n < (if WORD == 8 { 64 } else { 52 }) || &head[..4] != b"\x7fELF" || head[4] != CLASS || head[5] != 1 || u16_at(head, 18) != crate::abi::ELF_MACHINE {
        return Err(ENOEXEC);
    }
    let etype = u16_at(head, 16);
    if etype != ET_EXEC && etype != ET_DYN {
        return Err(ENOEXEC);
    }
    // e_entry, e_phoff, then e_phentsize/e_phnum after e_shoff, e_flags, e_ehsize.
    let entry = word_at(head, 24);
    let phoff = word_at(head, 24 + WORD);
    let ph = 24 + 3 * WORD + 6;
    let phentsize = u16_at(head, ph) as usize;
    let phnum = u16_at(head, ph + 2) as usize;
    let min_ent = if WORD == 8 { 56 } else { 32 };
    if phentsize < min_ent || phnum == 0 || phnum > 64 {
        return Err(ENOEXEC);
    }
    let mut table = vec![0u8; phentsize * phnum];
    if node.read_at(phoff as u64, &mut table)? != table.len() {
        return Err(ENOEXEC);
    }
    let phdrs: Vec<Phdr> = (0..phnum)
        .map(|i| {
            let b = &table[i * phentsize..];
            if WORD == 8 {
                Phdr {
                    kind: u32_at(b, 0),
                    flags: u32_at(b, 4),
                    offset: u64_at(b, 8) as usize,
                    vaddr: u64_at(b, 16) as usize,
                    filesz: u64_at(b, 32) as usize,
                    memsz: u64_at(b, 40) as usize,
                }
            } else {
                Phdr {
                    kind: u32_at(b, 0),
                    offset: u32_at(b, 4) as usize,
                    vaddr: u32_at(b, 8) as usize,
                    filesz: u32_at(b, 16) as usize,
                    memsz: u32_at(b, 20) as usize,
                    flags: u32_at(b, 24),
                }
            }
        })
        .collect();
    let _ = path;
    Ok(Elf { etype, entry, phoff, phentsize, phdrs })
}

fn vm_err(_: sbf::vm::VmError) -> Errno {
    ENOMEM
}

/// Loads `path` into a fresh address space with the given arguments.
pub fn load(path: &str, argv: &[String], envp: &[String], depth: u32) -> Result<Image, Errno> {
    let node = vfs::lookup(path, true)?;
    if node.mode() & S_IFMT != S_IFREG {
        return Err(EACCES);
    }
    if node.mode() & 0o111 == 0 {
        return Err(EACCES);
    }
    let mut head = [0u8; 256];
    let n = node.read_at(0, &mut head)?;
    let head = &head[..n];

    if head.starts_with(b"#!") {
        if depth > 2 {
            return Err(ELOOP);
        }
        let line_end = head.iter().position(|&b| b == b'\n').unwrap_or(head.len());
        let line = core::str::from_utf8(&head[2..line_end]).map_err(|_| ENOEXEC)?.trim();
        let mut parts = line.splitn(2, char::is_whitespace);
        let interp = parts.next().filter(|s| !s.is_empty()).ok_or(ENOEXEC)?.to_string();
        let mut args = vec![interp.clone()];
        if let Some(opt) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
            args.push(opt.to_string());
        }
        args.push(path.to_string());
        args.extend(argv.iter().skip(1).cloned());
        return load(&interp, &args, envp, depth + 1);
    }

    let elf = parse(path, &node, head)?;
    let name = argv.first().map(|a| a.rsplit('/').next().unwrap_or(a).to_string()).unwrap_or_default();
    #[cfg(target_pointer_width = "32")]
    return load_nommu(path, &node, elf, argv, envp, name);
    #[cfg(target_pointer_width = "64")]
    load_mmu(path, &node, elf, argv, envp, name)
}

/// The file's frames (shared program text); a file written at run time
/// gets a one-off copy.
#[cfg(target_pointer_width = "64")]
fn file_frames(node: &Inode) -> Result<Arc<SharedFrames>, Errno> {
    match node.frames() {
        Some(f) => Ok(f),
        None => {
            let mut all = vec![0u8; node.size() as usize];
            node.read_at(0, &mut all)?;
            SharedFrames::from_bytes(&all).map_err(vm_err)
        }
    }
}

/// What mapping an ELF file's segments produced.
#[cfg(target_pointer_width = "64")]
struct Mapped {
    end: usize,
    phdr: usize,
    areas: Vec<(usize, usize, Perm)>,
}

/// Maps the PT_LOAD segments of an ELF file at `bias`.
#[cfg(target_pointer_width = "64")]
fn map_segments(space: &mut VmSpace, frames: &Arc<SharedFrames>, elf: &Elf, bias: usize) -> Result<Mapped, Errno> {
    let mut m = Mapped { end: 0, phdr: 0, areas: Vec::new() };
    for p in elf.phdrs.iter().filter(|p| p.kind == PT_LOAD && p.memsz > 0) {
        if p.offset % PAGE_SIZE != p.vaddr % PAGE_SIZE || p.filesz > p.memsz {
            return Err(ENOEXEC);
        }
        let va = p.vaddr.checked_add(bias).ok_or(ENOEXEC)?;
        let perm = Perm { write: p.flags & 2 != 0, exec: p.flags & 1 != 0 };
        let start = page_down(va);
        let end = page_up(va.checked_add(p.memsz).ok_or(ENOEXEC)?);
        if end > crate::mm::STACK_TOP - crate::mm::STACK_SIZE {
            return Err(ENOEXEC);
        }
        if p.offset == 0 {
            m.phdr = va + elf.phoff;
        }
        m.end = m.end.max(end);
        m.areas.push((start, end, perm));
        if !perm.write {
            let file_page = p.offset / PAGE_SIZE;
            let pages = (page_up(va + p.filesz) - start) / PAGE_SIZE;
            let pages = pages.min(frames.pages().saturating_sub(file_page));
            space.map_shared(start, frames, file_page, pages, perm).map_err(vm_err)?;
            let tail = start + pages * PAGE_SIZE;
            if end > tail {
                space.map_zeroed(tail, end - tail, perm).map_err(vm_err)?;
            }
            continue;
        }
        // Writable: private pages; an already-mapped (shared) page becomes a copy.
        let mut a = start;
        while a < end {
            if space.perm_at(a).is_some() {
                space.protect(a, PAGE_SIZE, perm).map_err(vm_err)?;
            } else {
                space.map_zeroed(a, PAGE_SIZE, perm).map_err(vm_err)?;
            }
            a += PAGE_SIZE;
        }
        let mut buf = vec![0u8; PAGE_SIZE];
        let mut done = 0;
        while done < p.filesz {
            let k = (p.filesz - done).min(PAGE_SIZE);
            frames.read_at(p.offset + done, &mut buf[..k]);
            space.write(va + done, &buf[..k]).map_err(vm_err)?;
            done += k;
        }
        // Zero the bss part of a page that came from a shared copy.
        let zero_end = (va + p.memsz).min(page_up(va + p.filesz));
        if zero_end > va + p.filesz {
            let z = vec![0u8; zero_end - (va + p.filesz)];
            space.write(va + p.filesz, &z).map_err(vm_err)?;
        }
    }
    if let Some(p) = elf.phdrs.iter().find(|p| p.kind == PT_PHDR) {
        m.phdr = p.vaddr + bias;
    }
    Ok(m)
}

/// The interpreter path a dynamically linked program names, if any.
#[cfg(target_pointer_width = "64")]
fn interp_path(node: &Inode, elf: &Elf) -> Result<Option<String>, Errno> {
    let Some(p) = elf.phdrs.iter().find(|p| p.kind == PT_INTERP) else { return Ok(None) };
    if p.filesz == 0 || p.filesz > 256 {
        return Err(ENOEXEC);
    }
    let mut b = vec![0u8; p.filesz];
    node.read_at(p.offset as u64, &mut b)?;
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = core::str::from_utf8(&b[..end]).map_err(|_| ENOEXEC)?;
    Ok(Some(s.to_string()))
}

#[cfg(target_pointer_width = "64")]
fn load_mmu(path: &str, node: &Inode, elf: Elf, argv: &[String], envp: &[String], name: String) -> Result<Image, Errno> {
    let bias = if elf.etype == ET_DYN { PIE_BASE } else { 0 };
    let interp = interp_path(node, &elf)?;
    let mut space = VmSpace::new().map_err(vm_err)?;
    let main = map_segments(&mut space, &file_frames(node)?, &elf, bias)?;
    let mut mm = Mm::new(main.end);
    for (s, e, p) in main.areas {
        mm.remove(s, e);
        mm.add(s, e, p);
    }
    let program_entry = elf.entry + bias;

    // ld.so: ET_DYN, placed in the mmap area like any library.
    let (start_pc, interp_base) = match interp {
        None => (program_entry, 0),
        Some(ipath) => {
            let inode = vfs::lookup(&ipath, true).inspect_err(|_| {
                sbf::kprintln!("[linux] {}: interpreter {} not found", path, ipath);
            })?;
            let mut head = [0u8; 256];
            let n = inode.read_at(0, &mut head)?;
            let ielf = parse(&ipath, &inode, &head[..n])?;
            if ielf.etype != ET_DYN || ielf.phdrs.iter().any(|p| p.kind == PT_INTERP) {
                return Err(ELIBBAD);
            }
            let loads = ielf.phdrs.iter().filter(|p| p.kind == PT_LOAD && p.memsz > 0);
            let lo = loads.clone().map(|p| page_down(p.vaddr)).min().ok_or(ELIBBAD)?;
            let hi = loads.map(|p| page_up(p.vaddr + p.memsz)).max().ok_or(ELIBBAD)?;
            let base = mm.place(0, hi - lo, false)? - lo;
            let im = map_segments(&mut space, &file_frames(&inode)?, &ielf, base)?;
            for (s, e, p) in im.areas {
                mm.add(s, e, p);
            }
            (ielf.entry + base, base)
        }
    };

    let top = crate::mm::STACK_TOP;
    let st = stack_layout(top, argv, envp, path, main.phdr, elf.phentsize, elf.phdrs.len(), program_entry, interp_base)?;
    let low = page_down(st.sp);
    space.map_zeroed(low, top - low, Perm::RW).map_err(vm_err)?;
    crate::abi::map_sigpage(&mut space).map_err(vm_err)?;
    space.write(st.sp, &st.table).map_err(vm_err)?;
    space.write(st.strings_at, &st.strings).map_err(vm_err)?;
    Ok(Image { space, ctx: UserContext::new(start_pc, st.sp), mm, name, exe: path.to_string() })
}

/// Without an MMU: one region holds the image (at its link-time layout,
/// shifted), the signal trampoline, and the stack on top.
#[cfg(target_pointer_width = "32")]
fn load_nommu(path: &str, node: &Inode, elf: Elf, argv: &[String], envp: &[String], name: String) -> Result<Image, Errno> {
    if elf.phdrs.iter().any(|p| p.kind == PT_INTERP) {
        sbf::kprintln!("[linux] {}: dynamically linked programs need an MMU", path);
        return Err(ENOEXEC);
    }
    const PT_GNU_STACK: u32 = 0x6474_e551;
    if elf.etype != ET_DYN {
        sbf::kprintln!("[linux] {}: not position-independent (link with -static-pie): no MMU to place it", path);
        return Err(ENOEXEC);
    }
    let loads: Vec<&Phdr> = elf.phdrs.iter().filter(|p| p.kind == PT_LOAD && p.memsz > 0).collect();
    let lo = page_down(loads.iter().map(|p| p.vaddr).min().ok_or(ENOEXEC)?);
    let hi = loads.iter().map(|p| p.vaddr.checked_add(p.memsz)).try_fold(0usize, |m, e| e.map(|e| m.max(e))).ok_or(ENOEXEC)?;
    let stack = elf
        .phdrs
        .iter()
        .find(|p| p.kind == PT_GNU_STACK && p.memsz > 0)
        .map_or(crate::mm::STACK_SIZE, |p| page_up(p.memsz).min(crate::mm::STACK_MAX));
    let tramp_off = (hi - lo + 15) & !15;
    let tramp = crate::abi::sigtramp_code();
    let image_len = tramp_off + tramp.len();
    let total = page_up(image_len) + stack;

    let mut space = VmSpace::new().map_err(vm_err)?;
    let region = space.alloc(total, Perm::RWX).map_err(vm_err)?;
    let base = region - lo;
    let mut buf = vec![0u8; 4096];
    for p in &loads {
        if p.filesz > p.memsz {
            return Err(ENOEXEC);
        }
        let mut done = 0;
        while done < p.filesz {
            let k = (p.filesz - done).min(buf.len());
            if node.read_at((p.offset + done) as u64, &mut buf[..k])? != k {
                return Err(ENOEXEC);
            }
            space.write(base + p.vaddr + done, &buf[..k]).map_err(vm_err)?;
            done += k;
        }
    }
    let sigtramp = region + tramp_off;
    space.write(sigtramp, &tramp).map_err(vm_err)?;
    let phdr_addr = match elf.phdrs.iter().find(|p| p.kind == PT_PHDR) {
        Some(p) => base + p.vaddr,
        None => loads.iter().find(|p| p.offset == 0).map_or(0, |p| base + p.vaddr + elf.phoff),
    };
    let top = region + total;
    let st = stack_layout(top, argv, envp, path, phdr_addr, elf.phentsize, elf.phdrs.len(), base + elf.entry, 0)?;
    if st.sp < region + page_up(image_len) {
        return Err(E2BIG);
    }
    space.write(st.sp, &st.table).map_err(vm_err)?;
    space.write(st.strings_at, &st.strings).map_err(vm_err)?;
    let mut mm = Mm::new(sigtramp);
    mm.add(region, top, Perm::RWX);
    Ok(Image { space, ctx: UserContext::new(base + elf.entry, st.sp), mm, name, exe: path.to_string() })
}

fn random_bytes() -> [u8; 16] {
    let mut x = sbf::time::uptime_us() ^ 0x9E37_79B9_7F4A_7C15;
    let mut out = [0u8; 16];
    for chunk in out.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        chunk.copy_from_slice(&x.to_le_bytes());
    }
    out
}

struct StackImage {
    sp: usize,
    /// argc, argv, envp, auxv: native words at `sp`.
    table: Vec<u8>,
    strings_at: usize,
    strings: Vec<u8>,
}

/// Lays out argc/argv/envp/auxv below `top` (strings and random bytes at
/// the very top); returns where everything goes.
#[allow(clippy::too_many_arguments)]
fn stack_layout(
    top: usize,
    argv: &[String],
    envp: &[String],
    execfn: &str,
    phdr: usize,
    phent: usize,
    phnum: usize,
    entry: usize,
    interp_base: usize,
) -> Result<StackImage, Errno> {
    let strings: usize = argv.iter().chain(envp).map(|s| s.len() + 1).sum::<usize>() + execfn.len() + 1 + 7 + 16;
    if strings > 128 * 1024 {
        return Err(E2BIG);
    }
    let mut top = top;
    let mut blob: Vec<u8> = Vec::new();
    let mut place = |bytes: &[u8], blob: &mut Vec<u8>| -> usize {
        blob.splice(0..0, bytes.iter().copied());
        top -= bytes.len();
        top
    };
    let mut put_str = |s: &str, blob: &mut Vec<u8>| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        place(&b, blob)
    };
    let execfn_p = put_str(execfn, &mut blob);
    let platform_p = put_str(crate::abi::PLATFORM, &mut blob);
    let env_p: Vec<usize> = envp.iter().map(|s| put_str(s, &mut blob)).collect();
    let arg_p: Vec<usize> = argv.iter().map(|s| put_str(s, &mut blob)).collect();
    let random_p = place(&random_bytes(), &mut blob);

    let hwcap = crate::abi::hwcap() as usize;
    let aux: [(usize, usize); 17] = [
        (3, phdr),
        (4, phent),
        (5, phnum),
        (6, PAGE_SIZE),
        (7, interp_base),
        (8, 0),
        (9, entry),
        (11, 0),
        (12, 0),
        (13, 0),
        (14, 0),
        (15, platform_p),
        (16, hwcap),
        (17, 100),
        (23, 0),
        (25, random_p),
        (31, execfn_p),
    ];
    let mut words: Vec<usize> = Vec::new();
    words.push(argv.len());
    words.extend(arg_p.iter().copied());
    words.push(0);
    words.extend(env_p.iter().copied());
    words.push(0);
    for (k, v) in aux {
        words.push(k);
        words.push(v);
    }
    words.push(0);
    words.push(0);
    let sp = (top - words.len() * WORD) & !0xF;
    let mut table = Vec::with_capacity(words.len() * WORD);
    for w in &words {
        table.extend_from_slice(&w.to_le_bytes());
    }
    Ok(StackImage { sp, table, strings_at: top, strings: blob })
}
