//! Linux system calls, by their x86-64 numbers (`abi::normalize` maps the
//! others). Structure layouts with `long` or pointer fields use the
//! native width (`PTR`).

use crate::fd::*;
use crate::mm::page_up;
use crate::process::{self, Action, Thread, PTR, SIGPIPE};
use crate::signal::SigAction;
use crate::tty;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::task;
use sbf::vm::{Perm, PAGE_SIZE};
use crate::abi;
use sunbeam_kernel::vfs::{self, errno::*, Dev, FileData, Inode, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG};

type R = Result<isize, Errno>;

const AT_FDCWD: isize = -100;
const AT_SYMLINK_NOFOLLOW: usize = 0x100;
const AT_REMOVEDIR: usize = 0x200;
const AT_EMPTY_PATH: usize = 0x1000;
const IO_CHUNK: usize = 64 * 1024;

pub fn dispatch(t: &mut Thread) -> Action {
    let args: [usize; 6] = core::array::from_fn(|i| t.ctx.arg(i));
    let Some((nr, a)) = abi::normalize(t.ctx.syscall_number(), args) else {
        return Action::Return(-(ENOSYS as isize));
    };
    let r = match nr {
        0 => sys_read(t, a[0], a[1], a[2]),
        1 => sys_write(t, a[0], a[1], a[2]),
        2 => sys_openat(t, AT_FDCWD, a[0], a[1], a[2]),
        3 => t.fds.close(a[0]).map(|_| 0),
        4 => sys_stat(t, AT_FDCWD, a[0], a[1], 0),
        5 => sys_fstat(t, a[0], a[1]),
        6 => sys_stat(t, AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW),
        7 => sys_poll(t, a[0], a[1], a[2] as i32 as i64),
        8 => sys_lseek(t, a[0], a[1] as i64, a[2]),
        9 => sys_mmap(t, a[0], a[1], a[2], a[3], a[4], a[5]),
        10 => sys_mprotect(t, a[0], a[1], a[2]),
        11 => sys_munmap(t, a[0], a[1]),
        12 => Ok(t.mm.lock().brk(&mut t.space.lock(), a[0]) as isize),
        13 => sys_sigaction(t, a[0], a[1], a[2]),
        14 => sys_sigprocmask(t, a[0], a[1], a[2]),
        15 => {
            return match crate::signal::sigreturn(t) {
                Ok(()) => Action::Replaced,
                Err(_) => Action::Exit(11),
            }
        }
        127 => {
            let p = t.info.waiting() & t.info.blocked();
            t.write_u64(a[0], p).map(|_| 0)
        }
        130 => sys_sigsuspend(t, a[0]),
        16 => sys_ioctl(t, a[0], a[1] as u32 as usize, a[2]), // the request is an unsigned int
        17 => sys_pread(t, a[0], a[1], a[2], a[3] as u64),
        18 => sys_pwrite(t, a[0], a[1], a[2], a[3] as u64),
        19 => sys_readv(t, a[0], a[1], a[2]),
        20 => sys_writev(t, a[0], a[1], a[2]),
        21 => sys_access(t, AT_FDCWD, a[0]),
        22 => sys_pipe(t, a[0], 0),
        24 => {
            task::yield_now();
            Ok(0)
        }
        #[cfg(target_pointer_width = "32")]
        25 => Err(ENOMEM), // mremap: callers fall back to mmap + copy
        28 | 74 | 75 | 162 | 273 => Ok(0), // madvise, fsync, fdatasync, sync, set_robust_list
        32 => sys_dup(t, a[0]),
        33 => sys_dup3(t, a[0], a[1] as u32 as usize, 0, true),
        34 => sys_pause(t),
        35 => sys_nanosleep(t, a[0], a[1]),
        #[cfg(target_pointer_width = "32")]
        37 => Ok(0), // alarm
        39 => Ok(t.info.pid as isize),
        186 => Ok(t.tid as isize),
        40 => sys_sendfile(t, a[0], a[1], a[2], a[3]),
        56 => sys_clone(t, a[0], a[1], a[2], a[3], a[4]),
        57 | 58 => process::fork(t, None, nr == 58).map(|p| p as isize),
        59 => return sys_execve(t, a[0], a[1], a[2]),
        60 => return Action::ExitThread((a[0] as i32 & 0xFF) << 8),
        231 => return Action::Exit((a[0] as i32 & 0xFF) << 8),
        61 => sys_wait4(t, a[0] as i32 as i64, a[1], a[2]),
        62 => sys_kill(t, a[0] as i32 as i64, a[1] as u32),
        200 => sys_tkill(a[0] as i32 as i64, a[1] as u32),
        234 => sys_tkill(a[1] as i32 as i64, a[2] as u32),
        63 => sys_uname(t, a[0]),
        72 => sys_fcntl(t, a[0], a[1], a[2]),
        76 => sys_truncate(t, a[0], a[1] as u64),
        77 => sys_ftruncate(t, a[0], a[1] as u64),
        79 => sys_getcwd(t, a[0], a[1]),
        80 => sys_chdir(t, a[0]),
        81 => sys_fchdir(t, a[0]),
        82 => sys_rename(t, AT_FDCWD, a[0], AT_FDCWD, a[1]),
        83 => sys_mkdir(t, AT_FDCWD, a[0], a[1]),
        84 => sys_unlink(t, AT_FDCWD, a[0], AT_REMOVEDIR),
        85 => sys_openat(t, AT_FDCWD, a[0], (O_CREAT | O_WRONLY | O_TRUNC) as usize, a[1]),
        86 => sys_link(t, AT_FDCWD, a[0], AT_FDCWD, a[1], 0),
        265 => sys_link(t, a[0] as i32 as isize, a[1], a[2] as i32 as isize, a[3], a[4]),
        87 => sys_unlink(t, AT_FDCWD, a[0], 0),
        88 => sys_symlink(t, a[0], AT_FDCWD, a[1]),
        89 => sys_readlink(t, AT_FDCWD, a[0], a[1], a[2]),
        90 => sys_chmod(t, AT_FDCWD, a[0], a[1]),
        91 => sys_fchmod(t, a[0], a[1]),
        92..=94 | 260 => Ok(0), // chown family: single-user system
        95 => {
            let old = t.umask;
            t.umask = a[0] as u32 & 0o777;
            Ok(old as isize)
        }
        96 => sys_gettimeofday(t, a[0]),
        97 => sys_prlimit(t, a[0], 0, a[1]),
        98 => t.write_mem(a[1], &[0u8; 144]).map(|_| 0),
        99 => sys_sysinfo(t, a[0]),
        100 => sys_times(t, a[0]),
        102 | 104 | 107 | 108 => Ok(0), // uid/gid: root
        105 | 106 | 113 | 114 | 116 | 117 | 119 => Ok(0), // set*id, setgroups
        115 => Ok(0), // getgroups: none
        109 => sys_setpgid(t, a[0] as u32, a[1] as u32),
        110 => Ok(*t.info.ppid.lock() as isize),
        111 => Ok(*t.info.pgid.lock() as isize),
        112 => {
            *t.info.sid.lock() = t.info.pid;
            *t.info.pgid.lock() = t.info.pid;
            Ok(t.info.pid as isize)
        }
        121 => sys_getpgid(t, a[0] as u32),
        124 => Ok(*t.info.sid.lock() as isize),
        131 => {
            if a[1] != 0 { t.write_mem(a[1], &[0u8; 24]).map(|_| 0) } else { Ok(0) }
        }
        137 => sys_statfs(t, a[1]),
        138 => sys_statfs(t, a[1]),
        157 => sys_prctl(t, a[0], a[1]),
        158 => abi::arch_prctl(t, a[0], a[1]),
        160 => Ok(0), // setrlimit
        201 => sys_time(t, a[0]),
        202 => crate::futex::sys_futex(t, a[0], a[1], a[2], a[3], a[4], a[5]),
        23 => sys_select(t, a[0], a[1], a[2], a[3], a[4], 0, false),
        270 => sys_select(t, a[0], a[1], a[2], a[3], a[4], a[5], true),
        284 => sys_eventfd(t, a[0], 0),
        290 => sys_eventfd(t, a[0], a[1]),
        204 => {
            t.write_mem(a[2], &1u64.to_le_bytes()).map(|_| 8)
        }
        217 => sys_getdents64(t, a[0], a[1], a[2]),
        218 => {
            t.clear_child_tid = a[0];
            Ok(t.tid as isize)
        }
        228 => sys_clock_gettime(t, a[0], a[1]),
        227 => set_wall_clock(t, a[1], 1000),
        164 => set_wall_clock(t, a[0], 1),
        229 => {
            if a[1] != 0 { write_timespec(t, a[1], 0, 1).map(|_| 0) } else { Ok(0) }
        }
        230 => sys_clock_nanosleep(t, a[0], a[1], a[2], a[3]),
        257 => sys_openat(t, a[0] as i32 as isize, a[1], a[2], a[3]),
        258 => sys_mkdir(t, a[0] as i32 as isize, a[1], a[2]),
        262 => sys_stat(t, a[0] as i32 as isize, a[1], a[2], a[3]),
        263 => sys_unlink(t, a[0] as i32 as isize, a[1], a[2]),
        264 | 316 => sys_rename(t, a[0] as i32 as isize, a[1], a[2] as i32 as isize, a[3]),
        266 => sys_symlink(t, a[0], a[1] as i32 as isize, a[2]),
        267 => sys_readlink(t, a[0] as i32 as isize, a[1], a[2], a[3]),
        268 => sys_chmod(t, a[0] as i32 as isize, a[1], a[2]),
        269 | 439 => sys_access(t, a[0] as i32 as isize, a[1]),
        271 => sys_ppoll(t, a[0], a[1], a[2], a[3]),
        292 => sys_dup3(t, a[0], a[1] as u32 as usize, a[2], false),
        293 => sys_pipe(t, a[0], a[1]),
        302 => sys_prlimit(t, a[1], a[2], a[3]),
        318 => sys_getrandom(t, a[0], a[1]),
        332 => sys_statx(t, a[0] as i32 as isize, a[1], a[2], a[4]),
        334 => Err(ENOSYS), // rseq
        435 => Err(ENOSYS), // clone3: C libraries fall back to clone
        247 => sys_waitid(t, a[0], a[1], a[2], a[3]),
        // Internal numbers above 1000: calls only 32-bit ABIs have.
        1001 => sys_llseek(t, a[0], ((a[1] as u64) << 32 | a[2] as u64) as i64, a[3], a[4]),
        _ => {
            #[cfg(target_pointer_width = "64")]
            let known = crate::more::dispatch(t, nr, a);
            #[cfg(target_pointer_width = "32")]
            let known = None;
            known.unwrap_or_else(|| {
                unimplemented(nr);
                Err(ENOSYS)
            })
        }
    };
    Action::Return(match r {
        Ok(v) => v,
        Err(e) => -(e as isize),
    })
}

