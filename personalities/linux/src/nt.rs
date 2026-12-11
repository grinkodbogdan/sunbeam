//! The Windows NT personality (spec 7.3), x86-64.
//!
//! A process is tagged with one personality, which decides how its traps
//! are dispatched. Executing a PE image makes the process an NT process:
//! the kernel maps the image and the DLLs it imports (Sunbeam's ntdll,
//! kernel32, ...) from `C:\Windows\System32` (`/windows/system32`), builds
//! the PEB, the process parameters and a TEB per thread (GS base), and
//! starts it in ntdll's `SbProcessStartup`, which runs the DLLs' entry
//! points and then the program's. Its `syscall`s are NT services with
//! Sunbeam's numbers (`sunbeam_nt::service`), carried out by the same
//! process layer as Linux's: address spaces, threads, files (PERS-2). It
//! stays a Linux process to its parent (pid, wait status, signals).
//!
//! Objects: files (the console's handles are the process's descriptors
//! 0-2), events, mutants and threads, in a per-process handle table.
//! Paths: `C:\` is the root of the VFS, `\` becomes `/`.
//!
//! Not yet: Wine's PE DLLs above our ntdll, SEH (a fault ends the
//! process with STATUS_ACCESS_VIOLATION), APCs, I/O completion ports,
//! sections, the registry, GUI.

use crate::fd::OpenFile;
use crate::mm::{page_down, page_up, Mm, STACK_TOP};
use crate::process::{Action, Thread, ThreadSpec};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::task::{self, WaitQueue};
use sbf::user::UserContext;
use sbf::vm::{Perm, VmSpace, PAGE_SIZE};
use sunbeam_kernel::vfs::{self, errno::*};
use sunbeam_nt::pe::{Export, Image, ImportName};
use sunbeam_nt::service::*;

const SYSTEM32: &str = "/windows/system32";
const RCX: usize = 2;
const RDX: usize = 3;
const R8: usize = 7;
const R9: usize = 8;
const R10: usize = 9;

// ---------------------------------------------------------------- objects

pub struct Event {
    signaled: SpinLock<bool>,
    manual: bool,
}

pub struct Mutant {
    /// (owning thread id, recursion count)
    owner: SpinLock<Option<(u32, u32)>>,
}

/// A thread as an NT object: signaled when it exits.
pub struct ThreadObj {
    pub tid: SpinLock<u32>,
    pub exit: SpinLock<Option<u32>>,
}

impl ThreadObj {
    pub fn new() -> Arc<ThreadObj> {
        Arc::new(ThreadObj { tid: SpinLock::new(0), exit: SpinLock::new(None) })
    }
    /// The thread ended with `code` (also when the whole process does).
    pub fn finished(&self, code: u32) {
        let mut e = self.exit.lock();
        if e.is_none() {
            *e = Some(code);
        }
        drop(e);
        WAITS.wake_all();
    }
}

#[derive(Clone)]
enum Obj {
    File(Arc<OpenFile>),
    Event(Arc<Event>),
    Mutant(Arc<Mutant>),
    Thread(Arc<ThreadObj>),
}

/// The NT state of a process: its handle table and allocations.
pub struct NtProcess {
    handles: SpinLock<Vec<Option<Obj>>>,
    /// VirtualAlloc regions: base -> size (for MEM_RELEASE).
    regions: SpinLock<BTreeMap<usize, usize>>,
    /// ntdll!SbThreadStartup (where new threads begin).
    thread_start: usize,
    peb: usize,
}

/// The process is going away: wake its waiters so they notice.
pub fn wake_all() {
    WAITS.wake_all();
}

/// Every NT wait sleeps here; signaling an object wakes them to re-check.
static WAITS: WaitQueue = WaitQueue::new();

impl NtProcess {
    fn insert(&self, o: Obj) -> usize {
        let mut h = self.handles.lock();
        let i = h.iter().position(|e| e.is_none()).unwrap_or_else(|| {
            h.push(None);
            h.len() - 1
        });
        h[i] = Some(o);
        (i + 1) * 4
    }

    fn get(&self, t: &Thread, handle: usize) -> Option<Obj> {
        if handle == usize::MAX - 1 {
            // the pseudo handle of the current thread
            return t.nt_thread.clone().map(Obj::Thread);
        }
        if handle % 4 != 0 || handle == 0 {
            return None;
        }
        self.handles.lock().get(handle / 4 - 1).cloned().flatten()
    }

    fn close(&self, handle: usize) -> bool {
        if handle % 4 != 0 || handle == 0 {
            return false;
        }
        self.handles.lock().get_mut(handle / 4 - 1).and_then(|e| e.take()).is_some()
    }
}

