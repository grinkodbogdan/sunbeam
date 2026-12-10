//! oxide-boot: the link crate (TRUSTED, part of the TCB).
//!
//! Joins OXF and the core services into one image. Its only job is to give
//! OXF a known symbol to jump to; it contains no logic.

#![no_std]
#![no_main]

use oxf as _;

// SAFETY: OXF's entry code declares `oxide_kernel_main` with exactly this
// signature and calls it once, after framework init.
#[unsafe(no_mangle)]
pub extern "Rust" fn oxide_kernel_main() -> ! {
    oxide_kernel::main()
}
