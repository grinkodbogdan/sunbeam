//! Linux processes on SBF tasks.

use crate::fd::FdTable;
#[cfg(target_pointer_width = "64")]
use crate::mm::page_down;
use crate::mm::Mm;
use crate::signal::{self, SigAction, SIGCHLD};
use crate::{abi, elf, futex, syscall, tty};
use sunbeam_kernel::map::Map;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::kprintln;
use sbf::sync::SpinLock;
use sbf::task::{self, WaitQueue};
use sbf::user::{self, ExceptionKind, Exit, UserContext};
use sbf::vm::{SharedSpace, PAGE_SIZE};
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
    /// Set by SIGCONT: a stopped process goes on.
    pub continued: SpinLock<bool>,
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
    /// Signal masks and directed signals, per thread.
    pub sigs: SpinLock<Vec<ThreadSig>>,
    pub actions: SpinLock<[SigAction; NSIG]>,
    /// False while this process is a vfork child that has not yet exec'd
    /// or exited: its parent sleeps until then.
    pub vfork_done: SpinLock<bool>,
    /// Live threads; the last one out ends the process.
    pub threads: SpinLock<u32>,
    /// exit_group() or a fatal signal: every thread leaves with this status.
    pub group_exit: SpinLock<Option<i32>>,
    /// Woken when a signal arrives or the process ends: sleepers wait here.
    pub interrupted: WaitQueue,
    /// alarm() and setitimer(ITIMER_REAL).
    #[cfg(target_pointer_width = "64")]
    pub alarm: SpinLock<Option<Arc<crate::timers::Alarm>>>,
    /// Address of the fault a SIGSEGV or SIGBUS is about (si_addr).
    pub fault_addr: SpinLock<usize>,
}

/// One thread's signal state.
pub struct ThreadSig {
    task: u32,
    pub tid: u32,
    pub blocked: u64,
    /// Sent to this thread alone (tgkill, pthread_kill, raise).
    pub pending: u64,
}

impl ProcInfo {
    /// The calling thread's own signal state.
    fn my_sigs<T>(&self, f: impl FnOnce(&mut ThreadSig) -> T) -> Option<T> {
        let me = task::current().as_u32();
        self.sigs.lock().iter_mut().find(|s| s.task == me).map(f)
    }
    pub fn blocked(&self) -> u64 {
        self.my_sigs(|s| s.blocked).unwrap_or(0)
    }
    /// Sets the calling thread's mask; returns the old one.
    pub fn set_blocked(&self, mask: u64) -> u64 {
        self.my_sigs(|s| core::mem::replace(&mut s.blocked, mask)).unwrap_or(0)
    }
    /// Signals the calling thread could take, blocked or not.
    pub fn waiting(&self) -> u64 {
        *self.pending.lock() | self.my_sigs(|s| s.pending).unwrap_or(0)
    }
    /// The calling thread takes a signal.
    pub fn take_signal(&self, bit: u64) {
        let mine = self.my_sigs(|s| {
            let had = s.pending & bit != 0;
            s.pending &= !bit;
            had
        });
        if mine != Some(true) {
            *self.pending.lock() &= !bit;
        }
    }
    /// A signal is waiting to be delivered: blocking calls return EINTR.
    pub fn killed(&self) -> bool {
        signal::deliverable(self) != 0 || self.group_exit.lock().is_some()
    }
}

static PROCS: SpinLock<Map<u32, Arc<ProcInfo>>> = SpinLock::new(Map::new());
/// Kernel task -> Linux pid, for /proc/self.
static TASK_PID: SpinLock<Map<u32, u32>> = SpinLock::new(Map::new());

pub fn current_pid() -> Option<u32> {
    TASK_PID.lock().get(&task::current().as_u32()).copied()
}
static NEXT_PID: SpinLock<u32> = SpinLock::new(1);
/// Thread id -> process id, for every thread but the first (tid == pid).
static TIDS: SpinLock<Map<u32, u32>> = SpinLock::new(Map::new());

fn alloc_id() -> u32 {
    let mut n = NEXT_PID.lock();
    let p = *n;
    *n += 1;
    p
}

/// The process a thread id belongs to (tkill, tgkill).
pub fn lookup_tid(tid: u32) -> Option<Arc<ProcInfo>> {
    let pid = TIDS.lock().get(&tid).copied().unwrap_or(tid);
    lookup(pid)
}
/// Woken whenever a process exits or a signal arrives.
/// Process events (exit, signals, stops) and anything that can make an fd
/// ready: pipes wake it too (one queue, shared with the kernel's pipes).
pub use sunbeam_kernel::vfs::pipe::POLL_WAKE as EVENTS;