// ---------------------------------------------------------------- loading

/// Whether `path` is a PE image (starts with "MZ" and a PE header).
pub fn is_pe_file(path: &str) -> bool {
    let Ok(node) = vfs::lookup(path, true) else { return false };
    let mut b = [0u8; 512];
    let n = node.read_at(0, &mut b).unwrap_or(0);
    sunbeam_nt::pe::is_pe(&b[..n])
}

struct Module {
    name: String,
    base: usize,
    img: Image,
    bytes: Vec<u8>,
}

fn read_file(path: &str) -> Result<Vec<u8>, u32> {
    let node = vfs::lookup(path, true).map_err(|_| STATUS_DLL_NOT_FOUND)?;
    let mut b = vec![0u8; node.size() as usize];
    node.read_at(0, &mut b).map_err(|_| STATUS_DLL_NOT_FOUND)?;
    Ok(b)
}

fn perm_of(read: bool, write: bool, exec: bool) -> Perm {
    let _ = read;
    Perm { write, exec }
}

/// Maps a PE image at its preferred base (or relocates it into the mmap
/// area), section by section.
fn map_module(space: &mut VmSpace, mm: &mut Mm, name: String, bytes: Vec<u8>) -> Result<Module, u32> {
    let img = Image::parse(&bytes).map_err(|_| STATUS_INVALID_IMAGE_FORMAT)?;
    let size = page_up(img.image_size as usize);
    let want = img.image_base as usize;
    let base = if want != 0 && want + size <= STACK_TOP - crate::mm::STACK_SIZE && !mm.overlaps(want, want + size) {
        want
    } else {
        mm.place(0, size, false).map_err(|_| STATUS_NO_MEMORY)?
    };
    let err = |_| STATUS_NO_MEMORY;
    space.map_zeroed(base, size, Perm::RW).map_err(err)?;
    let hdr = (img.headers_size as usize).min(bytes.len()).min(size);
    space.write(base, &bytes[..hdr]).map_err(err)?;
    for s in &img.sections {
        if s.raw_size > 0 {
            let n = s.raw_size.min(s.virtual_size.max(s.raw_size)) as usize;
            let src = bytes.get(s.raw_offset as usize..s.raw_offset as usize + n).ok_or(STATUS_INVALID_IMAGE_FORMAT)?;
            space.write(base + s.rva as usize, src).map_err(err)?;
        }
    }
    let delta = base.wrapping_sub(want) as u64;
    if delta != 0 {
        for (rva, kind) in img.relocations(&bytes).map_err(|_| STATUS_INVALID_IMAGE_FORMAT)? {
            let at = base + rva as usize;
            match kind {
                10 => {
                    let mut b = [0u8; 8];
                    space.read(at, &mut b).map_err(err)?;
                    space.write(at, &(u64::from_le_bytes(b).wrapping_add(delta)).to_le_bytes()).map_err(err)?;
                }
                3 => {
                    let mut b = [0u8; 4];
                    space.read(at, &mut b).map_err(err)?;
                    space.write(at, &(u32::from_le_bytes(b).wrapping_add(delta as u32)).to_le_bytes()).map_err(err)?;
                }
                _ => return Err(STATUS_INVALID_IMAGE_FORMAT),
            }
        }
    }
    mm.add(base, base + size, Perm::RW);
    Ok(Module { name, base, img, bytes })
}

/// After imports are written: each section gets its own permissions.
fn protect_module(space: &mut VmSpace, mm: &mut Mm, m: &Module) {
    let hdr_end = page_up(m.img.headers_size as usize);
    let _ = space.protect(m.base, hdr_end, Perm::R);
    for s in &m.img.sections {
        let start = m.base + page_down(s.rva as usize);
        let end = m.base + page_up((s.rva + s.virtual_size.max(s.raw_size)) as usize);
        let p = perm_of(s.read, s.write, s.exec);
        let _ = space.protect(start, end - start, p);
        mm.remove(start, end);
        mm.add(start, end, p);
    }
}

fn find_export(mods: &[Module], dll: &str, what: &ImportName, depth: u32) -> Option<usize> {
    let m = mods.iter().find(|m| m.name.eq_ignore_ascii_case(dll))?;
    match m.img.export(&m.bytes, what)? {
        Export::Rva(r) => Some(m.base + r as usize),
        Export::Forward(f) if depth < 4 => {
            let (d, name) = f.split_once('.')?;
            let target = alloc::format!("{}.dll", d);
            find_export(mods, &target, &ImportName::Name(name.to_string()), depth + 1)
        }
        Export::Forward(_) => None,
    }
}

