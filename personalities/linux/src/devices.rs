#![cfg_attr(target_pointer_width = "32", allow(dead_code))]
//! Character devices the personality implements (/dev/vfio/...).

use crate::fd::Special;
use alloc::sync::Arc;
use sunbeam_kernel::vfs::errno::*;

/// /dev/vfio/vfio is misc 10:196, as on Linux; groups use their own major.
pub const MISC_MAJOR: u16 = 10;
pub const VFIO_MINOR: u16 = 196;
pub const VFIO_GROUP_MAJOR: u16 = 243;

pub fn open(major: u16, minor: u16) -> Result<Arc<dyn Special>, Errno> {
    match (major, minor) {
        #[cfg(target_pointer_width = "64")]
        (MISC_MAJOR, VFIO_MINOR) => Ok(crate::vfio::open_container()),
        #[cfg(target_pointer_width = "64")]
        (VFIO_GROUP_MAJOR, g) => crate::vfio::open_group(g as usize),
        _ => Err(ENXIO),
    }
}

/// Creates the device nodes (after the initramfs and /dev exist).
pub fn populate() {
    #[cfg(target_pointer_width = "64")]
    crate::vfio::populate();
}
