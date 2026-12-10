//! Build profiles.
//!
//! * **Oxide** (full): MMU-class CPUs - PCs (x86-64), phones (AArch64),
//!   RISC-V RV64. The whole spec applies.
//! * **Oxide-M** (micro): MCUs without an MMU - Cortex-M, RISC-V RV32.
//!   Same OXF API and the same safe-Rust services, smaller granules; no
//!   personalities and no foreign drivers (see docs/oxide-m.md).

pub const MICRO: bool = cfg!(any(target_arch = "arm", target_arch = "riscv32"));

pub const NAME: &str = if MICRO { "Oxide-M" } else { "Oxide" };

/// Allocation granule of the frame allocator.
pub const FRAME_SIZE: usize = if MICRO { 1024 } else { 4096 };

/// Kernel task stack size.
pub const TASK_STACK: usize = if MICRO { 4 * 1024 } else { 16 * 1024 };

/// Heap growth step.
pub const HEAP_STEP: usize = if MICRO { 4 * 1024 } else { 64 * 1024 };
