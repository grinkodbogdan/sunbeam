//! Open file descriptions and per-process descriptor tables.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sunbeam_kernel::vfs::errno::*;
use sunbeam_kernel::vfs::pipe::Pipe;
use sunbeam_kernel::vfs::Inode;

pub const MAX_FDS: usize = if cfg!(target_pointer_width = "64") { 1024 } else { 256 };

pub const O_ACCMODE: u32 = 3;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_TRUNC: u32 = 0o1000;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
pub const O_DIRECTORY: u32 = 0o200000;
pub const O_NOFOLLOW: u32 = 0o400000;
pub const O_CLOEXEC: u32 = 0o2000000;

pub enum Kind {
    Node(Arc<Inode>),
    PipeRead(Arc<Pipe>),
    PipeWrite(Arc<Pipe>),
    /// eventfd, VFIO objects and other files the personality implements.
    Special(Arc<dyn Special>),
}

pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;

/// A file whose operations the personality implements itself.
#[cfg_attr(target_pointer_width = "32", allow(dead_code))]
pub trait Special: Send + Sync {
    fn read(&self, _t: &crate::process::Thread, _buf: &mut [u8], _nonblock: bool) -> Result<usize, Errno> {
        Err(EINVAL)
    }
    fn write(&self, _t: &crate::process::Thread, _data: &[u8]) -> Result<usize, Errno> {
        Err(EINVAL)
    }
    fn pread(&self, _buf: &mut [u8], _off: u64) -> Result<usize, Errno> {
        Err(ESPIPE)
    }
    fn pwrite(&self, _data: &[u8], _off: u64) -> Result<usize, Errno> {
        Err(ESPIPE)
    }
    fn ioctl(&self, _t: &mut crate::process::Thread, _req: usize, _arg: usize) -> Result<isize, Errno> {
        Err(ENOTTY)
    }
    /// Device memory behind an mmap at file offset `off`, if any.
    fn mmap(&self, _off: u64, _len: usize) -> Result<Mapping, Errno> {
        Err(ENODEV)
    }
    /// POLLIN / POLLOUT readiness.
    fn ready(&self) -> i16 {
        0
    }
    /// write() on an open file; `nonblock` as its O_NONBLOCK says.
    fn send(&self, t: &crate::process::Thread, data: &[u8], _nonblock: bool) -> Result<usize, Errno> {
        self.write(t, data)
    }
    /// Counts that change whenever data arrives, and whenever room
    /// appears: edge-triggered epoll compares them.
    fn edges(&self) -> (u32, u32) {
        (0, 0)
    }
    /// The object behind the file, for calls that work on one kind only.
    #[cfg(target_pointer_width = "64")]
    fn obj(&self) -> Obj {
        Obj::Other
    }
    /// The counter, if this is an eventfd.
    fn eventfd(&self) -> Option<Arc<crate::eventfd::EventFd>> {
        None
    }
}

#[cfg(target_pointer_width = "64")]
pub enum Obj {
    Other,
    Timer(Arc<crate::timers::TimerFd>),
    Epoll(Arc<crate::epoll::Epoll>),
    Socket(Arc<crate::sock::Socket>),
}

/// What an mmap of a special file maps.
#[cfg(target_pointer_width = "64")]
pub enum Mapping {
    /// Registers of a claimed PCI function (VFIO).
    Device { claim: Arc<sbf::pci::PciClaim>, bar: usize, offset: usize },
    /// A claimed device-tree register window (/dev/sunbeam-hw).
    Mmio { claim: Arc<sbf::hw::MmioClaim>, offset: usize },
    /// DMA memory of a driver host (/dev/sunbeam-hw).
    Dma { buf: Arc<sbf::hw::DmaBuf>, offset: usize, uncached: bool },
    /// The screen (/dev/fb0).
    #[cfg(target_arch = "aarch64")]
    Fb { screen: Arc<sbf::fbcon::Screen> },
    /// Fresh pages the process may only read and the kernel fills (a
    /// Binder receive area); the owner is told where they went.
    KernelFilled(Arc<dyn KernelFilled>),
}

#[cfg(target_pointer_width = "64")]
pub trait KernelFilled: Send + Sync {
    fn mapped(&self, space: alloc::sync::Weak<SpinLock<sbf::vm::VmSpace>>, at: usize, len: usize) -> Result<(), Errno>;
}
#[cfg(target_pointer_width = "32")]
#[allow(dead_code)]
pub struct Mapping;

/// One open file description, shared by dup()ed and inherited descriptors.
pub struct OpenFile {
    pub kind: Kind,
    pub offset: SpinLock<u64>,
    pub flags: SpinLock<u32>,
    pub path: String,
}

impl OpenFile {
    pub fn node(node: Arc<Inode>, flags: u32, path: String) -> Arc<OpenFile> {
        Arc::new(OpenFile { kind: Kind::Node(node), offset: SpinLock::new(0), flags: SpinLock::new(flags), path })
    }

    pub fn special(s: Arc<dyn Special>, flags: u32, path: String) -> Arc<OpenFile> {
        Arc::new(OpenFile { kind: Kind::Special(s), offset: SpinLock::new(0), flags: SpinLock::new(flags), path })
    }

    pub fn pipe_pair() -> (Arc<OpenFile>, Arc<OpenFile>) {
        let p = Pipe::new();
        let mk = |kind, flags| {
            Arc::new(OpenFile { kind, offset: SpinLock::new(0), flags: SpinLock::new(flags), path: String::from("pipe:") })
        };
        (mk(Kind::PipeRead(p.clone()), 0), mk(Kind::PipeWrite(p), O_WRONLY))
    }

