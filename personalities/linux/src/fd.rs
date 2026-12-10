//! Open file descriptions and per-process descriptor tables.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sunbeam_kernel::vfs::errno::*;
use sunbeam_kernel::vfs::pipe::Pipe;
use sunbeam_kernel::vfs::Inode;

pub const MAX_FDS: usize = 256;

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
}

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

    pub fn nonblock(&self) -> bool {
        *self.flags.lock() & O_NONBLOCK != 0
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        match &self.kind {
            Kind::PipeRead(p) => p.drop_reader(),
            Kind::PipeWrite(p) => p.drop_writer(),
            Kind::Node(_) => {}
        }
    }
}

#[derive(Clone, Default)]
pub struct FdTable {
    slots: Vec<Option<(Arc<OpenFile>, bool)>>,
}

impl FdTable {
    pub fn get(&self, fd: usize) -> Result<Arc<OpenFile>, Errno> {
        let fd = fd as u32 as usize; // descriptors are C ints
        self.slots.get(fd).and_then(|s| s.as_ref()).map(|s| s.0.clone()).ok_or(EBADF)
    }

    pub fn cloexec(&self, fd: usize) -> Result<bool, Errno> {
        let fd = fd as u32 as usize;
        self.slots.get(fd).and_then(|s| s.as_ref()).map(|s| s.1).ok_or(EBADF)
    }

    pub fn set_cloexec(&mut self, fd: usize, on: bool) -> Result<(), Errno> {
        match self.slots.get_mut(fd).and_then(|s| s.as_mut()) {
            Some(s) => {
                s.1 = on;
                Ok(())
            }
            None => Err(EBADF),
        }
    }

    /// Lowest free descriptor >= `min`.
    pub fn alloc(&mut self, f: Arc<OpenFile>, min: usize, cloexec: bool) -> Result<usize, Errno> {
        let fd = (min..MAX_FDS).find(|&i| self.slots.get(i).is_none_or(|s| s.is_none())).ok_or(EMFILE)?;
        self.set(fd, f, cloexec);
        Ok(fd)
    }

    pub fn set(&mut self, fd: usize, f: Arc<OpenFile>, cloexec: bool) {
        if self.slots.len() <= fd {
            self.slots.resize(fd + 1, None);
        }
        self.slots[fd] = Some((f, cloexec));
    }

    pub fn close(&mut self, fd: usize) -> Result<(), Errno> {
        let fd = fd as u32 as usize;
        match self.slots.get_mut(fd) {
            Some(s @ Some(_)) => {
                *s = None;
                Ok(())
            }
            _ => Err(EBADF),
        }
    }

    pub fn close_on_exec(&mut self) {
        for s in self.slots.iter_mut() {
            if s.as_ref().is_some_and(|s| s.1) {
                *s = None;
            }
        }
    }

}