fn unimplemented(nr: usize) {
    static SEEN: SpinLock<[u64; 8]> = SpinLock::new([0; 8]);
    let mut s = SEEN.lock();
    if nr < 512 && s[nr / 64] & (1 << (nr % 64)) == 0 {
        s[nr / 64] |= 1 << (nr % 64);
        drop(s);
        sbf::kprintln!("[linux] unimplemented syscall {}", nr);
    }
}

// ---------------------------------------------------------------- paths

fn path_at(t: &mut Thread, dirfd: isize, ptr: usize) -> Result<String, Errno> {
    let p = t.read_cstr(ptr, 4096)?;
    resolve_at(t, dirfd, &p)
}

fn resolve_at(t: &Thread, dirfd: isize, p: &str) -> Result<String, Errno> {
    if p.starts_with('/') || dirfd == AT_FDCWD {
        return Ok(t.abs_path(p));
    }
    let f = t.fds.get(dirfd as usize)?;
    Ok(vfs::normalize(&f.path, p))
}

// ---------------------------------------------------------------- files

fn sys_openat(t: &mut Thread, dirfd: isize, pathp: usize, flags: usize, mode: usize) -> R {
    let flags = flags as u32;
    let path = path_at(t, dirfd, pathp)?;
    let f = open_path(t, path, flags, mode as u32)?;
    t.fds.alloc(f, 0, flags & O_CLOEXEC != 0).map(|fd| fd as isize)
}

/// open(2) on an absolute path: the open file, not yet in the fd table
/// (the NT personality's NtCreateFile uses it too).
pub fn open_path(t: &Thread, path: String, flags: u32, mode: u32) -> Result<alloc::sync::Arc<OpenFile>, Errno> {
    let node = match vfs::lookup(&path, flags & O_NOFOLLOW == 0) {
        Ok(n) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Err(EEXIST);
            }
            n
        }
        Err(ENOENT) if flags & O_CREAT != 0 => {
            let (dir, name) = vfs::lookup_parent(&path)?;
            let n = Inode::new_file(mode & !t.umask, FileData::Ram(Vec::new()));
            dir.link(&name, n.clone())?;
            n
        }
        Err(e) => return Err(e),
    };
    if flags & O_DIRECTORY != 0 && !node.is_dir() {
        return Err(ENOTDIR);
    }
    if node.is_dir() && flags & O_ACCMODE != 0 {
        return Err(EISDIR);
    }
    if flags & O_TRUNC != 0 && flags & O_ACCMODE != 0 && node.mode() & S_IFMT == S_IFREG {
        node.truncate(0)?;
    }
    // /dev/tty is the console only for the console's session (the boot
    // session); a process that left it with setsid() has no controlling
    // terminal, as on Linux (job-control shells then run without job
    // control instead of fighting the console's shell for the terminal).
    if node.dev() == Some(Dev::Console) && path.ends_with("tty") && !in_console_session(t) {
        return Err(ENXIO);
    }
    let keep = flags & (O_ACCMODE | O_APPEND | O_NONBLOCK | O_DIRECTORY);
    Ok(match node.dev() {
        Some(Dev::Char(major, minor)) => OpenFile::special(crate::devices::open(t, major, minor)?, keep, path),
        _ => OpenFile::node(node, keep, path),
    })
}

/// Reads up to `len` bytes from `f` (at `pos`, or its offset if None).
pub fn file_read(t: &Thread, f: &OpenFile, len: usize, pos: Option<u64>) -> Result<Vec<u8>, Errno> {
    if !f.readable() {
        return Err(EBADF);
    }
    let mut buf = vec![0u8; len.min(IO_CHUNK)];
    let info = t.info.clone();
    let intr = move || info.killed();
    let n = match &f.kind {
        Kind::PipeRead(p) => p.read(&mut buf, f.nonblock(), &intr)?,
        Kind::PipeWrite(_) => return Err(EBADF),
        Kind::Special(s) => match pos {
            Some(off) => s.pread(&mut buf, off)?,
            None => s.read(t, &mut buf, f.nonblock())?,
        },
        Kind::Node(node) => match node.dev() {
            Some(Dev::Console) => tty::read(&mut buf, f.nonblock(), &intr)?,
            Some(Dev::Null) => 0,
            Some(Dev::Zero) => buf.len(),
            Some(Dev::Char(..)) => return Err(ENXIO),
            None => {
                if node.is_dir() {
                    return Err(EISDIR);
                }
                let off = pos.unwrap_or_else(|| *f.offset.lock());
                let n = node.read_at(off, &mut buf)?;
                if pos.is_none() {
                    *f.offset.lock() = off + n as u64;
                }
                n
            }
        },
    };
    buf.truncate(n);
    Ok(buf)
}

pub fn file_write(t: &Thread, f: &OpenFile, data: &[u8], pos: Option<u64>) -> Result<usize, Errno> {
    if !f.writable() {
        return Err(EBADF);
    }
    let info = t.info.clone();
    let intr = move || info.killed();
    match &f.kind {
        Kind::PipeWrite(p) => p.write(data, f.nonblock(), &intr).inspect_err(|&e| {
            if e == EPIPE {
                process::signal(&t.info, SIGPIPE);
            }
        }),
        Kind::PipeRead(_) => Err(EBADF),
        Kind::Special(s) => match pos {
            Some(off) => s.pwrite(data, off),
            None => s.send(t, data, f.nonblock()).inspect_err(|&e| {
                if e == EPIPE {
                    process::signal(&t.info, SIGPIPE);
                }
            }),
        },
        Kind::Node(node) => match node.dev() {
            Some(Dev::Console) => Ok(tty::write(data)),
            Some(_) => Ok(data.len()),
            None => {
                let off = match pos {
                    Some(p) => p,
                    None if *f.flags.lock() & O_APPEND != 0 => node.size(),
                    None => *f.offset.lock(),
                };
                let n = node.write_at(off, data)?;
                if pos.is_none() {
                    *f.offset.lock() = off + n as u64;
                }
                Ok(n)
            }
        },
    }
}

