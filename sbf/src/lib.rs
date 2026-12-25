//! # SBF — the Sunbeam Framework (TRUSTED)
//!
//! SBF is the only kernel code allowed to use `unsafe` (ARCH-1). It turns
//! hardware operations into safe Rust APIs whose misuse is a compile error
//! or a checked panic rather than memory corruption (FW-1).
//!
//! Layout:
//! * generic core: every `pub` module here. Architecture-neutral (FW-3).
//! * `arch`: one backend per ISA, private to SBF (contract in arch/mod.rs).
//!
//! Every `unsafe` block carries a `SAFETY:` comment (FW-2), checked by
//! `tools/check_tcb.py`. See TCB.md for the register.

#![no_std]
// Xtensa assembly (global_asm! included) is still unstable in rustc; the
// build sets RUSTC_BOOTSTRAP for -Zbuild-std anyway.
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub(crate) mod arch;
mod atomic;
mod cell;
mod entry;
#[cfg(all(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "aarch64"), not(feature = "esp32c3")))]
mod fdt;
pub mod fbcon;
mod font;
mod panic;
pub(crate) mod trap;

#[cfg(target_arch = "x86_64")]
pub mod acpi;
pub mod bootchart;
pub mod console;
pub mod debug;
/// Device windows and DMA memory for driver hosts (reference-counted: not
/// on cores without atomics).
#[cfg(target_has_atomic = "ptr")]
pub mod hw;
pub mod io;
pub mod irq;
pub mod mem;
pub mod pci;
pub mod platform;
pub mod power;
pub mod profile;
pub mod sync;
pub mod task;
pub mod time;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64",
          all(target_arch = "riscv32", target_has_atomic = "ptr")))]
pub mod user;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
pub mod vm;
/// Sunbeam-M: user memory without an MMU (regions at physical addresses).
/// Needs atomics (reference-counted regions): not on the ESP32-C3's RV32IMC.
#[cfg(all(target_arch = "riscv32", target_has_atomic = "ptr"))]
#[path = "vm_nommu.rs"]
pub mod vm;
