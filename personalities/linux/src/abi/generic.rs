//! The asm-generic Linux ABI shared by AArch64 and RISC-V: system-call
//! numbering, `struct stat`, restart rule, and the signal-return page.

use super::Out;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::user::UserContext;
use sbf::vm::{Perm, SharedFrames, VmError, VmSpace};
use sunbeam_kernel::vfs::Stat;

const SYSCALL_INSN_LEN: usize = 4;

/// asm-generic number -> internal (x86-64) number.
pub fn normalize(nr: usize, mut a: [usize; 6]) -> Option<(usize, [usize; 6])> {
    let x = match nr {
        17 => 79,   // getcwd
        23 => 32,   // dup
        24 => 292,  // dup3
        25 => 72,   // fcntl
        29 => 16,   // ioctl
        34 => 258,  // mkdirat
        35 => 263,  // unlinkat
        36 => 266,  // symlinkat
        37 => 265,  // linkat
        38 => 264,  // renameat
        43 => 137,  // statfs
        44 => 138,  // fstatfs
        45 => 76,   // truncate
        46 => 77,   // ftruncate
        48 => 269,  // faccessat
        49 => 80,   // chdir
        50 => 81,   // fchdir
        52 => 91,   // fchmod
        53 => 268,  // fchmodat
        54 => 260,  // fchownat
        55 => 93,   // fchown
        56 => 257,  // openat
        57 => 3,    // close
        59 => 293,  // pipe2
        61 => 217,  // getdents64
        62 => 8,    // lseek
        63 => 0,    // read
        64 => 1,    // write
        65 => 19,   // readv
        66 => 20,   // writev
        67 => 17,   // pread64
        68 => 18,   // pwrite64
        71 => 40,   // sendfile
        72 => 270,  // pselect6
        73 => 271,  // ppoll
        78 => 267,  // readlinkat
        79 => 262,  // newfstatat
        80 => 5,    // fstat
        81 => 162,  // sync
        82 => 74,   // fsync
        83 => 75,   // fdatasync
        93 => 60,   // exit
        94 => 231,  // exit_group
        96 => 218,  // set_tid_address
        98 => 202,  // futex
        99 => 273,  // set_robust_list
        101 => 35,  // nanosleep
        113 => 228, // clock_gettime
        114 => 229, // clock_getres
        115 => 230, // clock_nanosleep
        123 => 204, // sched_getaffinity
        124 => 24,  // sched_yield
        129 => 62,  // kill
        130 => 200, // tkill
        131 => 234, // tgkill
        132 => 131, // sigaltstack
        133 => 130, // rt_sigsuspend
        134 => 13,  // rt_sigaction
        135 => 14,  // rt_sigprocmask
        136 => 127, // rt_sigpending
        139 => 15,  // rt_sigreturn
        143 => 114, // setregid
        144 => 106, // setgid
        145 => 113, // setreuid
        146 => 105, // setuid
        147 => 117, // setresuid
        149 => 119, // setresgid
        153 => 100, // times
        154 => 109, // setpgid
        155 => 121, // getpgid
        156 => 124, // getsid
        157 => 112, // setsid
        158 => 115, // getgroups
        159 => 116, // setgroups
        160 => 63,  // uname
        163 => 97,  // getrlimit
        164 => 160, // setrlimit
        165 => 98,  // getrusage
        166 => 95,  // umask
        167 => 157, // prctl
        169 => 96,  // gettimeofday
        172 => 39,  // getpid
        173 => 110, // getppid
        174 => 102, // getuid
        175 => 107, // geteuid
        176 => 104, // getgid
        177 => 108, // getegid
        178 => 186, // gettid
        179 => 99,  // sysinfo
        214 => 12,  // brk
        215 => 11,  // munmap
        216 => 25,  // mremap
        220 => {
            // clone(flags, newsp, ptid, tls, ctid) -> x86 order (.., ctid, tls)
            a.swap(3, 4);
            56
        }
        221 => 59,  // execve
        222 => 9,   // mmap
        226 => 10,  // mprotect
        233 => 28,  // madvise
        260 => 61,  // wait4
        261 => 302, // prlimit64
        276 => 316, // renameat2
        278 => 318, // getrandom
        291 => 332, // statx
        293 => 334, // rseq
        439 => 439, // faccessat2
        _ => return None,
    };
    Some((x, a))
}

/// Re-executes the interrupted system call (SA_RESTART): the first
/// argument register held arg0 before the result overwrote it.
pub fn restart(ctx: &mut UserContext, _native_nr: usize, arg0: usize) {
    ctx.set_return(arg0);
    ctx.set_pc(ctx.pc() - SYSCALL_INSN_LEN);
}

/// asm-generic struct stat (128 bytes).
pub fn stat_bytes(st: &Stat) -> Vec<u8> {
    let mut o = Out::new(128);
    o.u64(0, 1)
        .u64(8, st.ino)
        .u32(16, st.mode)
        .u32(20, st.nlink)
        .u64(32, st.rdev)
        .u64(48, st.size)
        .u32(56, 4096)
        .u64(64, super::blocks(st));
    o.0
}

/// Signal-return trampoline (the role of the vDSO's rt_sigreturn):
/// handlers registered without SA_RESTORER return here. One read-only page
/// shared by every process, mapped just above the stack.
pub const SIGPAGE: usize = crate::mm::STACK_TOP;
static SIGPAGE_FRAMES: SpinLock<Option<Arc<SharedFrames>>> = SpinLock::new(None);

pub fn map_sigpage(space: &mut VmSpace) -> Result<(), VmError> {
    let sf = {
        let mut g = SIGPAGE_FRAMES.lock();
        if g.is_none() {
            let mut code = Vec::new();
            for w in super::TRAMPOLINE {
                code.extend_from_slice(&w.to_le_bytes());
            }
            *g = Some(SharedFrames::from_bytes(&code)?);
        }
        g.as_ref().map(Arc::clone).ok_or(VmError::OutOfMemory)?
    };
    space.map_shared(SIGPAGE, &sf, 0, 1, Perm::RX)
}
