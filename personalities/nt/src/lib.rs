//! The Windows NT personality's foreign-format knowledge (spec 7.3):
//! PE32+ images and the system-service interface between Sunbeam's own
//! `ntdll.dll` and the kernel.
//!
//! The stable boundary is Sunbeam's ntdll (`dlls/ntdll.c`), not Windows'
//! syscall numbers, which change between builds: the numbers here are
//! Sunbeam's and only ntdll uses them. The services themselves are
//! carried out by the process layer the Linux personality also uses
//! (address spaces, threads, files), so NT and Linux objects share one
//! implementation (PERS-2); `personalities/linux/src/nt.rs` dispatches.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod pe;
pub mod service;
