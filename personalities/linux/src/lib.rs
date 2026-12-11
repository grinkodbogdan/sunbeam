//! Linux personality (UNTRUSTED, compiler-confined; PERS-1).
//!
//! Runs unmodified, statically linked x86-64 and AArch64 Linux programs on top of
//! SBF's `VmSpace` and `user::run`. Each Linux process is one kernel task
//! whose closure owns the address space and register context and loops
//! around `user::run`, dispatching system calls.
//!
//! Phase 1 scope: single-threaded processes; fork/vfork, execve, wait4;
//! files, directories, pipes and the console tty; brk/mmap with demand
//! paging; signals with handlers.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod abi;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod elf;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod fd;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod mm;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod process;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod procfs;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod signal;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod syscall;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod tty;

/// Unpacks the initramfs and starts /init (or /bin/sh) on the console.
/// Returns false when there is no initramfs (the kernel shell runs instead).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
pub fn start() -> bool {
    use alloc::string::{String, ToString};
    use alloc::vec;
    use sbf::{bootchart, kprintln, platform};
    use sunbeam_kernel::vfs;

    let Some(initrd) = platform::take_initrd() else { return false };
    let t = sbf::time::Instant::now();
    let unpacked = vfs::cpio::unpack(initrd.bytes());
    let size = initrd.len();
    initrd.release();
    match unpacked {
        Ok((files, bytes)) => kprintln!(
            "[linux] initramfs: {} entries, {} KiB unpacked in {} ms ({} KiB archive freed)",
            files,
            bytes / 1024,
            t.elapsed_us() / 1000,
            size / 1024
        ),
        Err(e) => {
            kprintln!("[linux] initramfs is not a valid cpio archive (errno {})", e);
            return false;
        }
    }
    if vfs::populate_dev().is_err() {
        return false;
    }
    procfs::mount();
    bootchart::mark("initramfs");
    tty::start();

    let mut init = String::from("/init");
    platform::with_cmdline(|c| {
        if let Some(v) = c.split_whitespace().find_map(|w| w.strip_prefix("init=")) {
            init = v.to_string();
        }
    });
    if vfs::lookup(&init, true).is_err() {
        init = "/bin/sh".to_string();
    }
    let env = vec![
        "HOME=/".to_string(),
        "PATH=/bin:/sbin:/usr/bin:/usr/sbin".to_string(),
        "TERM=vt100".to_string(),
        "PS1=sunbeam:\\w# ".to_string(),
    ];
    match process::spawn_init(&init, vec![init.clone()], env) {
        Ok(pid) => {
            kprintln!("[linux] started {} as pid {}", init, pid);
            true
        }
        Err(e) => {
            kprintln!("[linux] cannot start {} (errno {})", init, e);
            false
        }
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
pub fn start() -> bool {
    false
}
