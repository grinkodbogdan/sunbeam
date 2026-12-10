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
    /// (virtual size, resident) in KiB, refreshed by the process itself.
    pub mem_kb: SpinLock<(usize, usize)>,
    pub pending: SpinLock<u64>,
    pub blocked: SpinLock<u64>,
    pub actions: SpinLock<[SigAction; NSIG]>,
    /// A vfork child has exec'd or exited: its parent may run again.
    pub vfork_done: SpinLock<bool>,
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
        mem_kb: SpinLock::new((0, 0)),
        pending: SpinLock::new(0),
        blocked: SpinLock::new(blocked),
        actions: SpinLock::new(actions),
        vfork_done: SpinLock::new(false),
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

    fn report(&self, what: &str, addr: usize) {
        kprintln!("[linux] pid {} ({}): {} at {:#x}, pc {:#x}", self.info.pid, self.info.name.lock().as_str(), what, addr, self.ctx.pc());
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
        *self.info.status.lock() = Some(status);
        *self.info.vfork_done.lock() = true;
        let info = self.info.clone();
        let parent = *info.ppid.lock();
        TASK_PID.lock().remove(&task::current().as_u32());
        drop(self); // closes files, frees the address space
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
#[cfg(target_pointer_width = "64")]
pub fn fork(t: &mut Thread, child_tid_ptr: Option<usize>, _vfork: bool) -> Result<u32, Errno> {
    let space = t.space.fork().map_err(|_| ENOMEM)?;
    spawn_child(t, space, child_tid_ptr)
}

/// Without an MMU only vfork exists: the child borrows the parent's
/// memory (stack included) and the parent sleeps until the child execs or
/// exits, as on Linux. fork() fails with ENOSYS, as on uClinux.
#[cfg(target_pointer_width = "32")]
pub fn fork(t: &mut Thread, child_tid_ptr: Option<usize>, vfork: bool) -> Result<u32, Errno> {
    if !vfork {
        return Err(ENOSYS);
    }
    let space = t.space.share();
    let pid = spawn_child(t, space, child_tid_ptr)?;
    let child = lookup(pid).ok_or(ECHILD)?;
    EVENTS.wait_until(|| *child.vfork_done.lock());
    Ok(pid)
}

fn spawn_child(t: &mut Thread, space: VmSpace, child_tid_ptr: Option<usize>) -> Result<u32, Errno> {
    let actions = *t.info.actions.lock();
    let blocked = *t.info.blocked.lock();
    let name = t.info.name.lock().clone();
    let info = new_info(t.info.pid, Some(*t.info.pgid.lock()), *t.info.sid.lock(), &name, actions, blocked);
    *info.cmdline.lock() = t.info.cmdline.lock().clone();
    let mut ctx = t.ctx.clone();
    ctx.set_return(0);
    let mut child = Thread {
        info,
        space,
        ctx,
        mm: t.mm.clone(),
        fds: t.fds.clone(),
        cwd: t.cwd.clone(),
        umask: t.umask,
        clear_child_tid: 0,
        restore_mask: None,
    };
    if let Some(p) = child_tid_ptr {
        let pid = child.info.pid;
        child.write_u32(p, pid)?;
        child.clear_child_tid = p;
    }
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
    t.space = image.space;
    t.ctx = image.ctx;
    t.mm = image.mm;
    t.fds.close_on_exec();
    if !*t.info.vfork_done.lock() {
        *t.info.vfork_done.lock() = true;
        EVENTS.wake_all();
    }
    *t.info.name.lock() = image.name;
    *t.info.cmdline.lock() = argv.join("\0");
    t.refresh_stats();
    // Caught signals revert to default on exec; ignored stay ignored.
    for a in t.info.actions.lock().iter_mut() {
        if a.handler != 1 {
            *a = SigAction::default();
        }
    }
    Ok(())
}