/// What `load` produced: the new image and the NT state.
pub struct Loaded {
    pub space: VmSpace,
    pub mm: Mm,
    pub ctx: UserContext,
    pub nt: Arc<NtProcess>,
    pub name: String,
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect()
}

/// Creates a TEB page for a thread; returns its address.
fn new_teb(space: &mut VmSpace, mm: &mut Mm, peb: usize, pid: u32, tid: u32, stack: (usize, usize)) -> Result<usize, u32> {
    let teb = mm.place(0, PAGE_SIZE, false).map_err(|_| STATUS_NO_MEMORY)?;
    space.map_zeroed(teb, PAGE_SIZE, Perm::RW).map_err(|_| STATUS_NO_MEMORY)?;
    mm.add(teb, teb + PAGE_SIZE, Perm::RW);
    let w = |space: &mut VmSpace, off: usize, v: u64| space.write(teb + off, &v.to_le_bytes());
    let r = w(space, 0x08, stack.1 as u64) // NtTib.StackBase
        .and(w(space, 0x10, stack.0 as u64)) // NtTib.StackLimit
        .and(w(space, 0x30, teb as u64)) // NtTib.Self
        .and(w(space, 0x40, pid as u64)) // ClientId
        .and(w(space, 0x48, tid as u64))
        .and(w(space, 0x60, peb as u64));
    r.map_err(|_| STATUS_NO_MEMORY)?;
    Ok(teb)
}

