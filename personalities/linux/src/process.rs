//! Linux processes on SBF tasks.

use crate::fd::FdTable;
#[cfg(target_pointer_width = "64")]
use crate::mm::page_down;
use crate::mm::Mm;
use crate::signal::{self, SigAction, SIGCHLD};
use crate::{abi, elf, syscall, tty};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::kprintln;
use sbf::sync::SpinLock;
use sbf::task::{self, WaitQueue};
use sbf::user::{self, ExceptionKind, Exit, UserContext};
use sbf::vm::{VmSpace, PAGE_SIZE};
use sunbeam_kernel::vfs::errno::*;

pub use crate::signal::NSIG;
/// Size of a user pointer.
pub const PTR: usize = core::mem::size_of::<usize>();
/// Whether user address spaces are translated (false on Sunbeam-M).
pub const MMU: bool = sbf::vm::MMU;
pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGBUS: u32 = 7;
pub const SIGFPE: u32 = 8;
pub const SIGSEGV: u32 = 11;
pub const SIGPIPE: u32 = 13;

/// Shared, externally visible state of a process (in the process table).
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: SpinLock<u32>,
    pub pgid: SpinLock<u32>,
    pub sid: SpinLock<u32>,
    pub name: SpinLock<String>,
    /// Wait status once the process has exited (zombie).
    pub status: SpinLock<Option<i32>>,
    /// argv joined with NULs (/proc/<pid>/cmdline).
    pub cmdline: SpinLock<String>,
    /// Absolute path of the program (/proc/<pid>/exe). NOMMU programs
    /// such as BusyBox re-exec themselves through it instead of forking.
    pub exe: SpinLock<String>,
    /// (virtual size, resident) in KiB, refreshed by the process itself.
    pub mem_kb: SpinLock<(usize, usize)>,
    pub pending: SpinLock<u64>,
    pub blocked: SpinLock<u64>,
    pub actions: SpinLock<[SigAction; NSIG]>,
    /// False while this process is a vfork child that has not yet exec'd
    /// or exited: its parent sleeps until then.
    pub vfork_done: SpinLock<bool>,
    /// Without an MMU a vfork child runs on its parent's memory itself
    /// (address space and mappings, so its mmaps are the parent's too, as
    /// with CLONE_VM); they come back here when it execs or exits.
    pub vfork_mem: SpinLock<Option<(VmSpace, Mm)>>,
}

impl ProcInfo {
    /// A signal is waiting to be delivered: blocking calls return EINTR.
    pub fn killed(&self) -> bool {
        signal::deliverable(self) != 0
    }
}

static PROCS: SpinLock<BTreeMap<u32, Arc<ProcInfo>>> = SpinLock::new(BTreeMap::new());
/// Kernel task -> Linux pid, for /proc/self.
static TASK_PID: SpinLock<BTreeMap<u32, u32>> = SpinLock::new(BTreeMap::new());

pub fn current_pid() -> Option<u32> {
    TASK_PID.lock().get(&task::current().as_u32()).copied()
}
static NEXT_PID: SpinLock<u32> = SpinLock::new(1);
/// Woken whenever a process exits or a signal arrives.
pub static EVENTS: WaitQueue = WaitQueue::new();

pub fn lookup(pid: u32) -> Option<Arc<ProcInfo>> {
    PROCS.lock().get(&pid).cloned()
}

pub fn all() -> Vec<Arc<ProcInfo>> {
    PROCS.lock().values().cloned().collect()
}