fn sys_read(t: &mut Thread, fd: usize, buf: usize, len: usize) -> R {
    let f = t.fds.get(fd)?;
    let data = file_read(t, &f, len, None)?;
    t.write_mem(buf, &data)?;
    Ok(data.len() as isize)
}

fn sys_write(t: &mut Thread, fd: usize, buf: usize, len: usize) -> R {
    let f = t.fds.get(fd)?;
    let data = t.read_mem(buf, len.min(1 << 20))?;
    file_write(t, &f, &data, None).map(|n| n as isize)
}

fn sys_pread(t: &mut Thread, fd: usize, buf: usize, len: usize, off: u64) -> R {
    let f = t.fds.get(fd)?;
    let data = file_read(t, &f, len, Some(off))?;
    t.write_mem(buf, &data)?;
    Ok(data.len() as isize)
}

fn sys_pwrite(t: &mut Thread, fd: usize, buf: usize, len: usize, off: u64) -> R {
    let f = t.fds.get(fd)?;
    let data = t.read_mem(buf, len.min(1 << 20))?;
    file_write(t, &f, &data, Some(off)).map(|n| n as isize)
}

pub fn iovecs(t: &mut Thread, iov: usize, cnt: usize) -> Result<Vec<(usize, usize)>, Errno> {
    if cnt > 1024 {
        return Err(EINVAL);
    }
    let raw = t.read_mem(iov, cnt * 2 * PTR)?;
    let word = |b: &[u8]| {
        let mut w = [0u8; PTR];
        w.copy_from_slice(&b[..PTR]);
        usize::from_le_bytes(w)
    };
    Ok(raw
        .chunks(2 * PTR)
        .map(|c| (word(&c[..PTR]), word(&c[PTR..])))
        .collect())
}

fn sys_writev(t: &mut Thread, fd: usize, iov: usize, cnt: usize) -> R {
    let f = t.fds.get(fd)?;
    let mut all = Vec::new();
    for (base, len) in iovecs(t, iov, cnt)? {
        all.extend_from_slice(&t.read_mem(base, len.min(1 << 20))?);
    }
    file_write(t, &f, &all, None).map(|n| n as isize)
}

fn sys_readv(t: &mut Thread, fd: usize, iov: usize, cnt: usize) -> R {
    let f = t.fds.get(fd)?;
    let vecs = iovecs(t, iov, cnt)?;
    let total: usize = vecs.iter().map(|v| v.1).sum();
    let data = file_read(t, &f, total, None)?;
    let mut done = 0;
    for (base, len) in vecs {
        if done >= data.len() {
            break;
        }
        let k = len.min(data.len() - done);
        t.write_mem(base, &data[done..done + k])?;
        done += k;
    }
    Ok(done as isize)
}

fn sys_sendfile(t: &mut Thread, out_fd: usize, in_fd: usize, offp: usize, count: usize) -> R {
    let (fin, fout) = (t.fds.get(in_fd)?, t.fds.get(out_fd)?);
    let pos = if offp != 0 { Some(t.read_u64(offp)?) } else { None };
    let data = file_read(t, &fin, count, pos)?;
    let n = file_write(t, &fout, &data, None)?;
    if let Some(p) = pos {
        t.write_u64(offp, p + n as u64)?;
    }
    Ok(n as isize)
}

fn sys_lseek(t: &mut Thread, fd: usize, off: i64, whence: usize) -> R {
    let f = t.fds.get(fd)?;
    let Kind::Node(node) = &f.kind else { return Err(ESPIPE) };
    if node.dev() == Some(Dev::Console) {
        return Err(ESPIPE);
    }
    let base = match whence {
        0 => 0,
        1 => *f.offset.lock() as i64,
        2 => node.size() as i64,
        _ => return Err(EINVAL),
    };
    let new = base.checked_add(off).filter(|&v| v >= 0).ok_or(EINVAL)?;
    *f.offset.lock() = new as u64;
    Ok(new as isize)
}

/// stat()/statx() target: a path relative to dirfd, or dirfd itself with
/// AT_EMPTY_PATH and an empty path.
fn stat_at(t: &mut Thread, dirfd: isize, pathp: usize, flags: usize) -> Result<vfs::Stat, Errno> {
    let p = t.read_cstr(pathp, 4096)?;
    if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
        return fd_stat(t, dirfd as usize);
    }
    let path = resolve_at(t, dirfd, &p)?;
    Ok(vfs::lookup(&path, flags & AT_SYMLINK_NOFOLLOW == 0)?.stat())
}

fn fd_stat(t: &Thread, fd: usize) -> Result<vfs::Stat, Errno> {
    let f = t.fds.get(fd)?;
    Ok(match &f.kind {
        Kind::Node(n) => n.stat(),
        #[cfg(target_pointer_width = "64")]
        Kind::Special(_) if matches!(f.obj(), Obj::Socket(_)) => {
            vfs::Stat { ino: 0, mode: vfs::S_IFSOCK | 0o777, size: 0, nlink: 1, rdev: 0 }
        }
        _ => vfs::Stat { ino: 0, mode: S_IFIFO | 0o600, size: 0, nlink: 1, rdev: 0 },
    })
}

fn sys_stat(t: &mut Thread, dirfd: isize, pathp: usize, buf: usize, flags: usize) -> R {
    let st = stat_at(t, dirfd, pathp, flags)?;
    t.write_mem(buf, &abi::stat_bytes(&st))?;
    Ok(0)
}

fn sys_fstat(t: &mut Thread, fd: usize, buf: usize) -> R {
    let st = fd_stat(t, fd)?;
    t.write_mem(buf, &abi::stat_bytes(&st))?;
    Ok(0)
}

/// statx: the same 256-byte layout on every architecture (and the only
/// stat call 32-bit RISC-V has).
fn sys_statx(t: &mut Thread, dirfd: isize, pathp: usize, flags: usize, buf: usize) -> R {
    const STATX_BASIC_STATS: u32 = 0x7FF;
    let st = stat_at(t, dirfd, pathp, flags)?;
    let mut b = [0u8; 256];
    let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
    put(0, &STATX_BASIC_STATS.to_le_bytes());
    put(4, &4096u32.to_le_bytes()); // blksize
    put(16, &st.nlink.to_le_bytes());
    put(28, &(st.mode as u16).to_le_bytes());
    put(32, &st.ino.to_le_bytes());
    put(40, &st.size.to_le_bytes());
    put(48, &st.size.div_ceil(512).to_le_bytes());
    put(128, &((st.rdev >> 8) as u32 & 0xFFF).to_le_bytes()); // rdev major
    put(132, &(st.rdev as u32 & 0xFF).to_le_bytes()); // rdev minor
    t.write_mem(buf, &b)?;
    Ok(0)
}

/// _llseek (32-bit ABIs): the 64-bit offset comes in two halves and the
/// result goes to memory.
fn sys_llseek(t: &mut Thread, fd: usize, off: i64, result: usize, whence: usize) -> R {
    let pos = sys_lseek(t, fd, off, whence)?;
    t.write_u64(result, pos as u64)?;
    Ok(0)
}
fn sys_statfs(t: &mut Thread, buf: usize) -> R {
    let fs = sbf::mem::frame::stats();
    let mut b = [0u8; 120];
    let mut put = |o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    put(0, 0x0102_1994); // TMPFS_MAGIC
    put(8, 4096);
    put(16, fs.managed as u64);
    put(24, fs.free as u64);
    put(32, fs.free as u64);
    put(40, 4096);
    put(48, 4096);
    put(64, 255);
    put(72, 4096);
    t.write_mem(buf, &b)?;
    Ok(0)
}