/// Loads a PE program for `t` (whose descriptors 0-2 become the standard
/// handles). Errors are NTSTATUS values.
pub fn load(t: &Thread, path: &str, argv: &[String]) -> Result<Loaded, u32> {
    let bytes = read_file(path).map_err(|_| STATUS_OBJECT_NAME_NOT_FOUND)?;
    let probe = Image::parse(&bytes).map_err(|_| STATUS_INVALID_IMAGE_FORMAT)?;
    if probe.is_dll {
        return Err(STATUS_INVALID_IMAGE_FORMAT);
    }
    let mut space = VmSpace::new().map_err(|_| STATUS_NO_MEMORY)?;
    let mut mm = Mm::new(0x1000_0000);
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    // The program first, then ntdll, then whatever is imported.
    let mut mods = vec![map_module(&mut space, &mut mm, name.clone(), bytes)?];
    mods.push(map_module(&mut space, &mut mm, "ntdll.dll".into(), read_file(&alloc::format!("{}/ntdll.dll", SYSTEM32))?)?);
    let mut i = 0;
    while i < mods.len() {
        let needed: Vec<String> = mods[i].img.imports.iter().map(|im| im.dll.to_ascii_lowercase()).collect();
        for dll in needed {
            if !mods.iter().any(|m| m.name.eq_ignore_ascii_case(&dll)) {
                let b = read_file(&alloc::format!("{}/{}", SYSTEM32, dll)).inspect_err(|_| {
                    sbf::kprintln!("[nt] {}: {} not found in C:\\Windows\\System32", path, dll);
                })?;
                mods.push(map_module(&mut space, &mut mm, dll, b)?);
            }
        }
        i += 1;
    }
    // Imports.
    for m in &mods {
        for im in &m.img.imports {
            for (slot, what) in &im.symbols {
                let addr = find_export(&mods, &im.dll, what, 0).ok_or_else(|| {
                    let n = match what {
                        ImportName::Name(n) => n.clone(),
                        ImportName::Ordinal(o) => alloc::format!("#{}", o),
                    };
                    sbf::kprintln!("[nt] {}: {}!{} not found", path, im.dll, n);
                    STATUS_ENTRYPOINT_NOT_FOUND
                })?;
                space.write(m.base + *slot as usize, &(addr as u64).to_le_bytes()).map_err(|_| STATUS_NO_MEMORY)?;
            }
        }
    }
    for m in &mods {
        protect_module(&mut space, &mut mm, m);
    }
    let ntdll = |sym: &str| find_export(&mods, "ntdll.dll", &ImportName::Name(sym.into()), 0).ok_or(STATUS_ENTRYPOINT_NOT_FOUND);
    let (process_start, thread_start) = (ntdll("SbProcessStartup")?, ntdll("SbThreadStartup")?);

    // PEB, process parameters, command line, startup block: one region.
    let area = mm.place(0, 4 * PAGE_SIZE, false).map_err(|_| STATUS_NO_MEMORY)?;
    space.map_zeroed(area, 4 * PAGE_SIZE, Perm::RW).map_err(|_| STATUS_NO_MEMORY)?;
    mm.add(area, area + 4 * PAGE_SIZE, Perm::RW);
    let (peb, params, cmd, startup) = (area, area + 0x400, area + 0x800, area + 2 * PAGE_SIZE);
    let nt = Arc::new(NtProcess { handles: SpinLock::new(Vec::new()), regions: SpinLock::new(BTreeMap::new()), thread_start, peb });
    // Standard handles: the process's descriptors 0, 1, 2.
    let std: Vec<u64> = (0..3).map(|fd| t.fds.get(fd).map(|f| nt.insert(Obj::File(f)) as u64).unwrap_or(0)).collect();
    let cmdline = argv.iter().map(|a| if a.contains(' ') { alloc::format!("\"{}\"", a) } else { a.clone() }).collect::<Vec<_>>().join(" ");
    let mut cmd16 = utf16(&cmdline);
    cmd16.truncate(0x7FC);
    let mut wr = |at: usize, data: &[u8]| space.write(at, data).map_err(|_| STATUS_NO_MEMORY);
    wr(peb + 0x10, &(mods[0].base as u64).to_le_bytes())?; // ImageBaseAddress
    wr(peb + 0x20, &(params as u64).to_le_bytes())?; // ProcessParameters
    wr(params + 0x20, &std[0].to_le_bytes())?;
    wr(params + 0x28, &std[1].to_le_bytes())?;
    wr(params + 0x30, &std[2].to_le_bytes())?;
    // CommandLine: UNICODE_STRING { Length, MaximumLength, pad, Buffer }
    wr(params + 0x70, &(cmd16.len() as u16).to_le_bytes())?;
    wr(params + 0x72, &(cmd16.len() as u16 + 2).to_le_bytes())?;
    wr(params + 0x78, &(cmd as u64).to_le_bytes())?;
    wr(cmd, &cmd16)?;
    // Startup block: exe entry, then the DLLs, dependencies first.
    let mut block: Vec<u64> = vec![(mods[0].base + mods[0].img.entry as usize) as u64, (mods.len() - 1) as u64];
    for m in mods.iter().skip(1).rev() {
        block.push(m.base as u64);
        block.push(if m.img.entry != 0 { (m.base + m.img.entry as usize) as u64 } else { 0 });
    }
    let b: Vec<u8> = block.iter().flat_map(|v| v.to_le_bytes()).collect();
    wr(startup, &b)?;

    // The main thread: Linux's stack area, its TEB, then SbProcessStartup.
    let sp = (STACK_TOP - 0x1000) & !0xF;
    mm.add(STACK_TOP - crate::mm::STACK_SIZE, STACK_TOP, Perm::RW); // faulted in on use
    let teb = new_teb(&mut space, &mut mm, peb, t.info.pid, t.tid, (STACK_TOP - crate::mm::STACK_SIZE, STACK_TOP))?;
    let mut ctx = UserContext::new(process_start, sp - 8 - 32); // as after a call: room for the home area
    ctx.gprs_mut()[RCX] = startup as u64;
    ctx.set_gs_base(teb);
    Ok(Loaded { space, mm, ctx, nt, name })
}

// ---------------------------------------------------------------- services

fn arg(t: &Thread, i: usize) -> usize {
    let g = t.ctx.gprs();
    match i {
        0 => g[R10] as usize,
        1 => g[RDX] as usize,
        2 => g[R8] as usize,
        3 => g[R9] as usize,
        _ => 0,
    }
}

/// Stack arguments (5th and later): above the return address and the
/// 32-byte home area.
fn stack_args(t: &mut Thread, n: usize) -> Result<Vec<usize>, u32> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let b = t.read_mem(t.ctx.sp() + 0x28, 8 * n).map_err(|_| STATUS_ACCESS_VIOLATION)?;
    Ok(b.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap_or([0; 8])) as usize).collect())
}

fn put_u64(t: &mut Thread, at: usize, v: u64) -> Result<(), u32> {
    if at == 0 {
        return Ok(());
    }
    t.write_mem(at, &v.to_le_bytes()).map_err(|_| STATUS_ACCESS_VIOLATION)
}

fn get_u64(t: &mut Thread, at: usize) -> Result<u64, u32> {
    let b = t.read_mem(at, 8).map_err(|_| STATUS_ACCESS_VIOLATION)?;
    Ok(u64::from_le_bytes(b.try_into().map_err(|_| STATUS_ACCESS_VIOLATION)?))
}