fn new_info(ppid: u32, pgid: Option<u32>, sid: u32, name: &str, actions: [SigAction; NSIG], blocked: u64) -> Arc<ProcInfo> {
    let pid = {
        let mut n = NEXT_PID.lock();
        let p = *n;
        *n += 1;
        p
    };
    let info = Arc::new(ProcInfo {
        pid,
        ppid: SpinLock::new(ppid),
        pgid: SpinLock::new(pgid.unwrap_or(pid)),
        sid: SpinLock::new(if sid == 0 { pid } else { sid }),
        name: SpinLock::new(String::from(name)),
        status: SpinLock::new(None),
        cmdline: SpinLock::new(String::new()),
        exe: SpinLock::new(String::new()),
        mem_kb: SpinLock::new((0, 0)),
        pending: SpinLock::new(0),
        blocked: SpinLock::new(blocked),
        actions: SpinLock::new(actions),
        vfork_done: SpinLock::new(true),
        vfork_mem: SpinLock::new(None),
    });
    PROCS.lock().insert(pid, info.clone());
    info
}

pub fn signal(target: &ProcInfo, sig: u32) {
    signal::send(target, sig);
}

pub fn signal_group(pgid: u32, sig: u32) -> usize {
    let targets: Vec<_> = all().into_iter().filter(|p| *p.pgid.lock() == pgid).collect();
    for p in &targets {
        signal(p, sig);
    }
    targets.len()
}

/// The private half of a process: owned by its task.
pub struct Thread {
    pub info: Arc<ProcInfo>,
    pub space: VmSpace,
    pub ctx: UserContext,
    pub mm: Mm,
    pub fds: FdTable,
    pub cwd: String,
    pub umask: u32,
    pub clear_child_tid: usize,
    /// Mask to restore after a handler interrupted rt_sigsuspend.
    pub restore_mask: Option<u64>,
}

pub enum Action {
    Return(isize),
    /// execve replaced the image; do not touch the new registers.
    Replaced,
    Exit(i32),
}

impl Thread {
    /// Without an MMU nothing faults in: `VmSpace` checks every access.
    #[cfg(target_pointer_width = "32")]
    fn ensure(&mut self, _addr: usize, _len: usize, _write: bool) -> Result<(), Errno> {
        Ok(())
    }

    /// Makes sure [addr, addr+len) is mapped (faulting pages in).
    #[cfg(target_pointer_width = "64")]
    fn ensure(&mut self, addr: usize, len: usize, write: bool) -> Result<(), Errno> {
        if len == 0 {
            return Ok(());
        }
        let end = addr.checked_add(len).ok_or(EFAULT)?;
        let mut p = page_down(addr);
        while p < end {
            match self.space.perm_at(p) {
                Some(perm) if write && !perm.write => return Err(EFAULT),
                Some(_) => {}
                None => {
                    if !self.mm.fault(&mut self.space, p, write) {
                        return Err(EFAULT);
                    }
                }
            }
            p += PAGE_SIZE;
        }
        Ok(())
    }

    pub fn read_mem(&mut self, addr: usize, len: usize) -> Result<Vec<u8>, Errno> {
        if len > 64 << 20 {
            return Err(EINVAL);
        }
        self.ensure(addr, len, false)?;
        let mut v = Vec::new();
        v.try_reserve_exact(len).map_err(|_| ENOMEM)?;
        v.resize(len, 0);
        self.space.read(addr, &mut v).map_err(|_| EFAULT)?;
        Ok(v)
    }

    pub fn write_mem(&mut self, addr: usize, data: &[u8]) -> Result<(), Errno> {
        self.ensure(addr, data.len(), true)?;
        self.space.write(addr, data).map_err(|_| EFAULT)
    }

    pub fn read_u64(&mut self, addr: usize) -> Result<u64, Errno> {
        let b = self.read_mem(addr, 8)?;
        Ok(u64::from_le_bytes(b.try_into().map_err(|_| EFAULT)?))
    }

    pub fn write_u64(&mut self, addr: usize, v: u64) -> Result<(), Errno> {
        self.write_mem(addr, &v.to_le_bytes())
    }

    pub fn write_u32(&mut self, addr: usize, v: u32) -> Result<(), Errno> {
        self.write_mem(addr, &v.to_le_bytes())
    }

