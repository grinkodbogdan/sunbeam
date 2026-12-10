//! ELF64 loader for static x86-64 Linux executables (and `#!` scripts).
//!
//! Read-only segments are mapped straight from the file's page frames, so
//! every process running the same program shares one copy of its code.
//! Writable segments get private pages. Dynamically linked programs
//! (PT_INTERP) are not supported yet.

use crate::mm::{page_down, page_up, Mm, STACK_TOP};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use sbf::user::UserContext;
use sbf::vm::{Perm, SharedFrames, VmSpace, PAGE_SIZE};
use sunbeam_kernel::vfs::{self, errno::*, S_IFMT, S_IFREG};

pub struct Image {
    pub space: VmSpace,
    pub ctx: UserContext,
    pub mm: Mm,
    pub name: String,
}

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const PIE_BASE: usize = 0x5555_5555_4000;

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
    flags: u32,
    offset: usize,
    vaddr: usize,
    filesz: usize,
    memsz: usize,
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

    if n < 64 || &head[..4] != b"\x7fELF" || head[4] != 2 || head[5] != 1 || u16_at(head, 18) != crate::abi::ELF_MACHINE {
        return Err(ENOEXEC);
    }
    let etype = u16_at(head, 16);
    if etype != ET_EXEC && etype != ET_DYN {
        return Err(ENOEXEC);
    }
    let entry = u64_at(head, 24) as usize;
    let phoff = u64_at(head, 32) as usize;
    let phentsize = u16_at(head, 54) as usize;
    let phnum = u16_at(head, 56) as usize;
    if phentsize < 56 || phnum == 0 || phnum > 64 {
        return Err(ENOEXEC);
    }
    let mut table = vec![0u8; phentsize * phnum];
    if node.read_at(phoff as u64, &mut table)? != table.len() {
        return Err(ENOEXEC);
    }
    let phdrs: Vec<Phdr> = (0..phnum)
        .map(|i| {
            let b = &table[i * phentsize..];
            Phdr {
                kind: u32_at(b, 0),
                flags: u32_at(b, 4),
                offset: u64_at(b, 8) as usize,
                vaddr: u64_at(b, 16) as usize,
                filesz: u64_at(b, 32) as usize,
                memsz: u64_at(b, 40) as usize,
            }
        })
        .collect();
    if phdrs.iter().any(|p| p.kind == PT_INTERP) {
        sbf::kprintln!("[linux] {}: dynamically linked programs are not supported yet", path);
        return Err(ENOEXEC);
    }
    let bias = if etype == ET_DYN { PIE_BASE } else { 0 };

    // Program text is shared from the file's frames; a file written at run
    // time gets a one-off frame copy.
    let frames: Arc<SharedFrames> = match node.frames() {
        Some(f) => f,
        None => {
            let mut all = vec![0u8; node.size() as usize];
            node.read_at(0, &mut all)?;
            SharedFrames::from_bytes(&all).map_err(vm_err)?
        }
    };

    let mut space = VmSpace::new().map_err(vm_err)?;
    let mut max_end = 0usize;
    let mut phdr_addr = 0usize;
    let mut areas: Vec<(usize, usize, Perm)> = Vec::new();
    for p in phdrs.iter().filter(|p| p.kind == PT_LOAD && p.memsz > 0) {
        if p.offset % PAGE_SIZE != p.vaddr % PAGE_SIZE || p.filesz > p.memsz {
            return Err(ENOEXEC);
        }
        let va = p.vaddr.checked_add(bias).ok_or(ENOEXEC)?;
        let perm = Perm { write: p.flags & 2 != 0, exec: p.flags & 1 != 0 };
        let start = page_down(va);
        let end = page_up(va + p.memsz);
        if end > STACK_TOP / 2 {
            return Err(ENOEXEC);
        }
        if p.offset == 0 {
            phdr_addr = va + phoff;
        }
        max_end = max_end.max(end);
        areas.push((start, end, perm));
        if !perm.write {
            let file_page = p.offset / PAGE_SIZE;
            let pages = (page_up(va + p.filesz) - start) / PAGE_SIZE;
            let pages = pages.min(frames.pages().saturating_sub(file_page));
            space.map_shared(start, &frames, file_page, pages, perm).map_err(vm_err)?;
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
    if let Some(p) = phdrs.iter().find(|p| p.kind == PT_PHDR) {
        phdr_addr = p.vaddr + bias;
    }

    let mut mm = Mm::new(max_end);
    for (s, e, p) in areas {
        mm.remove(s, e);
        mm.add(s, e, p);
    }
    let execfn = path.to_string();
    let sp = build_stack(&mut space, &mut mm, argv, envp, &execfn, phdr_addr, phentsize, phnum, entry + bias)?;
    let name = argv.first().map(|a| a.rsplit('/').next().unwrap_or(a).to_string()).unwrap_or_default();
    Ok(Image { space, ctx: UserContext::new(entry + bias, sp), mm, name })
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

/// Lays out argc/argv/envp/auxv on the new stack; returns the initial sp.
#[allow(clippy::too_many_arguments)]
fn build_stack(
    space: &mut VmSpace,
    mm: &mut Mm,
    argv: &[String],
    envp: &[String],
    execfn: &str,
    phdr: usize,
    phent: usize,
    phnum: usize,
    entry: usize,
) -> Result<usize, Errno> {
    let strings: usize = argv.iter().chain(envp).map(|s| s.len() + 1).sum::<usize>() + execfn.len() + 1 + 7 + 16;
    if strings > 128 * 1024 {
        return Err(E2BIG);
    }
    // Strings and random bytes at the very top.
    let mut top = STACK_TOP;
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

    let hwcap = crate::abi::hwcap();
    let aux: [(u64, u64); 17] = [
        (3, phdr as u64),
        (4, phent as u64),
        (5, phnum as u64),
        (6, PAGE_SIZE as u64),
        (7, 0),
        (8, 0),
        (9, entry as u64),
        (11, 0),
        (12, 0),
        (13, 0),
        (14, 0),
        (15, platform_p as u64),
        (16, hwcap),
        (17, 100),
        (23, 0),
        (25, random_p as u64),
        (31, execfn_p as u64),
    ];
    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend(arg_p.iter().map(|&p| p as u64));
    words.push(0);
    words.extend(env_p.iter().map(|&p| p as u64));
    words.push(0);
    for (k, v) in aux {
        words.push(k);
        words.push(v);
    }
    words.push(0);
    words.push(0);
    let sp = (top - words.len() * 8) & !0xF;

    let low = page_down(sp);
    space.map_zeroed(low, STACK_TOP - low, Perm::RW).map_err(vm_err)?;
    crate::abi::map_sigpage(space).map_err(vm_err)?;
    let mut table = Vec::with_capacity(words.len() * 8);
    for w in &words {
        table.extend_from_slice(&w.to_le_bytes());
    }
    space.write(sp, &table).map_err(vm_err)?;
    space.write(top, &blob).map_err(vm_err)?;
    let _ = mm;
    Ok(sp)
}
