//! Virtual file system (core service, safe Rust).
//!
//! A RAM file system unpacked from the initramfs (cpio "newc"), device
//! nodes, and pipes. Errors are POSIX errno values so personalities can
//! pass them through. Paths are resolved from absolute, normalized
//! strings; symbolic links are followed with a depth limit.
//!
//! Phase 1: x86-64 only (file data lives in `sbf::vm::SharedFrames`,
//! which exists where VmSpace does).

pub mod cpio;
pub mod errno;
pub mod pipe;

use crate::map::Map;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use errno::*;
use sbf::sync::SpinLock;
use sbf::vm::SharedFrames;

pub type Result<T> = core::result::Result<T, Errno>;

pub const S_IFMT: u32 = 0o170000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFSOCK: u32 = 0o140000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFIFO: u32 = 0o010000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dev {
    /// The console terminal (/dev/console, /dev/tty).
    Console,
    Null,
    Zero,
    /// A character device a personality implements (major, minor).
    Char(u16, u16),
}

pub enum FileData {
    /// Immutable contents in page frames (from the initramfs); shareable
    /// with user address spaces for exec.
    Frames(Arc<SharedFrames>),
    /// Contents of files created or written at run time.
    Ram(Vec<u8>),
}

/// Contents produced on every read (procfs-style files).
pub type Generator = Arc<dyn Fn() -> Vec<u8> + Send + Sync>;
/// Directory listing produced on every lookup.
pub type Lister = Arc<dyn Fn() -> Vec<(String, Arc<Inode>)> + Send + Sync>;

enum Body {
    Dir(Map<String, Arc<Inode>>),
    File(FileData),
    Symlink(String),
    Dev(Dev),
    GenFile(Generator),
    GenDir(Lister),
    GenLink(Generator),
}

pub struct Inode {
    ino: u64,
    mode: SpinLock<u32>,
    body: SpinLock<Body>,
}

#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub ino: u64,
    pub mode: u32,
    pub size: u64,
    pub nlink: u32,
    pub rdev: u64,
}

static NEXT_INO: SpinLock<u64> = SpinLock::new(1);

fn next_ino() -> u64 {
    let mut n = NEXT_INO.lock();
    *n += 1;
    *n
}

impl Inode {
    fn new(mode: u32, body: Body) -> Arc<Inode> {
        Arc::new(Inode { ino: next_ino(), mode: SpinLock::new(mode), body: SpinLock::new(body) })
    }

    pub fn new_dir(perm: u32) -> Arc<Inode> {
        Inode::new(S_IFDIR | (perm & 0o7777), Body::Dir(Map::new()))
    }

    pub fn new_file(perm: u32, data: FileData) -> Arc<Inode> {
        Inode::new(S_IFREG | (perm & 0o7777), Body::File(data))
    }

    /// The name of a bound Unix socket.
    pub fn new_socket(perm: u32) -> Arc<Inode> {
        Inode::new(S_IFSOCK | (perm & 0o7777), Body::File(FileData::Ram(Vec::new())))
    }

    pub fn new_symlink(target: &str) -> Arc<Inode> {
        Inode::new(S_IFLNK | 0o777, Body::Symlink(target.to_string()))
    }

    pub fn new_dev(dev: Dev) -> Arc<Inode> {
        Inode::new(S_IFCHR | 0o666, Body::Dev(dev))
    }

    /// A read-only file whose contents are generated on each read.
    pub fn new_generated(f: Generator) -> Arc<Inode> {
        Inode::new(S_IFREG | 0o444, Body::GenFile(f))
    }

    /// A directory whose entries are generated on each lookup.
    pub fn new_generated_dir(f: Lister) -> Arc<Inode> {
        Inode::new(S_IFDIR | 0o555, Body::GenDir(f))
    }

    /// A symbolic link whose target is generated (e.g. /proc/self).
    pub fn new_generated_link(f: Generator) -> Arc<Inode> {
        Inode::new(S_IFLNK | 0o777, Body::GenLink(f))
    }

    pub fn ino(&self) -> u64 {
        self.ino
    }

    pub fn mode(&self) -> u32 {
        *self.mode.lock()
    }

    pub fn set_perm(&self, perm: u32) {
        let mut m = self.mode.lock();
        *m = (*m & S_IFMT) | (perm & 0o7777);
    }

    pub fn is_dir(&self) -> bool {
        self.mode() & S_IFMT == S_IFDIR
    }

    pub fn dev(&self) -> Option<Dev> {
        match &*self.body.lock() {
            Body::Dev(d) => Some(*d),
            _ => None,
        }
    }