    /// A user pointer or `long` (native width).
    pub fn read_ptr(&mut self, addr: usize) -> Result<usize, Errno> {
        let b = self.read_mem(addr, PTR)?;
        let mut w = [0u8; PTR];
        w.copy_from_slice(&b);
        Ok(usize::from_le_bytes(w))
    }

    pub fn write_ptr(&mut self, addr: usize, v: usize) -> Result<(), Errno> {
        self.write_mem(addr, &v.to_le_bytes())
    }

    /// Bytes readable from `a` without crossing into a possibly unmapped
    /// page (MMU) or past the end of its region (no MMU).
    fn readable_run(&self, a: usize) -> usize {
        let page = PAGE_SIZE - a % PAGE_SIZE;
        #[cfg(target_pointer_width = "32")]
        if let Some((_, end, _)) = self.space.region(a) {
            return page.min(end - a);
        }
        page
    }

    /// A NUL-terminated string from user memory (at most `max` bytes).
    pub fn read_cstr(&mut self, addr: usize, max: usize) -> Result<String, Errno> {
        let mut out = Vec::new();
        let mut a = addr;
        loop {
            let chunk = self.readable_run(a).min(max + 1 - out.len());
            let bytes = self.read_mem(a, chunk)?;
            if let Some(i) = bytes.iter().position(|&b| b == 0) {
                out.extend_from_slice(&bytes[..i]);
                return String::from_utf8(out).map_err(|_| EINVAL);
            }
            out.extend_from_slice(&bytes);
            if out.len() > max {
                return Err(ENAMETOOLONG);
            }
            a += chunk;
        }
    }

    /// NULL-terminated array of string pointers (argv / envp).
    pub fn read_str_array(&mut self, addr: usize) -> Result<Vec<String>, Errno> {
        let mut v = Vec::new();
        if addr == 0 {
            return Ok(v);
        }
        for i in 0..4096 {
            let p = self.read_ptr(addr + PTR * i)?;
            if p == 0 {
                return Ok(v);
            }
            v.push(self.read_cstr(p, 128 * 1024)?);
        }
        Err(E2BIG)
    }

    pub fn abs_path(&self, p: &str) -> String {
        sunbeam_kernel::vfs::normalize(&self.cwd, p)
    }

    pub fn refresh_stats(&self) {
        let (own, shared) = self.space.resident();
        let vsz: usize = self.mm.vmas.iter().map(|v| v.end - v.start).sum();
        *self.info.mem_kb.lock() = (vsz / 1024, (own + shared) * PAGE_SIZE / 1024);
    }

    /// The process main loop: run user code, handle what comes back.
    fn run(mut self) {
        TASK_PID.lock().insert(task::current().as_u32(), self.info.pid);
        if !*self.info.vfork_done.lock() {
            if let Some((space, mm)) = self.info.vfork_mem.lock().take() {
                (self.space, self.mm) = (space, mm);
            }
        }
        if self.clear_child_tid != 0 {
            let _ = self.write_u32(self.clear_child_tid, self.info.pid);
        }
        self.refresh_stats();
        if self.info.pid == 1 {
            sbf::bootchart::mark("first userspace");
            let us = sbf::time::uptime_us();
            kprintln!("[linux] kernel entry to first user instruction: {}.{:03} ms (budget 500 ms)", us / 1000, us % 1000);
        }
        let mut calls: u32 = 0;
        loop {
            calls = calls.wrapping_add(1);
            if calls % 32 == 0 {
                self.refresh_stats();
            }
            if let Some(status) = signal::deliver(&mut self) {
                return self.exit(status & 0x7F);
            }
            match user::run(&self.space, &mut self.ctx) {
                Exit::Syscall => {
                    let native = self.ctx.syscall_number();
                    let arg0 = self.ctx.arg(0);
                    match syscall::dispatch(&mut self) {
                    Action::Return(v) => {
                        let nr = abi::normalize(native, [0; 6]).map_or(usize::MAX, |n| n.0);
                        if v == -(EINTR as isize) && syscall::restartable(nr) && signal::restartable(&self.info) {
                            // SA_RESTART: re-execute the syscall after the handler.
                            abi::restart(&mut self.ctx, native, arg0);
                        } else {
                            self.ctx.set_return(v as usize);
                        }
                    }
                    Action::Replaced => {}
                    Action::Exit(status) => return self.exit(status),
                    }
                }
                Exit::PageFault { addr, write, .. } => {
                    if !self.mm.fault(&mut self.space, addr, write) {
                        self.report("segmentation fault", addr);
                        return self.exit(SIGSEGV as i32);
                    }
                }
                Exit::Exception { kind, pc } => {
                    let (what, sig) = match kind {
                        ExceptionKind::DivideError => ("divide error", SIGFPE),
                        ExceptionKind::IllegalInstruction => ("illegal instruction", SIGILL),
                        ExceptionKind::Breakpoint => ("breakpoint", SIGTRAP),
                        ExceptionKind::Alignment => ("alignment fault", SIGBUS),
                        ExceptionKind::Other(_) => ("general protection fault", SIGSEGV),
                    };
                    self.report(what, pc);
                    return self.exit(sig as i32);
                }
            }
        }
    }