pub fn lookup(pid: u32) -> Option<Arc<ProcInfo>> {
    PROCS.lock().get(&pid).cloned()
}

pub fn all() -> Vec<Arc<ProcInfo>> {
    PROCS.lock().values().cloned().collect()
}

fn new_info(ppid: u32, pgid: Option<u32>, sid: u32, name: &str, actions: [SigAction; NSIG]) -> Arc<ProcInfo> {
    let pid = alloc_id();
    let info = Arc::new(ProcInfo {
        pid,
        ppid: SpinLock::new(ppid),
        pgid: SpinLock::new(pgid.unwrap_or(pid)),
        sid: SpinLock::new(if sid == 0 { pid } else { sid }),
        continued: SpinLock::new(false),
        name: SpinLock::new(String::from(name)),
        status: SpinLock::new(None),
        cmdline: SpinLock::new(String::new()),
        exe: SpinLock::new(String::new()),
        mem_kb: SpinLock::new((0, 0)),
        pending: SpinLock::new(0),
        sigs: SpinLock::new(Vec::new()),
        actions: SpinLock::new(actions),
        vfork_done: SpinLock::new(true),
        threads: SpinLock::new(1),
        group_exit: SpinLock::new(None),
        interrupted: WaitQueue::new(),
        #[cfg(target_pointer_width = "64")]
        alarm: SpinLock::new(None),
        fault_addr: SpinLock::new(0),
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
///
/// Threads of one process share `info`, `space`, `mm` and (with
/// CLONE_FILES) `fds`. Signal state is per process: a signal is handled
/// by whichever thread notices it first, and the mask is shared.
pub struct Thread {
    pub info: Arc<ProcInfo>,
    /// Thread id (the pid for a process's first thread).
    pub tid: u32,
    pub space: SharedSpace,
    pub ctx: UserContext,
    pub mm: Arc<SpinLock<Mm>>,
    pub fds: FdTable,
    pub cwd: String,
    pub umask: u32,
    /// CLONE_CHILD_CLEARTID / set_tid_address: zeroed and futex-woken
    /// when the thread exits (pthread_join waits on it).
    pub clear_child_tid: usize,
    /// CLONE_CHILD_SETTID: the thread writes its tid here when it starts.
    pub set_child_tid: usize,
    /// Signal mask it starts with (its creator's).
    pub start_mask: u64,
    /// Mask to restore after a handler interrupted rt_sigsuspend.
    pub restore_mask: Option<u64>,
    /// An NT process (a PE program): its services and objects.
    #[cfg(target_arch = "x86_64")]
    pub nt: Option<Arc<crate::nt::NtProcess>>,
    /// This thread as an NT object (signaled at exit).
    #[cfg(target_arch = "x86_64")]
    pub nt_thread: Option<Arc<crate::nt::ThreadObj>>,
}

pub enum Action {
    Return(isize),
    /// execve replaced the image; do not touch the new registers.
    Replaced,
    /// exit_group(): the whole process.
    Exit(i32),
    /// exit(): this thread only.
    ExitThread(i32),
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
            let perm = self.space.lock().perm_at(p);
            match perm {
                Some(perm) if write && !perm.write => return Err(EFAULT),
                Some(_) => {}
                None => {
                    if !self.mm.lock().fault(&mut self.space.lock(), p, write) {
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
        self.space.lock().read(addr, &mut v).map_err(|_| EFAULT)?;
        Ok(v)
    }

    pub fn write_mem(&mut self, addr: usize, data: &[u8]) -> Result<(), Errno> {
        self.ensure(addr, data.len(), true)?;
        self.space.lock().write(addr, data).map_err(|_| EFAULT)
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
        {
            let region = self.space.lock().region(a);
            if let Some((_, end, _)) = region {
                return page.min(end - a);
            }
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
        let (own, shared) = self.space.lock().resident();
        let vsz: usize = self.mm.lock().vmas.iter().map(|v| v.end - v.start).sum();
        *self.info.mem_kb.lock() = (vsz / 1024, (own + shared) * PAGE_SIZE / 1024);
    }

    /// The process main loop: run user code, handle what comes back.
    fn run(mut self) {
        TASK_PID.lock().insert(task::current().as_u32(), self.info.pid);
        if self.set_child_tid != 0 {
            let _ = self.write_u32(self.set_child_tid, self.tid);
        }
        self.refresh_stats();
        if self.info.pid == 1 {
            sbf::bootchart::mark("first userspace");
            let us = sbf::time::uptime_us();
            kprintln!("[linux] kernel entry to first user instruction: {}.{:03} ms (budget 500 ms)", us / 1000, us % 1000);
        }
        let sig = ThreadSig { task: task::current().as_u32(), tid: self.tid, blocked: self.start_mask, pending: 0 };
        self.info.sigs.lock().push(sig);
        let mut calls: u32 = 0;
        loop {
            calls = calls.wrapping_add(1);
            if calls % 32 == 0 {
                self.refresh_stats();
            }
            let group_exit = *self.info.group_exit.lock();
            if let Some(status) = group_exit {
                return self.exit(status, true);
            }
            if let Some(status) = signal::deliver(&mut self) {
                return self.exit(status & 0x7F, true);
            }
            match user::run(&self.space, &mut self.ctx) {
                Exit::Syscall => {
                    let native = self.ctx.syscall_number();
                    let arg0 = self.ctx.arg(0);
                    #[cfg(target_arch = "x86_64")]
                    let action = if self.nt.is_some() { crate::nt::dispatch(&mut self) } else { syscall::dispatch(&mut self) };
                    #[cfg(not(target_arch = "x86_64"))]
                    let action = syscall::dispatch(&mut self);
                    match action {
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
                    Action::Exit(status) => return self.exit(status, true),
                    Action::ExitThread(status) => return self.exit(status, false),
                    }
                }
                // (a signal or the end of the process is seen above)
                Exit::Interrupted => task::yield_now(),
                Exit::PageFault { addr, write, .. } => {
                    let ok = self.mm.lock().fault(&mut self.space.lock(), addr, write);
                    if !ok {
                        if self.caught(SIGSEGV, addr) {
                            continue;
                        }
                        self.report("segmentation fault", addr);
                        #[cfg(target_arch = "x86_64")]
                        if self.nt.is_some() {
                            // No SEH yet: STATUS_ACCESS_VIOLATION ends the process.
                            return self.exit(0x05 << 8, true);
                        }
                        return self.exit(SIGSEGV as i32, true);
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
                    if self.caught(sig, pc) {
                        continue;
                    }
                    self.report(what, pc);
                    return self.exit(sig as i32, true);
                }
            }
        }
    }

    /// A fault the program handles itself (JITs, garbage collectors, crash
    /// handlers): its signal is delivered next.
    fn caught(&self, sig: u32, addr: usize) -> bool {
        #[cfg(target_arch = "x86_64")]
        if self.nt.is_some() {
            return false;
        }
        let bit = 1u64 << (sig - 1);
        if self.info.actions.lock()[sig as usize].handler <= 1 || self.info.blocked() & bit != 0 {
            return false;
        }
        *self.info.fault_addr.lock() = addr;
        self.info.my_sigs(|s| s.pending |= bit);
        true
    }

    /// A vfork child that execs or exits lets its parent run again.
    fn release_vfork_parent(&mut self) {
        if *self.info.vfork_done.lock() {
            return;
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
            let vm = self.space.lock();
            if let Some((start, _, _)) = vm.region(pc) {
                kprintln!("[linux]   pc = region {:#x} + {:#x}", start, pc - start);
            }
            for (start, end, ..) in vm.runs() {
                kprintln!("[linux]   region {:#x}..{:#x}", start, end);
            }
        }
    }

    /// Ends this thread: `group` (exit_group, fatal signals and faults)
    /// takes every thread of the process with it. The last thread out ends
    /// the process with the wait status.
    pub fn exit(mut self, status: i32, group: bool) {
        if group {
            let mut g = self.info.group_exit.lock();
            if g.is_none() {
                *g = Some(status);
            }
        }
        #[cfg(target_arch = "x86_64")]
        if let Some(th) = self.nt_thread.take() {
            th.finished((status >> 8) as u32 & 0xFF);
        }
        if group || *self.info.threads.lock() > 1 {
            EVENTS.wake_all();
            self.info.interrupted.wake_all();
            futex::interrupt();
            crate::eventfd::interrupt();
            #[cfg(target_arch = "x86_64")]
            crate::nt::wake_all();
        }
        if self.clear_child_tid != 0 {
            let at = self.clear_child_tid;
            if self.write_u32(at, 0).is_ok() {
                futex::wake(&self.space, at, 1, u32::MAX);
            }
        }
        let last = {
            let mut n = self.info.threads.lock();
            *n -= 1;
            *n == 0
        };
        TIDS.lock().remove(&self.tid);
        let me = task::current().as_u32();
        self.info.sigs.lock().retain(|s| s.task != me);
        if !last {
            TASK_PID.lock().remove(&task::current().as_u32());
            return; // dropping self releases this thread's references
        }
        let status = self.info.group_exit.lock().unwrap_or(status);
        let pid = self.info.pid;
        for p in all() {
            if *p.ppid.lock() == pid {
                *p.ppid.lock() = 1;
            }
        }
        let mut me = self;
        me.release_vfork_parent();
        let info = me.info.clone();
        TASK_PID.lock().remove(&task::current().as_u32());
        drop(me); // closes files, frees the address space
        {
            // At once: a parent that finds the child must have had its
            // SIGCHLD (or it would interrupt whatever it does next).
            let _g = sbf::sync::IrqGuard::new();
            *info.status.lock() = Some(status);
            let parent = *info.ppid.lock();
            if let Some(p) = lookup(parent) {
                signal::send(&p, SIGCHLD);
            }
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
    let info = new_info(0, None, 0, &image.name, [SigAction::default(); NSIG]);
    *info.cmdline.lock() = argv.join("\0");
    *info.exe.lock() = sunbeam_kernel::vfs::realpath(&image.exe).unwrap_or(image.exe);
    tty::set_foreground(info.pid);
    let fds = FdTable::default();
    let console = sunbeam_kernel::vfs::lookup("/dev/console", true)?;
    let f = crate::fd::OpenFile::node(console, crate::fd::O_RDWR, String::from("/dev/console"));
    for fd in 0..3 {
        fds.set(fd, f.clone(), false);
    }
    let tid = info.pid;
    start_thread(Thread {
        info,
        tid,
        space: sbf::vm::share(image.space),
        ctx: image.ctx,
        mm: Arc::new(SpinLock::new(image.mm)),
        fds,
        cwd: String::from("/"),
        umask: 0o022,
        clear_child_tid: 0,
        set_child_tid: 0,
        start_mask: 0,
        restore_mask: None,
        #[cfg(target_arch = "x86_64")]
        nt: None,
        #[cfg(target_arch = "x86_64")]
        nt_thread: None,
    })
}

/// fork()/vfork()/clone() without CLONE_VM. With an MMU every variant
/// copies the address space (a vfork parent need not wait).
#[cfg(not(target_pointer_width = "32"))]
pub fn fork(t: &mut Thread, child_tid_ptr: Option<usize>, _vfork: bool) -> Result<u32, Errno> {
    let space = t.space.lock().fork().map_err(|_| ENOMEM)?;
    let mm = t.mm.lock().clone();
    let child = new_child(t, sbf::vm::share(space), Arc::new(SpinLock::new(mm)), true);
    start_child(child, child_tid_ptr)
}

/// Without an MMU only vfork exists, as on uClinux (fork fails with
/// ENOSYS). The child runs on the parent's memory itself (address space
/// and mappings, so whatever it maps or frees is the parent's, as with
/// CLONE_VM on Linux); the parent sleeps until the child execs or exits.
#[cfg(target_pointer_width = "32")]
pub fn fork(t: &mut Thread, child_tid_ptr: Option<usize>, vfork: bool) -> Result<u32, Errno> {
    if !vfork {
        return Err(ENOSYS);
    }
    let child = new_child(t, t.space.clone(), t.mm.clone(), false);
    let info = child.info.clone();
    let r = start_child(child, child_tid_ptr);
    EVENTS.wait_until(|| *info.vfork_done.lock() || r.is_err());
    r
}

fn new_child(t: &Thread, space: SharedSpace, mm: Arc<SpinLock<Mm>>, vfork_done: bool) -> Thread {
    let actions = *t.info.actions.lock();
    let name = t.info.name.lock().clone();
    let info = new_info(t.info.pid, Some(*t.info.pgid.lock()), *t.info.sid.lock(), &name, actions);
    *info.cmdline.lock() = t.info.cmdline.lock().clone();
    *info.exe.lock() = t.info.exe.lock().clone();
    *info.vfork_done.lock() = vfork_done;
    let mut ctx = t.ctx.clone();
    ctx.set_return(0);
    Thread {
        tid: info.pid,
        info,
        space,
        ctx,
        mm,
        fds: t.fds.fork(),
        cwd: t.cwd.clone(),
        umask: t.umask,
        clear_child_tid: 0,
        set_child_tid: 0,
        start_mask: t.info.blocked(),
        restore_mask: None,
        #[cfg(target_arch = "x86_64")]
        nt: None,
        #[cfg(target_arch = "x86_64")]
        nt_thread: None,
    }
}

fn start_child(mut child: Thread, child_tid_ptr: Option<usize>) -> Result<u32, Errno> {
    // CLONE_CHILD_SETTID: the child writes it when it first runs (`run`),
    // into the memory it then has.
    child.set_child_tid = child_tid_ptr.unwrap_or(0);
    let pid = child.info.pid;
    start_thread(child).inspect_err(|_| {
        PROCS.lock().remove(&pid);
    })
}

/// clone() with CLONE_VM (and without CLONE_VFORK): a new thread in this
/// process.
pub struct ThreadSpec {
    pub stack: usize,
    pub tls: Option<usize>,
    pub share_files: bool,
    pub set_child_tid: usize,
    pub clear_child_tid: usize,
    /// Sets the new thread's registers (NT threads start in ntdll).
    pub setup: Option<alloc::boxed::Box<dyn FnOnce(&mut UserContext) + Send>>,
    #[cfg(target_arch = "x86_64")]
    pub nt_thread: Option<Arc<crate::nt::ThreadObj>>,
}

pub fn spawn_thread(t: &mut Thread, spec: ThreadSpec) -> Result<u32, Errno> {
    let tid = alloc_id();
    let mut ctx = t.ctx.clone();
    ctx.set_return(0);
    if spec.stack != 0 {
        ctx.set_sp(spec.stack);
    }
    if let Some(tls) = spec.tls {
        ctx.set_tls(tls);
    }
    if let Some(setup) = spec.setup {
        setup(&mut ctx);
    }
    let th = Thread {
        info: t.info.clone(),
        tid,
        space: t.space.clone(),
        ctx,
        mm: t.mm.clone(),
        fds: if spec.share_files { t.fds.clone() } else { t.fds.fork() },
        cwd: t.cwd.clone(),
        umask: t.umask,
        clear_child_tid: spec.clear_child_tid,
        set_child_tid: spec.set_child_tid,
        start_mask: t.info.blocked(),
        restore_mask: None,
        #[cfg(target_arch = "x86_64")]
        nt: t.nt.clone(),
        #[cfg(target_arch = "x86_64")]
        nt_thread: spec.nt_thread,
    };
    *t.info.threads.lock() += 1;
    TIDS.lock().insert(tid, t.info.pid);
    let info = t.info.clone();
    task::spawn("linux", move || th.run()).map_err(|_| {
        *info.threads.lock() -= 1;
        TIDS.lock().remove(&tid);
        ENOMEM
    })?;
    Ok(tid)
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
    #[cfg(target_arch = "x86_64")]
    if crate::nt::is_pe_file(path) {
        return exec_nt(t, path, argv);
    }
    let image = elf::load(path, &argv, &envp, 0)?;
    t.release_vfork_parent();
    t.space = sbf::vm::share(image.space);
    t.ctx = image.ctx;
    t.mm = Arc::new(SpinLock::new(image.mm));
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

/// execve() of a PE program: the process becomes an NT process.
#[cfg(target_arch = "x86_64")]
fn exec_nt(t: &mut Thread, path: &str, argv: Vec<String>) -> Result<(), Errno> {
    let image = crate::nt::load(t, path, &argv).map_err(|s| {
        kprintln!("[nt] {}: cannot start: NTSTATUS {:#x}", path, s);
        ENOEXEC
    })?;
    t.release_vfork_parent();
    t.space = sbf::vm::share(image.space);
    t.ctx = image.ctx;
    t.mm = Arc::new(SpinLock::new(image.mm));
    t.fds.close_on_exec();
    t.nt = Some(image.nt);
    t.nt_thread = Some(crate::nt::ThreadObj::new());
    *t.info.name.lock() = image.name;
    *t.info.cmdline.lock() = argv.join("\0");
    *t.info.exe.lock() = path.into();
    t.refresh_stats();
    for a in t.info.actions.lock().iter_mut() {
        if a.handler != 1 {
            *a = SigAction::default();
        }
    }
    Ok(())
}
