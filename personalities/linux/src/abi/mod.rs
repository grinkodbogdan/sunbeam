//! Architecture-specific Linux ABI: system-call numbering, structure
//! layouts, signal frames. AArch64 and RISC-V share the asm-generic
//! numbering (`generic`). Everything else in the personality is shared.
//!
//! Internally, system calls are identified by their x86-64 numbers;
//! other architectures translate theirs in `normalize`.

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;

#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
mod generic;

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use aarch64::*;

#[cfg(target_arch = "riscv64")]
mod riscv64;
#[cfg(target_arch = "riscv64")]
pub use riscv64::*;

use alloc::vec::Vec;
use sunbeam_kernel::vfs::Stat;

/// Little-endian field writer for building ABI structures.
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn new(size: usize) -> Out {
        Out(alloc::vec![0u8; size])
    }
    pub fn u32(&mut self, off: usize, v: u32) -> &mut Self {
        self.0[off..off + 4].copy_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, off: usize, v: u64) -> &mut Self {
        self.0[off..off + 8].copy_from_slice(&v.to_le_bytes());
        self
    }
}

pub fn get_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap_or([0; 8]))
}

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub fn get_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap_or([0; 4]))
}

pub fn blocks(st: &Stat) -> u64 {
    st.size.div_ceil(512)
}