    pub fn size(&self) -> u64 {
        match &*self.body.lock() {
            Body::File(FileData::Frames(f)) => f.len() as u64,
            Body::File(FileData::Ram(v)) => v.len() as u64,
            Body::Symlink(s) => s.len() as u64,
            Body::Dir(d) => d.len() as u64,
            Body::Dev(_) | Body::GenFile(_) | Body::GenDir(_) => 0,
            Body::GenLink(g) => g().len() as u64,
        }
    }

    pub fn stat(&self) -> Stat {
        let nlink = if self.is_dir() { 2 } else { 1 };
        let rdev = match self.dev() {
            Some(Dev::Console) => (5 << 8) | 1,
            Some(Dev::Null) => (1 << 8) | 3,
            Some(Dev::Zero) => (1 << 8) | 5,
            Some(Dev::Char(major, minor)) => (major as u64) << 8 | minor as u64,
            None => 0,
        };
        Stat { ino: self.ino, mode: self.mode(), size: self.size(), nlink, rdev }
    }

    pub fn readlink(&self) -> Result<String> {
        let generator = match &*self.body.lock() {
            Body::Symlink(s) => return Ok(s.clone()),
            Body::GenLink(g) => g.clone(),
            _ => return Err(EINVAL),
        };
        String::from_utf8(generator()).map_err(|_| EINVAL)
    }

    /// File contents as shareable frames (for mapping program text).
    pub fn frames(&self) -> Option<Arc<SharedFrames>> {
        match &*self.body.lock() {
            Body::File(FileData::Frames(f)) => Some(f.clone()),
            _ => None,
        }
    }

    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        let generator = match &*self.body.lock() {
            Body::GenFile(g) => Some(g.clone()),
            _ => None,
        };
        if let Some(g) = generator {
            let data = g(); // generated outside the lock: it may look at other inodes
            let off = (off as usize).min(data.len());
            let n = buf.len().min(data.len() - off);
            buf[..n].copy_from_slice(&data[off..off + n]);
            return Ok(n);
        }
        match &*self.body.lock() {
            Body::File(FileData::Frames(f)) => Ok(f.read_at(off as usize, buf)),
            Body::File(FileData::Ram(v)) => {
                let off = off as usize;
                if off >= v.len() {
                    return Ok(0);
                }
                let n = buf.len().min(v.len() - off);
                buf[..n].copy_from_slice(&v[off..off + n]);
                Ok(n)
            }
            Body::Dir(_) => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }

    fn ram_mut<'a>(body: &'a mut Body) -> Result<&'a mut Vec<u8>> {
        if let Body::File(FileData::Frames(f)) = body {
            let mut v = Vec::new();
            v.try_reserve_exact(f.len()).map_err(|_| ENOSPC)?;
            v.resize(f.len(), 0);
            f.read_at(0, &mut v);
            *body = Body::File(FileData::Ram(v));
        }
        match body {
            Body::File(FileData::Ram(v)) => Ok(v),
            Body::Dir(_) => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }

    pub fn write_at(&self, off: u64, data: &[u8]) -> Result<usize> {
        let mut b = self.body.lock();
        let v = Inode::ram_mut(&mut b)?;
        let end = off as usize + data.len();
        if end > v.len() {
            v.try_reserve(end - v.len()).map_err(|_| ENOSPC)?;
            v.resize(end, 0);
        }
        v[off as usize..end].copy_from_slice(data);
        Ok(data.len())
    }

    pub fn truncate(&self, len: u64) -> Result<()> {
        let mut b = self.body.lock();
        let v = Inode::ram_mut(&mut b)?;
        v.try_reserve((len as usize).saturating_sub(v.len())).map_err(|_| ENOSPC)?;
        v.resize(len as usize, 0);
        Ok(())
    }

    pub fn child(&self, name: &str) -> Result<Arc<Inode>> {
        let lister = match &*self.body.lock() {
            Body::Dir(d) => return d.get(name).cloned().ok_or(ENOENT),
            Body::GenDir(l) => l.clone(),
            _ => return Err(ENOTDIR),
        };
        lister().into_iter().find(|(n, _)| n == name).map(|(_, i)| i).ok_or(ENOENT)
    }

    pub fn link(&self, name: &str, node: Arc<Inode>) -> Result<()> {
        match &mut *self.body.lock() {
            Body::Dir(d) => {
                if d.contains_key(name) {
                    return Err(EEXIST);
                }
                d.insert(name.to_string(), node);
                Ok(())
            }
            _ => Err(ENOTDIR),
        }
    }

    pub fn unlink(&self, name: &str, want_dir: bool) -> Result<Arc<Inode>> {
        match &mut *self.body.lock() {
            Body::Dir(d) => {
                let n = d.get(name).ok_or(ENOENT)?;
                if want_dir {
                    if !n.is_dir() {
                        return Err(ENOTDIR);
                    }
                    if n.size() != 0 {
                        return Err(ENOTEMPTY);
                    }
                } else if n.is_dir() {
                    return Err(EISDIR);
                }
                Ok(d.remove(name).expect("checked"))
            }
            _ => Err(ENOTDIR),
        }
    }

    /// (name, inode number, mode) of every entry, in name order.
    pub fn entries(&self) -> Result<Vec<(String, u64, u32)>> {
        let lister = match &*self.body.lock() {
            Body::Dir(d) => return Ok(d.iter().map(|(k, v)| (k.clone(), v.ino, v.mode())).collect()),
            Body::GenDir(l) => l.clone(),
            _ => return Err(ENOTDIR),
        };
        Ok(lister().into_iter().map(|(k, v)| (k, v.ino, v.mode())).collect())
    }
}

