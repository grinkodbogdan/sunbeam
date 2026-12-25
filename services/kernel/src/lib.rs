//! Sunbeam core services (UNTRUSTED, compiler-confined).
//!
//! Safe Rust only: this crate cannot contain `unsafe` (ARCH-1), and it
//! reaches hardware only through SBF capabilities (ARCH-2).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod drivers;
mod sched;
mod shell;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr")))]
pub mod map;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", all(target_arch = "riscv32", target_has_atomic = "ptr")))]
pub mod vfs;

use sbf::{bootchart, kprintln, task};

/// Entry point, called by SBF once the framework is up. `init` starts a
/// personality's first process; it returns false if there is nothing to
/// run (then the kernel shell gets the console).
pub fn main(init: fn() -> bool) -> ! {
    task::set_policy(&sched::POLICY).expect("scheduler policy");
    bootchart::mark("core services");

    // Boot-path drivers (BOOT-1: only console, timer and root storage may
    // block boot). Phase 0 has no root storage yet.
    match drivers::console::init() {
        Ok(name) => kprintln!("[svc] console: {} driver", name),
        Err(e) => kprintln!("[svc] console driver failed: {:?}; staying on early console", e),
    }
    bootchart::mark("boot-path drivers");
    // Device enumeration: configuration space only, no driver binding yet.
    let n = sbf::pci::init();
    if n > 0 {
        kprintln!("[svc] pci: {} functions", n);
        bootchart::mark("pci enumeration");
    }

    if !init() {
        start_shell();
    }
    task::idle()
}

/// Starts the kernel shell on the console.
pub fn start_shell() {
    task::spawn("shell", shell::run).expect("spawn shell");
}
