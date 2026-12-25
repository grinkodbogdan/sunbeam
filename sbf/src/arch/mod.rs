//! Arch backend selection and the contract every backend implements.
//!
//! The generic core calls only the items below. Anything else a backend
//! defines stays private to it (FW-3).
//!
//! ```text
//! NAME: &str, MAX_PHYS: u64          identity-mapped physical limit
//! cpu::{irqs_enabled, disable_irqs, enable_irqs (unsafe), wait_for_interrupt,
//!       halt_forever, cycles, breakpoint, name}
//! console::{early_write, panic_write, retire_early}
//! intc::{claimable, enable, disable}  interrupt controller, by platform IRQ number
//! timer::init(tick_hz) -> cycle_hz    start the timer, return the counter rate
//! timer::arm(us)                      64-bit: the one next timer interrupt
//! power::{shutdown, reset, panic_exit}
//! init_cpu()                          vectors / descriptor tables / interrupt controller
//! init_task_stack(top, arg) -> sp     (unsafe) first frame of a new task
//! switch(save, load)                  (unsafe) cooperative context switch
//! request_switch()                    preempt at the end of an interrupt
//! ```
//! Entry: each backend's boot code builds a `platform::BootData` and calls
//! `crate::entry::start`.

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub(crate) use x86_64::*;

#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
mod riscv;
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
pub(crate) use riscv::*;

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub(crate) use aarch64::*;

#[cfg(target_arch = "arm")]
mod cortex_m;
#[cfg(target_arch = "arm")]
pub(crate) use cortex_m::*;

#[cfg(target_arch = "xtensa")]
mod xtensa;
#[cfg(target_arch = "xtensa")]
pub(crate) use xtensa::*;

/// ESP-IDF app descriptor and SYSTIMER, shared by ESP32-C3 and ESP32-S3.
#[cfg(any(feature = "esp32c3", target_arch = "xtensa"))]
mod esp_common;