    /// A vfork child that execs or exits gives its parent's memory back
    /// (see `fork`) and lets the parent run again.
    fn release_vfork_parent(&mut self) {
        if *self.info.vfork_done.lock() {
            return;
        }
        #[cfg(target_pointer_width = "32")]
        if let Ok(empty) = VmSpace::new() {
            let space = core::mem::replace(&mut self.space, empty);
            let mm = core::mem::replace(&mut self.mm, Mm::new(0));
            *self.info.vfork_mem.lock() = Some((space, mm));
        }
        *self.info.vfork_done.lock() = true;
        EVENTS.wake_all();
    }

    fn report(&self, what: &str, addr: usize) {
        kprintln!("[linux] pid {} ({}): {} at {:#x}, pc {:#x}", self.info.pid, self.info.name.lock().as_str(), what, addr, self.ctx.pc());
        // Without an MMU programs load anywhere: give the offsets into the
        // regions, which is what a disassembly of the program needs.
        #[cfg(target_pointer_width = "32")]
        {
            let pc = self.ctx.pc();
            if let Some((start, _, _)) = self.space.region(pc) {
                kprintln!("[linux]   pc = region {:#x} + {:#x}", start, pc - start);
            }
            for (start, end, ..) in self.space.runs() {
                kprintln!("[linux]   region {:#x}..{:#x}", start, end);
            }
        }
    }

    /// Ends the process with a wait status.
    pub fn exit(self, status: i32) {
        let pid = self.info.pid;
        if self.clear_child_tid != 0 {
            // (glibc's CLONE_CHILD_CLEARTID: irrelevant without threads)
        }
        for p in all() {
            if *p.ppid.lock() == pid {
                *p.ppid.lock() = 1;
            }
        }
        let mut me = self;
        me.release_vfork_parent();
        *me.info.status.lock() = Some(status);
        let info = me.info.clone();
        let parent = *info.ppid.lock();
        TASK_PID.lock().remove(&task::current().as_u32());
        drop(me); // closes files, frees the address space
        if let Some(p) = lookup(parent) {
            signal::send(&p, SIGCHLD);
        }
        EVENTS.wake_all();
        if pid == 1 {
            kprintln!("\n[linux] init exited with status {:#x}; powering off", status);
            sbf::power::shutdown();
        }
        let _ = info;
    }
}

fn start_thread(t: Thread) -> Result<u32, Errno> {
    let pid = t.info.pid;
    let name: &'static str = "linux";
    task::spawn(name, move || t.run()).map_err(|_| {
        PROCS.lock().remove(&pid);
        ENOMEM
    })?;
    Ok(pid)
}

