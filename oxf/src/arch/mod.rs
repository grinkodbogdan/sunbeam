//! Arch backend selection. Only one backend is compiled into an image.

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub(crate) use x86_64::*;

#[cfg(not(target_arch = "x86_64"))]
compile_error!("phase 0 implements the x86-64 backend only (RISC-V and AArch64 follow in phase 2)");
