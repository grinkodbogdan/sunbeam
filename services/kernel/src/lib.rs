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

use sbf::{bootchart, kprintln, task};

/// Entry point, called by SBF once the framework is up.
pub fn main() -> ! {
    task::set_policy(&sched::ROUND_ROBIN).expect("scheduler policy");
    bootchart::mark("core services");

    // Boot-path drivers (BOOT-1: only console, timer and root storage may
    // block boot). Phase 0 has no root storage yet.
    match drivers::console::init() {
        Ok(name) => kprintln!("[svc] console: {} driver", name),
        Err(e) => kprintln!("[svc] console driver failed: {:?}; staying on early console", e),
    }
    bootchart::mark("boot-path drivers");

    task::spawn("shell", shell::run).expect("spawn shell");
    task::idle()
}