static ROOT: SpinLock<Option<Arc<Inode>>> = SpinLock::new(None);

pub fn root() -> Arc<Inode> {
    ROOT.lock().get_or_insert_with(|| Inode::new_dir(0o755)).clone()
}

/// Joins `path` onto `cwd` and removes `.`, `..` and empty components.
pub fn normalize(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let full = if path.starts_with('/') { [path, ""] } else { [cwd, path] };
    for piece in full {
        for c in piece.split('/') {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                c => parts.push(c),
            }
        }
    }
    let mut s = String::from("/");
    s.push_str(&parts.join("/"));
    s
}

/// Resolves an absolute path. Follows symlinks in every component and,
/// if `follow` is set, in the last one too.
pub fn lookup(path: &str, follow: bool) -> Result<Arc<Inode>> {
    resolve(path, follow, 0).map(|(node, _)| node)
}

/// The canonical form of an absolute path: every symlink resolved, as
/// realpath(3) gives it.
pub fn realpath(path: &str) -> Result<String> {
    resolve(path, true, 0).map(|(_, p)| p)
}

/// Walks an absolute path; returns the node and the path it resolved to.
fn resolve(path: &str, follow: bool, depth: u32) -> Result<(Arc<Inode>, String)> {
    if depth > 8 {
        return Err(ELOOP);
    }
    let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    let mut node = root();
    let mut walked = String::from("/");
    for (i, c) in comps.iter().enumerate() {
        let next = node.child(c)?;
        let last = i + 1 == comps.len();
        if next.mode() & S_IFMT == S_IFLNK && (!last || follow) {
            let target = next.readlink()?;
            let mut rest = normalize(&walked, &target);
            for r in &comps[i + 1..] {
                rest.push('/');
                rest.push_str(r);
            }
            return resolve(&normalize("/", &rest), follow, depth + 1);
        }
        if !walked.ends_with('/') {
            walked.push('/');
        }
        walked.push_str(c);
        node = next;
    }
    Ok((node, walked))
}

/// Parent directory and final name of an absolute path.
pub fn lookup_parent(path: &str) -> Result<(Arc<Inode>, String)> {
    let p = normalize("/", path);
    let (dir, name) = match p.rfind('/') {
        Some(0) => ("/", &p[1..]),
        Some(i) => (&p[..i], &p[i + 1..]),
        None => return Err(EINVAL),
    };
    if name.is_empty() {
        return Err(EEXIST);
    }
    if name.len() > 255 {
        return Err(ENAMETOOLONG);
    }
    let d = lookup(dir, true)?;
    if !d.is_dir() {
        return Err(ENOTDIR);
    }
    Ok((d, name.to_string()))
}

/// Creates directories along `path` as needed (for unpacking).
pub fn mkdir_p(path: &str) -> Result<Arc<Inode>> {
    let mut node = root();
    for c in path.split('/').filter(|c| !c.is_empty()) {
        node = match node.child(c) {
            Ok(n) => n,
            Err(_) => {
                let d = Inode::new_dir(0o755);
                node.link(c, d.clone())?;
                d
            }
        };
    }
    Ok(node)
}

/// Standard device nodes.
pub fn populate_dev() -> Result<()> {
    let dev = mkdir_p("/dev")?;
    for (name, d) in [("console", Dev::Console), ("tty", Dev::Console), ("null", Dev::Null), ("zero", Dev::Zero)] {
        if dev.child(name).is_err() {
            dev.link(name, Inode::new_dev(d))?;
        }
    }
    mkdir_p("/tmp")?;
    Ok(())
}

pub fn file_count() -> usize {
    fn walk(n: &Arc<Inode>) -> usize {
        match n.entries() {
            Ok(es) => es.iter().map(|(name, _, _)| n.child(name).map(|c| 1 + walk(&c)).unwrap_or(0)).sum(),
            Err(_) => 0,
        }
    }
    walk(&root())
}