    pub fn readable(&self) -> bool {
        *self.flags.lock() & O_ACCMODE != O_WRONLY
    }

    pub fn writable(&self) -> bool {
        *self.flags.lock() & O_ACCMODE != 0
    }

    #[cfg(target_pointer_width = "64")]
    pub fn obj(&self) -> Obj {
        match &self.kind {
            Kind::Special(s) => s.obj(),
            _ => Obj::Other,
        }
    }

    /// What the file is ready for (POLLIN, POLLOUT, POLLERR, POLLHUP).
    pub fn ready(&self) -> i16 {
        const POLLERR: i16 = 8;
        const POLLHUP: i16 = 0x10;
        match &self.kind {
            Kind::PipeRead(p) => {
                (if p.read_ready() { POLLIN } else { 0 }) | if p.ends().1 == 0 { POLLHUP } else { 0 }
            }
            Kind::PipeWrite(p) => {
                (if p.write_ready() { POLLOUT } else { 0 }) | if p.ends().0 == 0 { POLLERR } else { 0 }
            }
            Kind::Special(s) => s.ready(),
            Kind::Node(n) if n.dev() == Some(sunbeam_kernel::vfs::Dev::Console) => {
                POLLOUT | if crate::tty::readable() { POLLIN } else { 0 }
            }
            Kind::Node(_) => POLLIN | POLLOUT,
        }
    }

    #[cfg(target_pointer_width = "64")]
    pub fn edges(&self) -> (u32, u32) {
        match &self.kind {
            Kind::PipeRead(p) | Kind::PipeWrite(p) => p.edges(),
            Kind::Special(s) => s.edges(),
            Kind::Node(_) => (crate::tty::arrivals(), 0),
        }
    }

    pub fn nonblock(&self) -> bool {
        *self.flags.lock() & O_NONBLOCK != 0
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        match &self.kind {
            Kind::PipeRead(p) => p.drop_reader(),
            Kind::PipeWrite(p) => p.drop_writer(),
            Kind::Node(_) | Kind::Special(_) => {}
        }
    }
}

type Slots = Vec<Option<(Arc<OpenFile>, bool)>>;

/// A descriptor table. Clones share it (threads, CLONE_FILES); `fork`
/// copies it (fork(), a new process).
#[derive(Clone)]
pub struct FdTable {
    slots: Arc<SpinLock<Slots>>,
}

impl Default for FdTable {
    fn default() -> FdTable {
        FdTable { slots: Arc::new(SpinLock::new(Vec::new())) }
    }
}

/// A reference to a descriptor table that does not keep it alive (for
/// kernel objects reachable from the table itself, like Binder state).
#[derive(Clone)]
pub struct WeakFdTable(alloc::sync::Weak<SpinLock<Slots>>);

impl WeakFdTable {
    pub fn upgrade(&self) -> Option<FdTable> {
        self.0.upgrade().map(|slots| FdTable { slots })
    }
}

impl FdTable {
    pub fn downgrade(&self) -> WeakFdTable {
        WeakFdTable(Arc::downgrade(&self.slots))
    }

    /// An independent copy referring to the same open files.
    pub fn fork(&self) -> FdTable {
        FdTable { slots: Arc::new(SpinLock::new(self.slots.lock().clone())) }
    }

    pub fn get(&self, fd: usize) -> Result<Arc<OpenFile>, Errno> {
        let fd = fd as u32 as usize; // descriptors are C ints
        self.slots.lock().get(fd).and_then(|s| s.as_ref()).map(|s| s.0.clone()).ok_or(EBADF)
    }

    pub fn cloexec(&self, fd: usize) -> Result<bool, Errno> {
        let fd = fd as u32 as usize;
        self.slots.lock().get(fd).and_then(|s| s.as_ref()).map(|s| s.1).ok_or(EBADF)
    }

    pub fn set_cloexec(&self, fd: usize, on: bool) -> Result<(), Errno> {
        match self.slots.lock().get_mut(fd).and_then(|s| s.as_mut()) {
            Some(s) => {
                s.1 = on;
                Ok(())
            }
            None => Err(EBADF),
        }
    }

    /// Lowest free descriptor >= `min`.
    pub fn alloc(&self, f: Arc<OpenFile>, min: usize, cloexec: bool) -> Result<usize, Errno> {
        let mut slots = self.slots.lock();
        let fd = (min..MAX_FDS).find(|&i| slots.get(i).is_none_or(|s| s.is_none())).ok_or(EMFILE)?;
        put(&mut slots, fd, f, cloexec);
        Ok(fd)
    }

    pub fn set(&self, fd: usize, f: Arc<OpenFile>, cloexec: bool) {
        // The replaced file (if any) is dropped after the lock is released.
        let _old = put(&mut self.slots.lock(), fd, f, cloexec);
    }

    pub fn close(&self, fd: usize) -> Result<(), Errno> {
        let fd = fd as u32 as usize;
        let old = match self.slots.lock().get_mut(fd) {
            Some(s @ Some(_)) => s.take(),
            _ => return Err(EBADF),
        };
        drop(old); // may close a pipe end and wake its peer: outside the lock
        Ok(())
    }

    pub fn close_on_exec(&self) {
        let mut closed = Vec::new();
        for s in self.slots.lock().iter_mut() {
            if s.as_ref().is_some_and(|s| s.1) {
                closed.push(s.take());
            }
        }
        drop(closed);
    }
}

fn put(slots: &mut Slots, fd: usize, f: Arc<OpenFile>, cloexec: bool) -> Option<(Arc<OpenFile>, bool)> {
    if slots.len() <= fd {
        slots.resize(fd + 1, None);
    }
    slots[fd].replace((f, cloexec))
}