pub fn spawn_init(path: &str, argv: Vec<String>, envp: Vec<String>) -> Result<u32, Errno> {
    let image = elf::load(path, &argv, &envp, 0)?;
    let info = new_info(0, None, 0, &image.name, [SigAction::default(); NSIG], 0);
    *info.cmdline.lock() = argv.join("\0");
    *info.exe.lock() = sunbeam_kernel::vfs::realpath(&image.exe).unwrap_or(image.exe);
    tty::set_foreground(info.pid);
    let mut fds = FdTable::default();
    let console = sunbeam_kernel::vfs::lookup("/dev/console", true)?;
    let f = crate::fd::OpenFile::node(console, crate::fd::O_RDWR, String::from("/dev/console"));
    for fd in 0..3 {
        fds.set(fd, f.clone(), false);
    }
    start_thread(Thread {
        info,
        space: image.space,
        ctx: image.ctx,
        mm: image.mm,
        fds,
        cwd: String::from("/"),
        umask: 0o022,
        clear_child_tid: 0,
        restore_mask: None,
    })
}

/// fork()/vfork()/clone() without CLONE_VM. With an MMU every variant
/// copies the address space (a vfork parent need not wait).
#[cfg(not(target_pointer_width = "32"))]
pub fn fork(t: &mut Thread, child_tid_ptr: Option<usize>, _vfork: bool) -> Result<u32, Errno> {
    let space = t.space.fork().map_err(|_| ENOMEM)?;
    let mm = t.mm.clone();
    spawn_child(t, space, mm, child_tid_ptr, None)
}

/// Without an MMU only vfork exists, as on uClinux (fork fails with
/// ENOSYS). The child runs on the parent's memory itself: the parent's
/// address space and mappings move to the child, and come back when the
/// child execs or exits. The parent sleeps until then, so they are never
/// used by both at once, and whatever the child maps or frees meanwhile is
/// the parent's, as with CLONE_VM on Linux.
#[cfg(target_pointer_width = "32")]
pub fn fork(t: &mut Thread, child_tid_ptr: Option<usize>, vfork: bool) -> Result<u32, Errno> {
    if !vfork {
        return Err(ENOSYS);
    }
    let empty = VmSpace::new().map_err(|_| ENOMEM)?;
    let space = core::mem::replace(&mut t.space, empty);
    let sigtramp = t.mm.sigtramp;
    let mm = core::mem::replace(&mut t.mm, Mm::new(sigtramp));
    let (r, child) = match spawn_child(t, VmSpace::new().map_err(|_| ENOMEM)?, Mm::new(0), child_tid_ptr, Some((space, mm))) {
        Ok(pid) => (Ok(pid), lookup(pid)),
        Err((e, info)) => (Err(e), Some(info)),
    };
    let child = child.expect("vfork child info");
    // On success the child takes the memory, then hands it back.
    EVENTS.wait_until(|| *child.vfork_done.lock() || r.is_err());
    (t.space, t.mm) = child.vfork_mem.lock().take().expect("vfork memory returned");
    r
}

/// Starts the child of fork/vfork. A vfork child gets the parent's memory
/// through `vfork_mem` and takes it when it first runs; if it never runs,
/// the error comes with its ProcInfo so the parent can take it back.
#[cfg(target_pointer_width = "32")]
fn spawn_child(t: &mut Thread, space: VmSpace, mm: Mm, child_tid_ptr: Option<usize>, vfork_mem: Option<(VmSpace, Mm)>)
    -> Result<u32, (Errno, Arc<ProcInfo>)> {
    let child = new_child(t, space, mm, vfork_mem);
    let info = child.info.clone();
    start_child(child, child_tid_ptr).map_err(|e| {
        PROCS.lock().remove(&info.pid);
        (e, info)
    })
}

