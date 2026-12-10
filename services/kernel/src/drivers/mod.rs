//! Native drivers: safe Rust, in-kernel, called directly (spec section 6).
//! They see hardware only through OXF capabilities (`platform::Device`).

pub mod console;
mod uart;
