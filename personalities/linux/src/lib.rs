//! Linux personality (UNTRUSTED, compiler-confined; PERS-1).
//!
//! Runs unmodified, statically linked Linux programs on top of SBF's
//! `VmSpace` and `user::run`: x86-64, AArch64 and RISC-V RV64 with an MMU,
//! and RISC-V RV32 on Sunbeam-M without one (the micro personality).
//!
//! `target_pointer_width = "32"` selects the micro (no-MMU) variant: every
//! Sunbeam-M target is 32-bit without an MMU, every MMU target 64-bit.
//! Without an MMU, processes live in kernel-chosen regions at physical
//! addresses, programs must be position-independent (static-PIE ELF32),
//! there is vfork but no fork, and mmap hands out whole regions. Each Linux process is one kernel task
//! whose closure owns the address space and register context and loops
//! around `user::run`, dispatching system calls.
//!
//! Phase 1 scope: single-threaded processes; fork/vfork, execve, wait4;
//! files, directories, pipes and the console tty; brk/mmap with demand
//! paging; signals with handlers.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod abi;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod devices;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod elf;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod eventfd;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod fd;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod futex;
#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")), target_pointer_width = "64"))]
mod mm;
#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")), target_pointer_width = "32"))]
#[path = "mm_nommu.rs"]
mod mm;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod process;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod procfs;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod signal;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod syscall;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod sysfs;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
mod tty;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod vfio;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod binder;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod hwdev;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod epoll;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod sock;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod timers;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod more;
#[cfg(target_arch = "x86_64")]
mod nt;
#[cfg(target_arch = "aarch64")]
mod fbdev;

/// Unpacks the initramfs and starts /init (or /bin/sh) on the console.
/// Returns false when there is no initramfs (the kernel shell runs instead).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro")))]
pub fn start() -> bool {
    use alloc::string::{String, ToString};
    use alloc::vec;
    use sbf::{bootchart, kprintln, platform};
    use sunbeam_kernel::vfs;

    let Some(initrd) = platform::take_initrd() else { return false };
    let t = sbf::time::Instant::now();
    let size = initrd.len();
    // The archive's frames are handed back as unpacking passes them.
    struct Archive(platform::Initrd);
    impl vfs::cpio::Source for Archive {
        fn from(&self, off: usize) -> Option<&[u8]> {
            self.0.bytes_from(off)
        }
        fn consumed(&mut self, off: usize) {
            self.0.release_below(off);
        }
    }
    let mut archive = Archive(initrd);
    let unpacked = vfs::cpio::unpack(&mut archive);
    archive.0.release();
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
    devices::populate();
    procfs::mount();
    sysfs::mount();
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

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr", feature = "micro"))))]
pub fn start() -> bool {
    false
}