fn sys_getdents64(t: &mut Thread, fd: usize, buf: usize, count: usize) -> R {
    let f = t.fds.get(fd)?;
    let Kind::Node(node) = &f.kind else { return Err(ENOTDIR) };
    let mut entries: Vec<(String, u64, u32)> = vec![(String::from("."), node.ino(), S_IFDIR), (String::from(".."), 1, S_IFDIR)];
    entries.extend(node.entries()?);
    let start = *f.offset.lock() as usize;
    let mut out = Vec::new();
    let mut idx = start;
    for (name, ino, mode) in entries.iter().skip(start) {
        let reclen = (19 + name.len() + 1 + 7) & !7;
        if out.len() + reclen > count {
            if out.is_empty() {
                return Err(EINVAL);
            }
            break;
        }
        let dtype: u8 = match mode & S_IFMT {
            S_IFDIR => 4,
            S_IFREG => 8,
            S_IFLNK => 10,
            S_IFIFO => 1,
            _ => 2,
        };
        out.extend_from_slice(&ino.to_le_bytes());
        out.extend_from_slice(&((idx + 1) as u64).to_le_bytes());
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(dtype);
        out.extend_from_slice(name.as_bytes());
        out.resize(out.len() + reclen - 19 - name.len(), 0);
        idx += 1;
    }
    *f.offset.lock() = idx as u64;
    t.write_mem(buf, &out)?;
    Ok(out.len() as isize)
}

fn sys_access(t: &mut Thread, dirfd: isize, pathp: usize) -> R {
    let path = path_at(t, dirfd, pathp)?;
    vfs::lookup(&path, true).map(|_| 0)
}

fn sys_getcwd(t: &mut Thread, buf: usize, size: usize) -> R {
    let mut b = t.cwd.clone().into_bytes();
    b.push(0);
    if b.len() > size {
        return Err(ERANGE);
    }
    t.write_mem(buf, &b)?;
    Ok(b.len() as isize)
}

fn sys_chdir(t: &mut Thread, pathp: usize) -> R {
    let path = path_at(t, AT_FDCWD, pathp)?;
    if !vfs::lookup(&path, true)?.is_dir() {
        return Err(ENOTDIR);
    }
    t.cwd = path;
    Ok(0)
}

fn sys_fchdir(t: &mut Thread, fd: usize) -> R {
    let f = t.fds.get(fd)?;
    match &f.kind {
        Kind::Node(n) if n.is_dir() => {
            t.cwd = f.path.clone();
            Ok(0)
        }
        _ => Err(ENOTDIR),
    }
}

fn sys_mkdir(t: &mut Thread, dirfd: isize, pathp: usize, mode: usize) -> R {
    let path = path_at(t, dirfd, pathp)?;
    let (dir, name) = vfs::lookup_parent(&path)?;
    dir.link(&name, Inode::new_dir(mode as u32 & !t.umask)).map(|_| 0)
}

fn sys_unlink(t: &mut Thread, dirfd: isize, pathp: usize, flags: usize) -> R {
    let path = path_at(t, dirfd, pathp)?;
    let (dir, name) = vfs::lookup_parent(&path)?;
    dir.unlink(&name, flags & AT_REMOVEDIR != 0).map(|_| 0)
}

fn sys_rename(t: &mut Thread, ofd: isize, oldp: usize, nfd: isize, newp: usize) -> R {
    let (old, new) = (path_at(t, ofd, oldp)?, path_at(t, nfd, newp)?);
    if old == new {
        return Ok(0);
    }
    let (odir, oname) = vfs::lookup_parent(&old)?;
    let (ndir, nname) = vfs::lookup_parent(&new)?;
    let node = odir.child(&oname)?;
    if let Ok(existing) = ndir.child(&nname) {
        ndir.unlink(&nname, existing.is_dir())?;
    }
    odir.unlink(&oname, node.is_dir())?;
    ndir.link(&nname, node).map(|_| 0)
}

/// A second name for a file (link counts are not kept).
fn sys_link(t: &mut Thread, ofd: isize, oldp: usize, nfd: isize, newp: usize, flags: usize) -> R {
    const AT_SYMLINK_FOLLOW: usize = 0x400;
    let (old, new) = (path_at(t, ofd, oldp)?, path_at(t, nfd, newp)?);
    let node = vfs::lookup(&old, flags & AT_SYMLINK_FOLLOW != 0)?;
    if node.is_dir() {
        return Err(EPERM);
    }
    let (dir, name) = vfs::lookup_parent(&new)?;
    dir.link(&name, node).map(|_| 0)
}

fn sys_symlink(t: &mut Thread, targetp: usize, dirfd: isize, linkp: usize) -> R {
    let target = t.read_cstr(targetp, 4096)?;
    let path = path_at(t, dirfd, linkp)?;
    let (dir, name) = vfs::lookup_parent(&path)?;
    dir.link(&name, Inode::new_symlink(&target)).map(|_| 0)
}

fn sys_readlink(t: &mut Thread, dirfd: isize, pathp: usize, buf: usize, size: usize) -> R {
    let path = path_at(t, dirfd, pathp)?;
    let target = vfs::lookup(&path, false)?.readlink()?;
    let b = &target.as_bytes()[..target.len().min(size)];
    t.write_mem(buf, b)?;
    Ok(b.len() as isize)
}

fn sys_chmod(t: &mut Thread, dirfd: isize, pathp: usize, mode: usize) -> R {
    let path = path_at(t, dirfd, pathp)?;
    vfs::lookup(&path, true)?.set_perm(mode as u32);
    Ok(0)
}

fn sys_fchmod(t: &mut Thread, fd: usize, mode: usize) -> R {
    match &t.fds.get(fd)?.kind {
        Kind::Node(n) => {
            n.set_perm(mode as u32);
            Ok(0)
        }
        _ => Err(EINVAL),
    }
}

fn sys_truncate(t: &mut Thread, pathp: usize, len: u64) -> R {
    let path = path_at(t, AT_FDCWD, pathp)?;
    vfs::lookup(&path, true)?.truncate(len).map(|_| 0)
}

fn sys_ftruncate(t: &mut Thread, fd: usize, len: u64) -> R {
    match &t.fds.get(fd)?.kind {
        Kind::Node(n) => n.truncate(len).map(|_| 0),
        _ => Err(EINVAL),
    }
}

// ---------------------------------------------------------------- descriptors

fn sys_dup(t: &mut Thread, fd: usize) -> R {
    let f = t.fds.get(fd)?;
    t.fds.alloc(f, 0, false).map(|n| n as isize)
}

fn sys_dup3(t: &mut Thread, old: usize, new: usize, flags: usize, dup2: bool) -> R {
    let f = t.fds.get(old)?;
    if old == new {
        return if dup2 { Ok(new as isize) } else { Err(EINVAL) };
    }
    if new >= MAX_FDS {
        return Err(EBADF);
    }
    t.fds.set(new, f, flags as u32 & O_CLOEXEC != 0);
    Ok(new as isize)
}

fn sys_pipe(t: &mut Thread, fds_ptr: usize, flags: usize) -> R {
    let (r, w) = OpenFile::pipe_pair();
    let flags = flags as u32;
    if flags & O_NONBLOCK != 0 {
        *r.flags.lock() |= O_NONBLOCK;
        *w.flags.lock() |= O_NONBLOCK;
    }
    let cloexec = flags & O_CLOEXEC != 0;
    let rfd = t.fds.alloc(r, 0, cloexec)?;
    let wfd = match t.fds.alloc(w, 0, cloexec) {
        Ok(fd) => fd,
        Err(e) => {
            let _ = t.fds.close(rfd);
            return Err(e);
        }
    };
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&(rfd as i32).to_le_bytes());
    b[4..].copy_from_slice(&(wfd as i32).to_le_bytes());
    t.write_mem(fds_ptr, &b)?;
    Ok(0)
}

fn sys_fcntl(t: &mut Thread, fd: usize, cmd: usize, arg: usize) -> R {
    let f = t.fds.get(fd)?;
    match cmd {
        0 => t.fds.alloc(f, arg, false).map(|n| n as isize),
        1030 => t.fds.alloc(f, arg, true).map(|n| n as isize),
        1 => Ok(t.fds.cloexec(fd)? as isize),
        2 => t.fds.set_cloexec(fd, arg & 1 != 0).map(|_| 0),
        3 => Ok(*f.flags.lock() as isize),
        4 => {
            let mut fl = f.flags.lock();
            *fl = (*fl & !(O_APPEND | O_NONBLOCK)) | (arg as u32 & (O_APPEND | O_NONBLOCK));
            Ok(0)
        }
        5..=7 => Ok(0), // record locks: single user
        _ => Err(EINVAL),
    }
}

