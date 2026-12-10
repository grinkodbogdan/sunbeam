//! sunbeam-boot: the link crate (TRUSTED, part of the TCB).
//!
//! Joins SBF, the core services and the personalities into one image. Its
//! only job is to give SBF a known symbol to jump to; it contains no logic.

#![no_std]
#![no_main]

use sbf as _;

// SAFETY: SBF's entry code declares `sunbeam_kernel_main` with exactly this
// signature and calls it once, after framework init.
#[unsafe(no_mangle)]
pub extern "Rust" fn sunbeam_kernel_main() -> ! {
    sunbeam_kernel::main(sunbeam_linux::start)
}