#[cfg(not(target_pointer_width = "32"))]
fn spawn_child(t: &mut Thread, space: VmSpace, mm: Mm, child_tid_ptr: Option<usize>, _vfork_mem: Option<(VmSpace, Mm)>)
    -> Result<u32, Errno> {
    let child = new_child(t, space, mm, None);
    let pid = child.info.pid;
    start_child(child, child_tid_ptr).inspect_err(|_| {
        PROCS.lock().remove(&pid);
    })
}

fn new_child(t: &Thread, space: VmSpace, mm: Mm, vfork_mem: Option<(VmSpace, Mm)>) -> Thread {
    let actions = *t.info.actions.lock();
    let blocked = *t.info.blocked.lock();
    let name = t.info.name.lock().clone();
    let info = new_info(t.info.pid, Some(*t.info.pgid.lock()), *t.info.sid.lock(), &name, actions, blocked);
    *info.cmdline.lock() = t.info.cmdline.lock().clone();
    *info.exe.lock() = t.info.exe.lock().clone();
    *info.vfork_done.lock() = vfork_mem.is_none();
    *info.vfork_mem.lock() = vfork_mem;
    let mut ctx = t.ctx.clone();
    ctx.set_return(0);
    Thread {
        info,
        space,
        ctx,
        mm,
        fds: t.fds.clone(),
        cwd: t.cwd.clone(),
        umask: t.umask,
        clear_child_tid: 0,
        restore_mask: None,
    }
}

fn start_child(mut child: Thread, child_tid_ptr: Option<usize>) -> Result<u32, Errno> {
    // CLONE_CHILD_SETTID: the child writes it when it first runs (`run`),
    // into the memory it then has.
    child.clear_child_tid = child_tid_ptr.unwrap_or(0);
    start_thread(child)
}

/// wait4(): returns (pid, status) of a matching zombie child.
pub fn wait(t: &Thread, pid: i64, nohang: bool) -> Result<Option<(u32, i32)>, Errno> {
    let me = t.info.pid;
    let my_pgid = *t.info.pgid.lock();
    let matches = |p: &ProcInfo| {
        *p.ppid.lock() == me
            && match pid {
                -1 => true,
                0 => *p.pgid.lock() == my_pgid,
                p2 if p2 > 0 => p.pid as i64 == p2,
                g => *p.pgid.lock() as i64 == -g,
            }
    };
    loop {
        let kids: Vec<_> = all().into_iter().filter(|p| matches(p)).collect();
        if kids.is_empty() {
            return Err(ECHILD);
        }
        if let Some(z) = kids.iter().find(|p| p.status.lock().is_some()) {
            let status = z.status.lock().unwrap_or(0);
            PROCS.lock().remove(&z.pid);
            return Ok(Some((z.pid, status)));
        }
        if nohang {
            return Ok(None);
        }
        if t.info.killed() {
            return Err(EINTR);
        }
        EVENTS.wait_until(|| {
            t.info.killed() || all().iter().any(|p| matches(p) && p.status.lock().is_some())
        });
    }
}

/// execve(): replaces the image of the calling process.
pub fn exec(t: &mut Thread, path: &str, argv: Vec<String>, envp: Vec<String>) -> Result<(), Errno> {
    let image = elf::load(path, &argv, &envp, 0)?;
    t.release_vfork_parent();
    t.space = image.space;
    t.ctx = image.ctx;
    t.mm = image.mm;
    t.fds.close_on_exec();
    *t.info.name.lock() = image.name;
    *t.info.cmdline.lock() = argv.join("\0");
    *t.info.exe.lock() = sunbeam_kernel::vfs::realpath(&image.exe).unwrap_or(image.exe);
    t.refresh_stats();
    // Caught signals revert to default on exec; ignored stay ignored.
    for a in t.info.actions.lock().iter_mut() {
        if a.handler != 1 {
            *a = SigAction::default();
        }
    }
    Ok(())
}