/// Is the caller in the console's session (the first process's)?
#[inline(never)]
fn in_console_session(t: &Thread) -> bool {
    let sid = *t.info.sid.lock(); // (released before the lookup locks it again)
    crate::process::lookup(1).map_or(true, |p| *p.sid.lock() == sid)
}

fn is_console(f: &OpenFile) -> bool {
    matches!(&f.kind, Kind::Node(n) if n.dev() == Some(Dev::Console))
}

fn sys_ioctl(t: &mut Thread, fd: usize, req: usize, arg: usize) -> R {
    let f = t.fds.get(fd)?;
    if req == 0x5421 {
        // FIONBIO
        let on = t.read_mem(arg, 4)?.iter().any(|&b| b != 0);
        let mut fl = f.flags.lock();
        *fl = if on { *fl | O_NONBLOCK } else { *fl & !O_NONBLOCK };
        return Ok(0);
    }
    if let Kind::Special(s) = &f.kind {
        let s = s.clone();
        return s.ioctl(t, req, arg);
    }
    if !is_console(&f) {
        return Err(ENOTTY);
    }
    match req {
        0x5401 => t.write_mem(arg, &tty::get_termios()).map(|_| 0),
        0x5402..=0x5404 => {
            let v = t.read_mem(arg, tty::TERMIOS_SIZE)?;
            tty::set_termios(&v);
            Ok(0)
        }
        0x540F => t.write_u32(arg, tty::foreground()).map(|_| 0),
        0x5410 => {
            let b = t.read_mem(arg, 4)?;
            tty::set_foreground(u32::from_le_bytes(b.try_into().map_err(|_| EFAULT)?));
            Ok(0)
        }
        0x5413 => {
            let ws: [u16; 4] = [24, 80, 0, 0];
            let b: Vec<u8> = ws.iter().flat_map(|v| v.to_le_bytes()).collect();
            t.write_mem(arg, &b).map(|_| 0)
        }
        0x5414 | 0x540E | 0x5422 => Ok(0),
        0x541B => t.write_u32(arg, tty::readable() as u32).map(|_| 0),
        0x5429 => {
            let sid = *t.info.sid.lock();
            t.write_u32(arg, sid).map(|_| 0)
        }
        _ => Err(ENOTTY),
    }
}

/// Uptime `ms` from now; negative: never.
pub fn deadline(ms: i64) -> u64 {
    if ms < 0 { u64::MAX } else { sbf::time::uptime_us().saturating_add(ms as u64 * 1000) }
}

/// Runs a waiting call with the signal mask at `maskp` (0: unchanged), as
/// ppoll, pselect and epoll_pwait do: a signal it lets in is handled, then
/// the old mask is back.
pub fn with_mask<T>(t: &mut Thread, maskp: usize, f: impl FnOnce(&mut Thread) -> Result<T, Errno>) -> Result<T, Errno> {
    if maskp == 0 {
        return f(t);
    }
    let mask = t.read_u64(maskp)? & !((1 << 8) | (1 << 18));
    let old = t.info.set_blocked(mask);
    let r = f(t);
    if crate::signal::deliverable(&t.info) != 0 {
        t.restore_mask = Some(old);
    } else {
        t.info.set_blocked(old);
    }
    r
}

/// Waits until one of `files` (with the events asked for) is ready, and
/// returns what each is ready for. Whatever makes a file ready wakes
/// EVENTS, so nothing is polled.
fn wait_ready(t: &Thread, files: &[(Option<alloc::sync::Arc<OpenFile>>, i16)], deadline: u64) -> Result<Vec<i16>, Errno> {
    const ALWAYS: i16 = 0x18; // POLLERR, POLLHUP
    let mut out = vec![0i16; files.len()];
    let mut any = false;
    process::EVENTS.wait_until_deadline(
        || {
            for (r, (f, events)) in out.iter_mut().zip(files) {
                *r = f.as_ref().map_or(0, |f| f.ready() & (events | ALWAYS));
                any |= *r != 0;
            }
            any || t.info.killed()
        },
        deadline,
    );
    if !any && t.info.killed() { Err(EINTR) } else { Ok(out) }
}

fn do_poll(t: &mut Thread, fds_ptr: usize, n: usize, deadline: u64) -> R {
    if n > MAX_FDS {
        return Err(EINVAL);
    }
    let mut raw = t.read_mem(fds_ptr, n * 8)?;
    let mut files = Vec::with_capacity(n);
    let mut bad = false;
    for c in raw.chunks(8) {
        let fd = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        let f = t.fds.get(fd as usize).ok();
        bad |= fd >= 0 && f.is_none();
        files.push((if fd < 0 { None } else { f }, i16::from_le_bytes([c[4], c[5]])));
    }
    let revents = wait_ready(t, &files, if bad { 0 } else { deadline })?;
    let mut count = 0;
    for ((c, (f, _)), r) in raw.chunks_mut(8).zip(&files).zip(revents) {
        let r = if f.is_none() && c[3] & 0x80 == 0 { 0x20 } else { r }; // POLLNVAL
        c[6..8].copy_from_slice(&r.to_le_bytes());
        count += (r != 0) as isize;
    }
    t.write_mem(fds_ptr, &raw)?;
    Ok(count)
}

fn sys_eventfd(t: &mut Thread, init: usize, flags: usize) -> R {
    const EFD_SEMAPHORE: usize = 1;
    let efd = crate::eventfd::EventFd::new(init as u32 as u64, flags & EFD_SEMAPHORE != 0);
    let f = OpenFile::special(alloc::sync::Arc::new(crate::eventfd::EventFile(efd)), O_RDWR | (flags as u32 & O_NONBLOCK), String::from("anon_inode:[eventfd]"));
    t.fds.alloc(f, 0, flags as u32 & O_CLOEXEC != 0).map(|fd| fd as isize)
}

/// select / pselect6 over fd_set bitmaps (`pselect`: timespec, else timeval).
#[allow(clippy::too_many_arguments)]
fn sys_select(t: &mut Thread, nfds: usize, rp: usize, wp: usize, ep: usize, tp: usize, maskp: usize, pselect: bool) -> R {
    if nfds > 1024 {
        return Err(EINVAL);
    }
    let bytes = nfds.div_ceil(64) * 8;
    let read_set = |t: &mut Thread, p: usize| -> Result<Vec<u8>, Errno> { if p == 0 { Ok(vec![0u8; bytes]) } else { t.read_mem(p, bytes) } };
    let (rin, win) = (read_set(t, rp)?, read_set(t, wp)?);
    if ep != 0 {
        t.write_mem(ep, &vec![0u8; bytes])?; // no exceptional conditions
    }
    let deadline = if tp == 0 {
        u64::MAX
    } else {
        let (s, frac) = (t.read_u64(tp)?, t.read_u64(tp + 8)?);
        sbf::time::uptime_us().saturating_add(s.saturating_mul(1_000_000)).saturating_add(if pselect { frac.div_ceil(1000) } else { frac })
    };
    let (mut nums, mut files) = (Vec::new(), Vec::new());
    for fd in 0..nfds {
        let bit = |v: &[u8]| v[fd / 8] >> (fd % 8) & 1 != 0;
        let events = if bit(&rin) { POLLIN } else { 0 } | if bit(&win) { POLLOUT } else { 0 };
        if events != 0 {
            nums.push(fd);
            files.push((Some(t.fds.get(fd)?), events));
        }
    }
    // (pselect6's last argument points at the mask and its size)
    let mask = if pselect && maskp != 0 { t.read_ptr(maskp)? } else { 0 };
    let r = with_mask(t, mask, |t| wait_ready(t, &files, deadline))?;
    let (mut rout, mut wout) = (vec![0u8; bytes], vec![0u8; bytes]);
    let mut n = 0;
    for ((fd, (_, events)), r) in nums.into_iter().zip(&files).zip(r) {
        // an error or hang-up makes a read (or write) return at once
        if events & POLLIN != 0 && r & (POLLIN | 0x18) != 0 {
            rout[fd / 8] |= 1 << (fd % 8);
            n += 1;
        }
        if events & POLLOUT != 0 && r & (POLLOUT | 8) != 0 {
            wout[fd / 8] |= 1 << (fd % 8);
            n += 1;
        }
    }
    if rp != 0 {
        t.write_mem(rp, &rout)?;
    }
    if wp != 0 {
        t.write_mem(wp, &wout)?;
    }
    Ok(n)
}