fn io_status(t: &mut Thread, iosb: usize, status: u32, info: usize) -> Result<(), u32> {
    put_u64(t, iosb, status as u64)?;
    put_u64(t, iosb + 8, info as u64)
}

fn errno_status(e: Errno) -> u32 {
    match e {
        ENOENT => STATUS_OBJECT_NAME_NOT_FOUND,
        ENOTDIR => STATUS_OBJECT_PATH_NOT_FOUND,
        EEXIST => STATUS_OBJECT_NAME_COLLISION,
        EACCES | EPERM => STATUS_ACCESS_DENIED,
        EISDIR => STATUS_FILE_IS_A_DIRECTORY,
        ENOMEM => STATUS_NO_MEMORY,
        EBADF => STATUS_INVALID_HANDLE,
        _ => STATUS_INVALID_PARAMETER,
    }
}

/// OBJECT_ATTRIBUTES -> a VFS path ("\??\C:\a\b" -> "/a/b").
fn object_path(t: &mut Thread, oa: usize) -> Result<String, u32> {
    let name = get_u64(t, oa + 16)? as usize;
    if name == 0 {
        return Err(STATUS_OBJECT_NAME_INVALID);
    }
    let hdr = t.read_mem(name, 16).map_err(|_| STATUS_ACCESS_VIOLATION)?;
    let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
    let buf = u64::from_le_bytes(hdr[8..16].try_into().unwrap_or([0; 8])) as usize;
    let raw = t.read_mem(buf, len.min(1024)).map_err(|_| STATUS_ACCESS_VIOLATION)?;
    let units: Vec<u16> = raw.chunks(2).map(|c| u16::from_le_bytes([c[0], c.get(1).copied().unwrap_or(0)])).collect();
    let s = String::from_utf16(&units).map_err(|_| STATUS_OBJECT_NAME_INVALID)?;
    let s = s.strip_prefix("\\??\\").unwrap_or(&s);
    let rest = match s.as_bytes() {
        [d, b':', b'\\', ..] if d.eq_ignore_ascii_case(&b'c') => &s[3..],
        [d, b':'] if d.eq_ignore_ascii_case(&b'c') => "",
        _ => return Err(STATUS_OBJECT_PATH_NOT_FOUND),
    };
    Ok(alloc::format!("/{}", rest.replace('\\', "/")))
}

fn signaled(t: &Thread, o: &Obj) -> bool {
    match o {
        Obj::Event(e) => *e.signaled.lock(),
        Obj::Mutant(m) => m.owner.lock().is_none_or(|(tid, _)| tid == t.tid),
        Obj::Thread(th) => th.exit.lock().is_some(),
        Obj::File(_) => true,
    }
}

/// Takes a signaled object (auto-reset events reset; mutants are owned).
fn acquire(t: &Thread, o: &Obj) {
    match o {
        Obj::Event(e) if !e.manual => *e.signaled.lock() = false,
        Obj::Mutant(m) => {
            let mut g = m.owner.lock();
            *g = Some(match *g {
                Some((tid, n)) if tid == t.tid => (tid, n + 1),
                _ => (t.tid, 1),
            });
        }
        _ => {}
    }
}

/// Waits for `objs` (all of them, or any); timeout in 100 ns units,
/// negative = relative, None = forever.
fn wait(t: &mut Thread, objs: &[Obj], all: bool, timeout: Option<i64>) -> u32 {
    static TAKE: SpinLock<()> = SpinLock::new(());
    let deadline = timeout.map(|v| {
        let now = sbf::time::uptime_us() as i64;
        if v < 0 { now - v / 10 } else { now } // absolute times: treated as now
    });
    let info = t.info.clone();
    loop {
        {
            let _g = TAKE.lock();
            if all {
                if objs.iter().all(|o| signaled(t, o)) {
                    objs.iter().for_each(|o| acquire(t, o));
                    return STATUS_WAIT_0;
                }
            } else if let Some(i) = objs.iter().position(|o| signaled(t, o)) {
                acquire(t, &objs[i]);
                return STATUS_WAIT_0 + i as u32;
            }
        }
        if info.killed() {
            return STATUS_TIMEOUT;
        }
        match deadline {
            Some(d) => {
                let now = sbf::time::uptime_us() as i64;
                if now >= d {
                    return STATUS_TIMEOUT;
                }
                task::sleep_ms(((d - now) / 1000).clamp(1, 5) as u64);
            }
            None => {
                let ready = || objs.iter().any(|o| signaled(t, o)) || info.killed();
                WAITS.wait_until(ready);
            }
        }
    }
}

