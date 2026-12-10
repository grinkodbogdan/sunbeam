//! Interior-mutable static storage for hardware tables (TRUSTED).

use core::cell::UnsafeCell;

/// A `static`-friendly cell for data the CPU or boot code writes, such as
/// descriptor tables. Every user documents why its access is exclusive.
#[allow(dead_code)] // used by the x86-64 backend's descriptor tables
#[repr(transparent)]
pub(crate) struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: SyncCell hands out only raw pointers; each dereference site is
// itself an `unsafe` block that justifies exclusivity (boot-time, single CPU).
unsafe impl<T> Sync for SyncCell<T> {}

#[allow(dead_code)]
impl<T> SyncCell<T> {
    pub(crate) const fn new(v: T) -> Self {
        SyncCell(UnsafeCell::new(v))
    }

    pub(crate) const fn get(&self) -> *mut T {
        self.0.get()
    }
}