fn sys_poll(t: &mut Thread, fds: usize, n: usize, timeout: i64) -> R {
    do_poll(t, fds, n, deadline(timeout))
}

fn sys_ppoll(t: &mut Thread, fds: usize, n: usize, tsp: usize, maskp: usize) -> R {
    let d = if tsp == 0 {
        u64::MAX
    } else {
        let (s, ns) = (t.read_u64(tsp)?, t.read_u64(tsp + 8)?);
        sbf::time::uptime_us().saturating_add(s.saturating_mul(1_000_000)).saturating_add(ns.div_ceil(1000))
    };
    with_mask(t, maskp, |t| do_poll(t, fds, n, d))
}

// ---------------------------------------------------------------- memory

/// Without an MMU: every mapping is a fresh region (file mappings are
/// private copies), so no address hint or MAP_FIXED can be honoured.
#[cfg(target_pointer_width = "32")]
fn sys_mmap(t: &mut Thread, _addr: usize, len: usize, prot: usize, flags: usize, fd: usize, off: usize) -> R {
    if len == 0 || off % PAGE_SIZE != 0 {
        return Err(EINVAL);
    }
    let perm = Perm { write: prot & 2 != 0, exec: prot & 4 != 0 };
    let fixed = flags & (0x10 | 0x10_0000) != 0;
    let node = if flags & 0x20 != 0 {
        None
    } else {
        let f = t.fds.get(fd as i32 as usize)?;
        let Kind::Node(node) = &f.kind else { return Err(ENODEV) };
        if node.dev().is_some() || node.is_dir() {
            return Err(ENODEV);
        }
        Some(node.clone())
    };
    let data = match node {
        Some(node) => {
            let mut buf = vec![0u8; len.min(node.size().saturating_sub(off as u64) as usize)];
            let n = node.read_at(off as u64, &mut buf)?;
            buf.truncate(n);
            buf
        }
        None => Vec::new(),
    };
    let mut mm = t.mm.lock();
    let mut vm = t.space.lock();
    let at = mm.map(&mut vm, len, perm, fixed)?;
    vm.write(at, &data).map_err(|_| EFAULT)?;
    Ok(at as isize)
}

#[cfg(target_pointer_width = "32")]
fn sys_munmap(t: &mut Thread, addr: usize, len: usize) -> R {
    if len == 0 {
        return Err(EINVAL);
    }
    t.mm.lock().unmap(&mut t.space.lock(), addr).map(|_| 0)
}

#[cfg(target_pointer_width = "64")]
fn sys_mmap(t: &mut Thread, addr: usize, len: usize, prot: usize, flags: usize, fd: usize, off: usize) -> R {
    if len == 0 || off % PAGE_SIZE != 0 {
        return Err(EINVAL);
    }
    let len = page_up(len);
    let perm = Perm { write: prot & 2 != 0, exec: prot & 4 != 0 };
    let fixed = flags & (0x10 | 0x10_0000) != 0;
    let file = if flags & 0x20 != 0 { None } else { Some(t.fds.get(fd as i32 as usize)?) };
    // Device memory (a VFIO BAR): mapped as is, shared, never copied.
    if let Some(Kind::Special(s)) = file.as_ref().map(|f| &f.kind) {
        let m = s.mmap(off as u64, len)?;
        let at = {
            let mut mm = t.mm.lock();
            let mut vm = t.space.lock();
            let at = mm.place(addr, len, fixed)?;
            if fixed {
                vm.unmap(at, len);
                mm.remove(at, at + len);
            }
            match &m {
                Mapping::Device { claim, bar, offset } => {
                    vm.map_device(at, claim, *bar, *offset, len, perm.write).map_err(|_| EINVAL)?;
                    mm.add(at, at + len, Perm { write: perm.write, exec: false });
                }
                Mapping::Dma { buf, offset, uncached } => {
                    vm.map_dma(at, buf, *offset, len, perm.write, *uncached).map_err(|_| EINVAL)?;
                    #[cfg(target_arch = "aarch64")]
                    if len >= 16 << 20 {
                        sbf::console::log_bytes(alloc::format!("[hw] DMA memory mapped at {:#x}\n", at).as_bytes());
                    }
                    mm.add(at, at + len, Perm { write: perm.write, exec: false });
                }
                #[cfg(target_arch = "aarch64")]
                Mapping::Fb { screen } => {
                    vm.map_fb(at, screen, 0, len, perm.write).map_err(|_| EINVAL)?;
                    mm.add(at, at + len, Perm { write: perm.write, exec: false });
                }
                Mapping::Mmio { claim, offset } => {
                    vm.map_mmio(at, claim, *offset, len, perm.write).map_err(|_| EINVAL)?;
                    mm.add(at, at + len, Perm { write: perm.write, exec: false });
                }
                Mapping::KernelFilled(_) => {
                    vm.map_zeroed(at, len, Perm { write: false, exec: false }).map_err(|_| ENOMEM)?;
                    mm.add(at, at + len, Perm { write: false, exec: false });
                }
            }
            at
        };
        if let Mapping::KernelFilled(owner) = m {
            owner.mapped(alloc::sync::Arc::downgrade(&t.space), at, len)?;
        }
        return Ok(at as isize);
    }
    let node = match &file {
        None => None,
        Some(f) => {
            let Kind::Node(node) = &f.kind else { return Err(ENODEV) };
            if node.dev().is_some() || node.is_dir() {
                return Err(ENODEV);
            }
            Some(node.clone())
        }
    };
    // File contents are read before taking the locks (which mask interrupts).
    let backing = match &node {
        None => None,
        Some(node) => match node.frames().filter(|_| !perm.write) {
            Some(frames) => Some(Ok(frames)),
            None => {
                let mut buf = vec![0u8; len.min(node.size().saturating_sub(off as u64) as usize)];
                let n = node.read_at(off as u64, &mut buf)?;
                buf.truncate(n);
                Some(Err(buf))
            }
        },
    };
    let mut mm = t.mm.lock();
    let mut vm = t.space.lock();
    let at = mm.place(addr, len, fixed)?;
    if fixed {
        vm.unmap(at, len);
        mm.remove(at, at + len);
    }
    match backing {
        // MAP_SHARED | MAP_ANONYMOUS: the same pages in every child
        None if flags & 0x3 == 1 => vm.map_zeroed_shared(at, len, perm).map_err(|_| ENOMEM)?,
        None => {}
        Some(Ok(frames)) => {
            let first = off / PAGE_SIZE;
            let pages = (len / PAGE_SIZE).min(frames.pages().saturating_sub(first));
            vm.map_shared(at, &frames, first, pages, perm).map_err(|_| ENOMEM)?;
        }
        Some(Err(buf)) => {
            vm.map_zeroed(at, len, Perm::RW).map_err(|_| ENOMEM)?;
            vm.write(at, &buf).map_err(|_| EFAULT)?;
            vm.protect(at, len, perm).map_err(|_| ENOMEM)?;
        }
    }
    mm.add(at, at + len, perm);
    Ok(at as isize)
}

#[cfg(target_pointer_width = "64")]
fn sys_munmap(t: &mut Thread, addr: usize, len: usize) -> R {
    if addr % PAGE_SIZE != 0 || len == 0 {
        return Err(EINVAL);
    }
    let len = page_up(len);
    let mut mm = t.mm.lock();
    t.space.lock().unmap(addr, len);
    mm.remove(addr, addr + len);
    Ok(0)
}

fn sys_mprotect(t: &mut Thread, addr: usize, len: usize, prot: usize) -> R {
    // (Without an MMU, mappings are frame-aligned regions.)
    if crate::process::MMU && addr % PAGE_SIZE != 0 {
        return Err(EINVAL);
    }
    let perm = Perm { write: prot & 2 != 0, exec: prot & 4 != 0 };
    t.mm.lock().protect(&mut t.space.lock(), addr, addr + page_up(len), perm).map(|_| 0)
}

// ---------------------------------------------------------------- processes

