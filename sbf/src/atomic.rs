//! Atomics for the generic core (TRUSTED).
//!
//! On CPUs with compare-and-swap these are `core::sync::atomic`. Some
//! single-core MCUs have only atomic loads and stores (ESP32-C3 is
//! RV32IMC: no "A" extension); there, read-modify-write operations run
//! with interrupts masked, which is atomic on one core (Sunbeam-M M-2).

#[cfg(target_has_atomic = "32")]
pub(crate) use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(not(target_has_atomic = "32"))]
pub(crate) use emulated::{AtomicBool, AtomicU32, Ordering};

#[cfg(not(target_has_atomic = "32"))]
#[allow(dead_code)]
mod emulated {
    pub(crate) use core::sync::atomic::Ordering;
    use core::sync::atomic::{AtomicBool as LsBool, AtomicU32 as LsU32};

    /// Runs `f` with interrupts masked, restoring the previous state. Uses
    /// the arch primitives directly (not IrqGuard) so SpinLock can build on it.
    fn masked<R>(f: impl FnOnce() -> R) -> R {
        let was = crate::arch::cpu::irqs_enabled();
        crate::arch::cpu::disable_irqs();
        let r = f();
        if was {
            // SAFETY: restores the interrupt state that was in effect on entry.
            unsafe { crate::arch::cpu::enable_irqs() };
        }
        r
    }

    pub(crate) struct AtomicBool(LsBool);
    impl AtomicBool {
        pub(crate) const fn new(v: bool) -> Self {
            AtomicBool(LsBool::new(v))
        }
        pub(crate) fn load(&self, o: Ordering) -> bool {
            self.0.load(o)
        }
        pub(crate) fn store(&self, v: bool, o: Ordering) {
            self.0.store(v, o)
        }
        pub(crate) fn swap(&self, v: bool, _o: Ordering) -> bool {
            masked(|| {
                let old = self.0.load(Ordering::Acquire);
                self.0.store(v, Ordering::Release);
                old
            })
        }
        pub(crate) fn compare_exchange(&self, cur: bool, new: bool, _s: Ordering, _f: Ordering) -> Result<bool, bool> {
            masked(|| {
                let old = self.0.load(Ordering::Acquire);
                if old == cur {
                    self.0.store(new, Ordering::Release);
                    Ok(old)
                } else {
                    Err(old)
                }
            })
        }
        pub(crate) fn compare_exchange_weak(&self, cur: bool, new: bool, s: Ordering, f: Ordering) -> Result<bool, bool> {
            self.compare_exchange(cur, new, s, f)
        }
    }

    pub(crate) struct AtomicU32(LsU32);
    impl AtomicU32 {
        pub(crate) const fn new(v: u32) -> Self {
            AtomicU32(LsU32::new(v))
        }
        pub(crate) fn load(&self, o: Ordering) -> u32 {
            self.0.load(o)
        }
        pub(crate) fn store(&self, v: u32, o: Ordering) {
            self.0.store(v, o)
        }
        pub(crate) fn fetch_add(&self, v: u32, _o: Ordering) -> u32 {
            masked(|| {
                let old = self.0.load(Ordering::Acquire);
                self.0.store(old.wrapping_add(v), Ordering::Release);
                old
            })
        }
        pub(crate) fn fetch_sub(&self, v: u32, _o: Ordering) -> u32 {
            masked(|| {
                let old = self.0.load(Ordering::Acquire);
                self.0.store(old.wrapping_sub(v), Ordering::Release);
                old
            })
        }
    }
}