fn timeout_arg(t: &mut Thread, p: usize) -> Result<Option<i64>, u32> {
    if p == 0 { Ok(None) } else { Ok(Some(get_u64(t, p)? as i64)) }
}

/// One NT service; returns what to do with the thread.
pub fn dispatch(t: &mut Thread) -> Action {
    let nr = t.ctx.syscall_number() & 0xFFFF;
    match service(t, nr) {
        Ok(Some(a)) => a,
        Ok(None) => Action::Return(STATUS_SUCCESS as isize),
        Err(s) => Action::Return(s as i32 as isize),
    }
}

fn status(v: u32) -> Result<Option<Action>, u32> {
    Ok(Some(Action::Return(v as isize)))
}

fn service(t: &mut Thread, nr: usize) -> Result<Option<Action>, u32> {
    let nt = t.nt.clone().ok_or(STATUS_NOT_IMPLEMENTED)?;
    let a: [usize; 4] = core::array::from_fn(|i| arg(t, i));
    match nr {
        NT_CLOSE => {
            if nt.close(a[0]) { Ok(None) } else { Err(STATUS_INVALID_HANDLE) }
        }
        NT_WRITE_FILE | NT_READ_FILE => {
            let s = stack_args(t, 4)?; // iosb, buffer, length, byte offset
            let Some(Obj::File(f)) = nt.get(t, a[0]) else { return Err(STATUS_INVALID_HANDLE) };
            let (iosb, buf, len, offp) = (s[0], s[1], s[2] as u32 as usize, s[3]);
            let pos = if offp != 0 { Some(get_u64(t, offp)?).filter(|&v| v as i64 >= 0) } else { None };
            if nr == NT_WRITE_FILE {
                let data = t.read_mem(buf, len).map_err(|_| STATUS_ACCESS_VIOLATION)?;
                let n = crate::syscall::file_write(t, &f, &data, pos).map_err(errno_status)?;
                io_status(t, iosb, 0, n)?;
            } else {
                let data = crate::syscall::file_read(t, &f, len, pos).map_err(errno_status)?;
                if data.is_empty() && len > 0 && !f.path.starts_with("/dev/") {
                    io_status(t, iosb, STATUS_END_OF_FILE, 0)?;
                    return Err(STATUS_END_OF_FILE);
                }
                t.write_mem(buf, &data).map_err(|_| STATUS_ACCESS_VIOLATION)?;
                io_status(t, iosb, 0, data.len())?;
            }
            Ok(None)
        }
        NT_ALLOCATE_VIRTUAL_MEMORY => {
            // (process, *base, zero_bits, *size, type, protect)
            let s = stack_args(t, 2)?;
            let protect = s[1] as u32;
            let (base, size) = (get_u64(t, a[1])? as usize, get_u64(t, a[3])? as usize);
            let size = page_up(size.max(1));
            let perm = match protect & 0xFF {
                0x02 | 0x01 => Perm::R,
                0x20 => Perm { write: false, exec: true },
                0x40 => Perm { write: true, exec: true },
                _ => Perm::RW,
            };
            let at = {
                let mut mm = t.mm.lock();
                let at = mm.place(page_down(base), size, base != 0).map_err(|_| STATUS_NO_MEMORY)?;
                if !mm.overlaps(at, at + size) {
                    mm.add(at, at + size, perm); // committed on first touch
                }
                at
            };
            nt.regions.lock().insert(at, size);
            put_u64(t, a[1], at as u64)?;
            put_u64(t, a[3], size as u64)?;
            Ok(None)
        }
        NT_FREE_VIRTUAL_MEMORY => {
            let base = page_down(get_u64(t, a[1])? as usize);
            let size = nt.regions.lock().remove(&base).ok_or(STATUS_INVALID_PARAMETER)?;
            {
                let mut mm = t.mm.lock();
                t.space.lock().unmap(base, size);
                mm.remove(base, base + size);
            }
            put_u64(t, a[2], size as u64)?;
            Ok(None)
        }
        NT_PROTECT_VIRTUAL_MEMORY => {
            let s = stack_args(t, 1)?;
            let (base, size) = (page_down(get_u64(t, a[1])? as usize), page_up(get_u64(t, a[2])? as usize));
            let perm = match a[3] as u32 & 0xFF {
                0x02 | 0x01 => Perm::R,
                0x20 => Perm { write: false, exec: true },
                0x40 => Perm { write: true, exec: true },
                _ => Perm::RW,
            };
            t.mm.lock().protect(&mut t.space.lock(), base, base + size, perm).map_err(|_| STATUS_INVALID_PARAMETER)?;
            put_u64(t, s[0], 4)?;
            Ok(None)
        }
        NT_TERMINATE_PROCESS => {
            if a[0] != usize::MAX && a[0] != 0 {
                return Err(STATUS_NOT_IMPLEMENTED);
            }
            if let Some(th) = &t.nt_thread {
                th.finished(a[1] as u32);
            }
            Ok(Some(Action::Exit(((a[1] as i32) & 0xFF) << 8)))
        }
        NT_TERMINATE_THREAD => {
            if a[0] != usize::MAX - 1 {
                return Err(STATUS_NOT_IMPLEMENTED);
            }
            if let Some(th) = &t.nt_thread {
                th.finished(a[1] as u32);
            }
            Ok(Some(Action::ExitThread(((a[1] as i32) & 0xFF) << 8)))
        }
        SB_CREATE_THREAD => {
            // (start, parameter, &thread_id) -> handle
            let (start, param, tid_out) = (a[0], a[1], a[2]);
            const STACK: usize = 256 * 1024;
            let stack = {
                let mut mm = t.mm.lock();
                let at = mm.place(0, STACK, false).map_err(|_| STATUS_NO_MEMORY)?;
                mm.add(at, at + STACK, Perm::RW);
                at
            };
            let teb = {
                let mut mm = t.mm.lock();
                let mut vm = t.space.lock();
                new_teb(&mut vm, &mut mm, nt.peb, t.info.pid, 0, (stack, stack + STACK))?
            };
            let obj = ThreadObj::new();
            let pc = nt.thread_start;
            let sp = stack + STACK - 8 - 32 - 16;
            let spec = ThreadSpec {
                stack: sp,
                tls: None,
                share_files: true,
                set_child_tid: 0,
                clear_child_tid: 0,
                setup: Some(alloc::boxed::Box::new(move |ctx: &mut UserContext| {
                    ctx.set_pc(pc);
                    ctx.gprs_mut()[RCX] = start as u64;
                    ctx.gprs_mut()[RDX] = param as u64;
                    ctx.set_gs_base(teb);
                })),
                nt_thread: Some(obj.clone()),
            };
            let tid = crate::process::spawn_thread(t, spec).map_err(|_| STATUS_NO_MEMORY)?;
            *obj.tid.lock() = tid;
            t.write_mem(teb + 0x48, &(tid as u64).to_le_bytes()).map_err(|_| STATUS_ACCESS_VIOLATION)?;
            if tid_out != 0 {
                t.write_u32(tid_out, tid).map_err(|_| STATUS_ACCESS_VIOLATION)?;
            }
            status(nt.insert(Obj::Thread(obj)) as u32)
        }
        NT_CREATE_EVENT => {
            let s = stack_args(t, 1)?;
            let ev = Arc::new(Event { signaled: SpinLock::new(s[0] & 0xFF != 0), manual: a[3] as u32 == 0 });
            let h = nt.insert(Obj::Event(ev));
            put_u64(t, a[0], h as u64)?;
            Ok(None)
        }
        NT_SET_EVENT | NT_RESET_EVENT => {
            let Some(Obj::Event(e)) = nt.get(t, a[0]) else { return Err(STATUS_INVALID_HANDLE) };
            let prev = core::mem::replace(&mut *e.signaled.lock(), nr == NT_SET_EVENT);
            if a[1] != 0 {
                t.write_u32(a[1], prev as u32).map_err(|_| STATUS_ACCESS_VIOLATION)?;
            }
            WAITS.wake_all();
            Ok(None)
        }
        NT_CREATE_MUTANT => {
            let owner = (a[3] & 0xFF != 0).then_some((t.tid, 1));
            let h = nt.insert(Obj::Mutant(Arc::new(Mutant { owner: SpinLock::new(owner) })));
            put_u64(t, a[0], h as u64)?;
            Ok(None)
        }
        NT_RELEASE_MUTANT => {
            let Some(Obj::Mutant(m)) = nt.get(t, a[0]) else { return Err(STATUS_INVALID_HANDLE) };
            {
                let mut g = m.owner.lock();
                match *g {
                    Some((tid, n)) if tid == t.tid => *g = if n > 1 { Some((tid, n - 1)) } else { None },
                    _ => return Err(STATUS_MUTANT_NOT_OWNED),
                }
            }
            WAITS.wake_all();
            Ok(None)
        }
        NT_WAIT_FOR_SINGLE_OBJECT => {
            let o = nt.get(t, a[0]).ok_or(STATUS_INVALID_HANDLE)?;
            let timeout = timeout_arg(t, a[2])?;
            status(wait(t, &[o], false, timeout))
        }
        NT_WAIT_FOR_MULTIPLE_OBJECTS => {
            let s = stack_args(t, 1)?;
            let n = a[0].min(64);
            let raw = t.read_mem(a[1], 8 * n).map_err(|_| STATUS_ACCESS_VIOLATION)?;
            let mut objs = Vec::new();
            for c in raw.chunks(8) {
                let h = u64::from_le_bytes(c.try_into().unwrap_or([0; 8])) as usize;
                objs.push(nt.get(t, h).ok_or(STATUS_INVALID_HANDLE)?);
            }
            let timeout = timeout_arg(t, s[0])?;
            status(wait(t, &objs, a[2] == 0, timeout))
        }
        NT_DELAY_EXECUTION => {
            let v = get_u64(t, a[1])? as i64;
            let us = if v < 0 { (-v / 10) as u64 } else { 0 };
            let deadline = sbf::time::uptime_us() + us;
            while sbf::time::uptime_us() < deadline && !t.info.killed() {
                task::sleep_ms((deadline - sbf::time::uptime_us()).div_ceil(1000).min(20));
            }
            Ok(None)
        }
        NT_YIELD_EXECUTION => {
            task::yield_now();
            Ok(None)
        }
        NT_QUERY_PERFORMANCE_COUNTER => {
            put_u64(t, a[0], sbf::time::uptime_us())?;
            put_u64(t, a[1], 1_000_000)?;
            Ok(None)
        }
        NT_QUERY_SYSTEM_TIME => {
            // 100 ns since 1601; the clock starts at 2026-01-01 here.
            const EPOCH_2026: u64 = 134_116_992_000_000_000;
            put_u64(t, a[0], EPOCH_2026 + sbf::time::uptime_us() * 10)?;
            Ok(None)
        }
        NT_CREATE_FILE => {
            // (*handle, access, oa, iosb, alloc, attrs, share, disposition, options, ...)
            let s = stack_args(t, 5)?;
            let (access, disposition, options) = (a[1] as u32, s[3] as u32, s[4] as u32);
            let path = object_path(t, a[2])?;
            let read = access & (0x8000_0000 | 0x1 | 0x1000_0000) != 0;
            let write = access & (0x4000_0000 | 0x2 | 0x4 | 0x1000_0000) != 0;
            let mut flags = match (read, write) {
                (_, false) => 0,
                (false, true) => crate::fd::O_WRONLY,
                (true, true) => crate::fd::O_RDWR,
            };
            flags |= match disposition {
                0 | 5 => crate::fd::O_CREAT | crate::fd::O_TRUNC, // SUPERSEDE, OVERWRITE_IF
                2 => crate::fd::O_CREAT | crate::fd::O_EXCL,      // CREATE
                3 => crate::fd::O_CREAT,                          // OPEN_IF
                4 => crate::fd::O_TRUNC,                          // OVERWRITE
                _ => 0,                                           // OPEN
            };
            if options & 0x1 != 0 {
                flags |= crate::fd::O_DIRECTORY;
            }
            let f = crate::syscall::open_path(t, path.clone(), flags, 0o644).map_err(|e| {
                // A missing parent directory is a path error, not a name error.
                let parent_missing = path.rsplit_once('/').is_some_and(|(d, _)| !d.is_empty() && vfs::lookup(d, true).is_err());
                if e == ENOENT && parent_missing { STATUS_OBJECT_PATH_NOT_FOUND } else { errno_status(e) }
            })?;
            let h = nt.insert(Obj::File(f));
            put_u64(t, a[0], h as u64)?;
            io_status(t, a[3], 0, 1)?;
            Ok(None)
        }
        SB_QUERY_FILE_SIZE => {
            let Some(Obj::File(f)) = nt.get(t, a[0]) else { return Err(STATUS_INVALID_HANDLE) };
            let size = match &f.kind {
                crate::fd::Kind::Node(n) => n.size(),
                _ => 0,
            };
            put_u64(t, a[1], size)?;
            Ok(None)
        }
        SB_DELETE_FILE => {
            let path = object_path(t, a[0])?;
            let (dir, name) = vfs::lookup_parent(&path).map_err(errno_status)?;
            dir.unlink(&name, false).map_err(errno_status)?;
            Ok(None)
        }
        _ => {
            sbf::kprintln!("[nt] unimplemented service {}", nr);
            Err(STATUS_NOT_IMPLEMENTED)
        }
    }
}