fn sys_clone(t: &mut Thread, flags: usize, newsp: usize, ptid: usize, ctid: usize, tls: usize) -> R {
    const CLONE_VM: usize = 0x100;
    const CLONE_FILES: usize = 0x400;
    const CLONE_VFORK: usize = 0x4000;
    const CLONE_THREAD: usize = 0x1_0000;
    const CLONE_SETTLS: usize = 0x8_0000;
    const CLONE_PARENT_SETTID: usize = 0x10_0000;
    const CLONE_CHILD_CLEARTID: usize = 0x20_0000;
    const CLONE_CHILD_SETTID: usize = 0x100_0000;
    if flags & CLONE_VM != 0 && flags & CLONE_VFORK == 0 {
        // A thread. Without CLONE_THREAD it would be a separate process
        // sharing memory, which nothing here uses.
        if flags & CLONE_THREAD == 0 {
            return Err(EINVAL);
        }
        let spec = process::ThreadSpec {
            stack: newsp,
            tls: (flags & CLONE_SETTLS != 0).then_some(tls),
            share_files: flags & CLONE_FILES != 0,
            set_child_tid: if flags & CLONE_CHILD_SETTID != 0 { ctid } else { 0 },
            clear_child_tid: if flags & CLONE_CHILD_CLEARTID != 0 { ctid } else { 0 },
            setup: None,
            #[cfg(target_arch = "x86_64")]
            nt_thread: None,
        };
        let tid = process::spawn_thread(t, spec)?;
        if flags & CLONE_PARENT_SETTID != 0 {
            t.write_u32(ptid, tid)?;
        }
        return Ok(tid as isize);
    }
    let saved = (t.ctx.sp(), t.ctx.tls());
    if newsp != 0 {
        t.ctx.set_sp(newsp);
    }
    if flags & CLONE_SETTLS != 0 {
        t.ctx.set_tls(tls);
    }
    let r = process::fork(t, (flags & CLONE_CHILD_SETTID != 0).then_some(ctid), flags & CLONE_VFORK != 0);
    t.ctx.set_sp(saved.0);
    t.ctx.set_tls(saved.1);
    let pid = r?;
    if flags & CLONE_PARENT_SETTID != 0 {
        t.write_u32(ptid, pid)?;
    }
    Ok(pid as isize)
}

fn sys_execve(t: &mut Thread, pathp: usize, argvp: usize, envp: usize) -> Action {
    let r = (|| {
        let path = path_at(t, AT_FDCWD, pathp)?;
        let argv = t.read_str_array(argvp)?;
        let env = t.read_str_array(envp)?;
        process::exec(t, &path, argv, env)
    })();
    match r {
        Ok(()) => Action::Replaced,
        Err(e) => Action::Return(-(e as isize)),
    }
}

fn sys_wait4(t: &mut Thread, pid: i64, status: usize, options: usize) -> R {
    match process::wait(t, pid, options & 1 != 0)? {
        Some((p, st)) => {
            if status != 0 {
                t.write_u32(status, st as u32)?;
            }
            Ok(p as isize)
        }
        None => Ok(0),
    }
}

/// waitid(idtype, id, infop, options): the only wait call on 32-bit
/// RISC-V. Fills a siginfo_t for SIGCHLD.
fn sys_waitid(t: &mut Thread, idtype: usize, id: usize, infop: usize, options: usize) -> R {
    const WNOHANG: usize = 1;
    const WEXITED: usize = 4;
    const SIGCHLD: u32 = 17;
    if options & WEXITED == 0 {
        return Err(EINVAL); // only exit events are tracked
    }
    let pid: i64 = match idtype {
        0 => -1,                  // P_ALL
        1 => id as i32 as i64,    // P_PID
        2 => -(id as i32 as i64), // P_PGID (0: own group)
        _ => return Err(EINVAL),
    };
    let r = process::wait(t, pid, options & WNOHANG != 0)?;
    if infop != 0 {
        let mut b = [0u8; 128];
        if let Some((p, st)) = r {
            // si_signo, si_errno, si_code, then the union (pointer-aligned):
            // si_pid, si_uid, si_status.
            let (code, status) = if st & 0x7F == 0 { (1u32, (st >> 8) & 0xFF) } else { (2u32, st & 0x7F) };
            let u = if PTR == 8 { 16 } else { 12 };
            b[0..4].copy_from_slice(&SIGCHLD.to_le_bytes());
            b[8..12].copy_from_slice(&code.to_le_bytes());
            b[u..u + 4].copy_from_slice(&p.to_le_bytes());
            b[u + 8..u + 12].copy_from_slice(&(status as u32).to_le_bytes());
        }
        t.write_mem(infop, &b)?;
    }
    Ok(0)
}

/// tkill/tgkill: signals are per process here, so this signals the
/// thread's process.
fn sys_tkill(tid: i64, sig: u32) -> R {
    if sig as usize >= process::NSIG || tid <= 0 {
        return Err(EINVAL);
    }
    let target = process::lookup_tid(tid as u32).ok_or(ESRCH)?;
    crate::signal::post(&target, sig, Some(tid as u32));
    Ok(0)
}

fn sys_kill(t: &mut Thread, pid: i64, sig: u32) -> R {
    if sig as usize >= process::NSIG {
        return Err(EINVAL);
    }
    match pid {
        p if p > 0 => {
            let target = process::lookup(p as u32).ok_or(ESRCH)?;
            process::signal(&target, sig);
            Ok(0)
        }
        0 => {
            // (copied first: the guard must not live while signal_group
            // takes every process's pgid lock, this one's included)
            let pgid = *t.info.pgid.lock();
            process::signal_group(pgid, sig);
            Ok(0)
        }
        -1 => {
            for p in process::all() {
                if p.pid != 1 && p.pid != t.info.pid {
                    process::signal(&p, sig);
                }
            }
            Ok(0)
        }
        g => {
            if process::signal_group(-g as u32, sig) == 0 {
                return Err(ESRCH);
            }
            Ok(0)
        }
    }
}

fn sys_setpgid(t: &mut Thread, pid: u32, pgid: u32) -> R {
    let target = if pid == 0 || pid == t.info.pid { t.info.clone() } else { process::lookup(pid).ok_or(ESRCH)? };
    *target.pgid.lock() = if pgid == 0 { target.pid } else { pgid };
    Ok(0)
}

fn sys_getpgid(t: &mut Thread, pid: u32) -> R {
    let target = if pid == 0 { t.info.clone() } else { process::lookup(pid).ok_or(ESRCH)? };
    Ok(*target.pgid.lock() as isize)
}

fn sys_sigaction(t: &mut Thread, sig: usize, act: usize, oact: usize) -> R {
    if sig == 0 || sig >= process::NSIG || ((sig == 9 || sig == 19) && act != 0) {
        return Err(EINVAL);
    }
    let old = t.info.actions.lock()[sig];
    // struct sigaction: handler, flags (long), [restorer,] mask (64 bits).
    let mask_at = if abi::SIGACTION_HAS_RESTORER { 3 * PTR } else { 2 * PTR };
    let size = mask_at + 8;
    if oact != 0 {
        let mut b = [0u8; 32];
        b[..PTR].copy_from_slice(&old.handler.to_le_bytes());
        b[PTR..2 * PTR].copy_from_slice(&(old.flags as usize).to_le_bytes());
        if abi::SIGACTION_HAS_RESTORER {
            b[2 * PTR..3 * PTR].copy_from_slice(&old.restorer.to_le_bytes());
        }
        b[mask_at..mask_at + 8].copy_from_slice(&old.mask.to_le_bytes());
        t.write_mem(oact, &b[..size])?;
    }
    if act != 0 {
        let b = t.read_mem(act, size)?;
        let w = |o: usize| {
            let mut x = [0u8; PTR];
            x.copy_from_slice(&b[o..o + PTR]);
            usize::from_le_bytes(x)
        };
        let mask = u64::from_le_bytes(b[mask_at..mask_at + 8].try_into().unwrap_or([0; 8]));
        // the field means something only with SA_RESTORER (glibc on AArch64
        // leaves it uninitialized)
        let restorer = if abi::SIGACTION_HAS_RESTORER && w(PTR) & 0x0400_0000 != 0 { w(2 * PTR) } else { 0 };
        let new = SigAction { handler: w(0), flags: w(PTR) as u64, restorer, mask };
        t.info.actions.lock()[sig] = new;
        if new.handler == 1 || (new.handler == 0 && crate::signal::default_ignored(sig as u32)) {
            *t.info.pending.lock() &= !(1u64 << (sig - 1)); // discard what is now ignored
        }
    }
    Ok(0)
}

fn sys_sigprocmask(t: &mut Thread, how: usize, set: usize, oset: usize) -> R {
    let old = t.info.blocked();
    if oset != 0 {
        t.write_u64(oset, old)?;
    }
    if set != 0 {
        let v = t.read_u64(set)?;
        let new = match how {
            0 => old | v,
            1 => old & !v,
            2 => v,
            _ => return Err(EINVAL),
        };
        t.info.set_blocked(new & !((1 << 8) | (1 << 18))); // never KILL/STOP
    }
    Ok(0)
}

fn sys_sigsuspend(t: &mut Thread, maskp: usize) -> R {
    let mask = t.read_u64(maskp)?;
    let old = t.info.set_blocked(mask & !((1 << 8) | (1 << 18)));
    t.restore_mask = Some(old);
    let info = t.info.clone();
    info.interrupted.wait_until(|| info.killed());
    Err(EINTR)
}

fn sys_pause(t: &mut Thread) -> R {
    let info = t.info.clone();
    info.interrupted.wait_until(|| info.killed());
    Err(EINTR)
}

/// Sleeps until uptime `at`, or a signal.
fn sleep_until(t: &mut Thread, at: u64, rem: usize) -> R {
    let info = t.info.clone();
    if !info.interrupted.wait_until_deadline(|| info.killed(), at) {
        return Ok(0);
    }
    if rem != 0 {
        let left = at.saturating_sub(sbf::time::uptime_us());
        write_timespec(t, rem, left / 1_000_000, left % 1_000_000 * 1000)?;
    }
    Err(EINTR)
}

/// A struct timespec in microseconds, rounded up.
fn read_timespec(t: &mut Thread, p: usize) -> Result<u64, Errno> {
    let (s, ns) = (t.read_u64(p)?, t.read_u64(p + 8)?);
    if s > i64::MAX as u64 || ns >= 1_000_000_000 {
        return Err(EINVAL);
    }
    Ok(s.saturating_mul(1_000_000).saturating_add(ns.div_ceil(1000)))
}

fn sys_nanosleep(t: &mut Thread, req: usize, rem: usize) -> R {
    let us = read_timespec(t, req)?;
    sleep_until(t, sbf::time::uptime_us().saturating_add(us), rem)
}

fn sys_clock_nanosleep(t: &mut Thread, clock: usize, flags: usize, req: usize, rem: usize) -> R {
    let us = read_timespec(t, req)?;
    if flags & 1 != 0 {
        // TIMER_ABSTIME
        return sleep_until(t, if is_wall_clock(clock) { uptime_of(us) } else { us }, 0);
    }
    sleep_until(t, sbf::time::uptime_us().saturating_add(us), rem)
}

/// The wall clock minus the uptime, in microseconds (0 until someone sets
/// the time).
static WALL: SpinLock<u64> = SpinLock::new(0);

fn is_wall_clock(clock: usize) -> bool {
    matches!(clock, 0 | 5 | 8 | 11) // REALTIME, its COARSE and ALARM kinds, TAI
}

fn wall_us() -> u64 {
    sbf::time::uptime_us() + *WALL.lock()
}

/// The uptime at which the wall clock reads `us`.
pub fn uptime_of(us: u64) -> u64 {
    us.saturating_sub(*WALL.lock())
}

/// clock_settime, settimeofday (`per_us`: units of the fraction).
fn set_wall_clock(t: &mut Thread, p: usize, per_us: u64) -> R {
    if p != 0 {
        let (s, frac) = (t.read_u64(p)?, t.read_u64(p + 8)?);
        let us = s.checked_mul(1_000_000).and_then(|v| v.checked_add(frac / per_us)).ok_or(EINVAL)?;
        *WALL.lock() = us.saturating_sub(sbf::time::uptime_us());
    }
    Ok(0)
}

// ---------------------------------------------------------------- system info

fn sys_uname(t: &mut Thread, buf: usize) -> R {
    let mut b = [0u8; 65 * 6];
    for (i, s) in ["Linux", "sunbeam", "6.8.0-sunbeam", "#1 Sunbeam framekernel", abi::UNAME_MACHINE, "(none)"].iter().enumerate() {
        b[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
    }
    t.write_mem(buf, &b).map(|_| 0)
}

fn write_timespec(t: &mut Thread, at: usize, sec: u64, nsec: u64) -> Result<(), Errno> {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&sec.to_le_bytes());
    b[8..].copy_from_slice(&nsec.to_le_bytes());
    t.write_mem(at, &b)
}

fn sys_clock_gettime(t: &mut Thread, clock: usize, ts: usize) -> R {
    let us = if is_wall_clock(clock) { wall_us() } else { sbf::time::uptime_us() };
    write_timespec(t, ts, us / 1_000_000, (us % 1_000_000) * 1000).map(|_| 0)
}

fn sys_gettimeofday(t: &mut Thread, tv: usize) -> R {
    if tv != 0 {
        let us = wall_us();
        write_timespec(t, tv, us / 1_000_000, us % 1_000_000)?;
    }
    Ok(0)
}

fn sys_time(t: &mut Thread, at: usize) -> R {
    let s = wall_us() / 1_000_000;
    if at != 0 {
        t.write_ptr(at, s as usize)?;
    }
    Ok(s as isize)
}

fn sys_times(t: &mut Thread, buf: usize) -> R {
    if buf != 0 {
        t.write_mem(buf, &[0u8; 4 * PTR])?; // struct tms: four clock_t (long)
    }
    Ok((sbf::time::uptime_us() / 10_000) as isize) // clock ticks: 100 a second
}

fn sys_sysinfo(t: &mut Thread, buf: usize) -> R {
    let fs = sbf::mem::frame::stats();
    let page = sbf::mem::frame::FRAME_SIZE as u64;
    // struct sysinfo: uptime, loads[3], totalram, freeram, sharedram,
    // bufferram, totalswap, freeswap (longs), procs (u16), totalhigh,
    // freehigh (longs), mem_unit (u32), padding: 112 bytes on LP64, 64 on ILP32.
    let mut b = [0u8; 112];
    let size = if PTR == 8 { 112 } else { 64 };
    let mut put = |o: usize, v: u64| b[o..o + PTR].copy_from_slice(&(v as usize).to_le_bytes());
    put(0, sbf::time::uptime_us() / 1_000_000);
    put(4 * PTR, fs.managed as u64 * page);
    put(5 * PTR, fs.free as u64 * page);
    b[10 * PTR..10 * PTR + 2].copy_from_slice(&(process::all().len() as u16).to_le_bytes());
    b[13 * PTR..13 * PTR + 4].copy_from_slice(&1u32.to_le_bytes());
    t.write_mem(buf, &b[..size]).map(|_| 0)
}

fn sys_prlimit(t: &mut Thread, res: usize, new: usize, old: usize) -> R {
    let _ = new;
    if old != 0 {
        let (cur, max) = match res {
            3 => (8u64 << 20, u64::MAX), // RLIMIT_STACK
            7 => (MAX_FDS as u64, MAX_FDS as u64), // RLIMIT_NOFILE
            _ => (u64::MAX, u64::MAX),
        };
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&cur.to_le_bytes());
        b[8..].copy_from_slice(&max.to_le_bytes());
        t.write_mem(old, &b)?;
    }
    Ok(0)
}

fn sys_prctl(t: &mut Thread, opt: usize, arg: usize) -> R {
    if opt == 15 {
        // PR_SET_NAME
        let n = t.read_cstr(arg, 16).unwrap_or_default();
        *t.info.name.lock() = n;
    }
    Ok(0)
}

fn sys_getrandom(t: &mut Thread, buf: usize, len: usize) -> R {
    let len = len.min(4096);
    let mut x = sbf::time::uptime_us() ^ 0xA076_1D64_78BD_642F ^ (t.info.pid as u64) << 32;
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    t.write_mem(buf, &out)?;
    Ok(len as isize)
}

/// System calls that may restart after a SA_RESTART handler.
pub fn restartable(nr: usize) -> bool {
    matches!(nr, 0 | 1 | 17 | 18 | 19 | 20 | 40 | 43..=47 | 61 | 73 | 288)
}
