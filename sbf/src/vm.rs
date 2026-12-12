//! User address spaces (VmSpace).
//!
//! Soundness obligations (spec 3.1): kernel memory is never mapped into
//! user space (only the lower half is ever edited, always with the user
//! bit), and a user mapping never aliases a frame the space does not own
//! or hold a shared reference to. Every mapped page is either an owned
//! `Segment` or a slot in a reference-counted, immutable `SharedFrames`;
//! frames are freed only after their last mapping is gone.
//!
//! Kernel code never dereferences user addresses: `read`/`write` look up
//! the page in this structure and copy through the direct map, so a bad
//! user pointer is an error value, never a kernel fault.

use crate::arch::paging;
use crate::mem::frame::{self, Purpose, Segment};
use crate::mem::phys_to_virt;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub const PAGE_SIZE: usize = paging::PAGE;
/// First address above user space.
pub const USER_TOP: usize = paging::USER_TOP;
/// Whether user address spaces are translated (see vm_nommu.rs otherwise).
pub const MMU: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perm {
    pub write: bool,
    pub exec: bool,
}

impl Perm {
    pub const R: Perm = Perm { write: false, exec: false };
    pub const RW: Perm = Perm { write: true, exec: false };
    pub const RX: Perm = Perm { write: false, exec: true };
    pub const RWX: Perm = Perm { write: true, exec: true };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmError {
    OutOfMemory,
    AlreadyMapped,
    NotMapped,
    PermissionDenied,
    BadAddress,
}

/// Immutable file contents held in page frames, shareable read-only
/// between address spaces (program text, read-only data) and readable by
/// the kernel (the RAM file system keeps file data this way).
pub struct SharedFrames {
    frames: Vec<Segment>,
    len: usize,
}

impl SharedFrames {
    pub fn from_bytes(data: &[u8]) -> Result<Arc<SharedFrames>, VmError> {
        let mut frames = Vec::new();
        frames.try_reserve_exact(data.len().div_ceil(PAGE_SIZE)).map_err(|_| VmError::OutOfMemory)?;
        for chunk in data.chunks(PAGE_SIZE) {
            let seg = frame::alloc_segment(1, Purpose::Other).ok_or(VmError::OutOfMemory)?;
            // SAFETY: the frame is freshly allocated, owned by us and mapped
            // in the direct map; chunk.len() <= PAGE_SIZE.
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), seg.kaddr() as *mut u8, chunk.len()) };
            frames.push(seg);
        }
        Ok(Arc::new(SharedFrames { frames, len: data.len() }))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn pages(&self) -> usize {
        self.frames.len()
    }

    /// Copies bytes from `offset`; returns how many were copied.
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        if offset >= self.len {
            return 0;
        }
        let n = buf.len().min(self.len - offset);
        let mut done = 0;
        while done < n {
            let pos = offset + done;
            let (page, off) = (pos / PAGE_SIZE, pos % PAGE_SIZE);
            let k = (PAGE_SIZE - off).min(n - done);
            // SAFETY: frames are owned by self and immutable after creation;
            // off + k <= PAGE_SIZE.
            unsafe {
                core::ptr::copy_nonoverlapping((self.frames[page].kaddr() + off) as *const u8, buf[done..].as_mut_ptr(), k)
            };
            done += k;
        }
        n
    }
}

enum Backing {
    Owned(Segment),
    Shared(Arc<SharedFrames>, usize),
    /// A page of a device's register window; the claim lives as long as
    /// any mapping of it.
    Device(DeviceOwner, usize),
}

/// Page-table flags for a page: device registers uncached and ordered, DMA
/// memory cached or uncached as allocated, everything else normal memory.
fn page_flags(b: &Backing, perm: Perm) -> u64 {
    let f = paging::leaf_flags(perm.write, perm.exec);
    match b {
        Backing::Device(DeviceOwner::Dma(_, true), _) => paging::uncached_flags(f),
        Backing::Device(DeviceOwner::Dma(_, false), _) => f,
        Backing::Device(DeviceOwner::Mmio(m), _) if m.is_nomap() => paging::uncached_flags(paging::leaf_flags(perm.write, false)),
        #[cfg(target_arch = "aarch64")]
        Backing::Device(DeviceOwner::Fb(_), _) => paging::uncached_flags(f),
        Backing::Device(..) => paging::device_flags(paging::leaf_flags(perm.write, false)),
        _ => f,
    }
}

#[cfg(target_arch = "aarch64")]
fn is_fb(b: &Backing) -> bool {
    matches!(b, Backing::Device(DeviceOwner::Fb(_), _))
}
#[cfg(not(target_arch = "aarch64"))]
fn is_fb(_: &Backing) -> bool {
    false
}

/// What keeps a device window claimed while it is mapped.
#[derive(Clone)]
enum DeviceOwner {
    Pci(#[allow(dead_code)] Arc<crate::pci::PciClaim>),
    Mmio(#[allow(dead_code)] Arc<crate::hw::MmioClaim>),
    /// A driver host's DMA memory: RAM, mapped cached or uncached.
    Dma(#[allow(dead_code)] Arc<crate::hw::DmaBuf>, bool),
    /// The screen: normal memory, uncached (the display reads RAM).
    #[cfg(target_arch = "aarch64")]
    Fb(#[allow(dead_code)] Arc<crate::fbcon::Screen>),
}

struct Page {
    backing: Backing,
    perm: Perm,
}

impl Page {
    fn phys(&self) -> usize {
        match &self.backing {
            Backing::Owned(s) => s.start(),
            Backing::Shared(sf, i) => sf.frames[*i].start(),
            Backing::Device(_, pa) => *pa,
        }
    }
}

/// An address space shared by the threads of a process. Every thread holds
/// a reference, so the space and its frames live while any thread can run
/// in it; changes are made under the lock.
pub type SharedSpace = Arc<crate::sync::SpinLock<VmSpace>>;

/// Wraps a new space for sharing.
pub fn share(space: VmSpace) -> SharedSpace {
    Arc::new(crate::sync::SpinLock::new(space))
}

pub struct VmSpace {
    root: Segment,
    tables: Vec<Segment>,
    pages: BTreeMap<usize, Page>,
}

fn check_range(va: usize, len: usize) -> Result<(), VmError> {
    if va % PAGE_SIZE != 0 || va.checked_add(len).is_none_or(|e| e > USER_TOP) {
        return Err(VmError::BadAddress);
    }
    Ok(())
}

impl VmSpace {
    pub fn new() -> Result<VmSpace, VmError> {
        let root = frame::alloc_segment(1, Purpose::Other).ok_or(VmError::OutOfMemory)?;
        // SAFETY: root is a fresh zeroed page owned by this VmSpace.
        unsafe { paging::init_root(root.start()) };
        Ok(VmSpace { root, tables: Vec::new(), pages: BTreeMap::new() })
    }

    pub(crate) fn root_phys(&self) -> usize {
        self.root.start()
    }

    fn install(&mut self, va: usize, page: Page) -> Result<(), VmError> {
        let tables = &mut self.tables;
        let mut alloc = || {
            let s = frame::alloc_segment(1, Purpose::Other)?;
            let pa = s.start();
            tables.push(s);
            Some(pa)
        };
        let flags = page_flags(&page.backing, page.perm);
        // SAFETY: the root and every table come from this VmSpace and live as
        // long as it; the frame is owned by `page` (or a device window its
        // claim keeps reserved), which we store below.
        if !unsafe { paging::map(self.root.start(), va, page.phys(), flags, &mut alloc) } {
            return Err(VmError::OutOfMemory);
        }
        self.pages.insert(va, page);
        Ok(())
    }

    /// Maps fresh zeroed pages over `[va, va + len)` (page-aligned).
    pub fn map_zeroed(&mut self, va: usize, len: usize, perm: Perm) -> Result<(), VmError> {
        check_range(va, len)?;
        for p in (va..va + len).step_by(PAGE_SIZE) {
            if self.pages.contains_key(&p) {
                return Err(VmError::AlreadyMapped);
            }
        }
        for p in (va..va + len).step_by(PAGE_SIZE) {
            let seg = frame::alloc_segment(1, Purpose::Other).ok_or(VmError::OutOfMemory)?;
            self.install(p, Page { backing: Backing::Owned(seg), perm })?;
        }
        Ok(())
    }

    /// Maps `count` pages of `sf`, starting at page `first`, read-only.
    pub fn map_shared(&mut self, va: usize, sf: &Arc<SharedFrames>, first: usize, count: usize, perm: Perm) -> Result<(), VmError> {
        check_range(va, count * PAGE_SIZE)?;
        if perm.write {
            return Err(VmError::PermissionDenied);
        }
        if first + count > sf.pages() {
            return Err(VmError::BadAddress);
        }
        for i in 0..count {
            if self.pages.contains_key(&(va + i * PAGE_SIZE)) {
                return Err(VmError::AlreadyMapped);
            }
        }
        for i in 0..count {
            self.install(va + i * PAGE_SIZE, Page { backing: Backing::Shared(sf.clone(), first + i), perm })?;
        }
        Ok(())
    }

    /// Maps `len` bytes of memory BAR `bar` of a claimed PCI function,
    /// from `offset`, at `va` (all page-aligned). Never executable.
    pub fn map_device(&mut self, va: usize, claim: &Arc<crate::pci::PciClaim>, bar: usize, offset: usize, len: usize, write: bool) -> Result<(), VmError> {
        check_range(va, len)?;
        let pa = claim.bar_window(bar, offset, len).ok_or(VmError::BadAddress)?;
        if pa % PAGE_SIZE as u64 != 0 || len % PAGE_SIZE != 0 {
            return Err(VmError::BadAddress);
        }
        for p in (va..va + len).step_by(PAGE_SIZE) {
            if self.pages.contains_key(&p) {
                return Err(VmError::AlreadyMapped);
            }
        }
        let perm = Perm { write, exec: false };
        for (i, p) in (va..va + len).step_by(PAGE_SIZE).enumerate() {
            self.install(p, Page { backing: Backing::Device(DeviceOwner::Pci(claim.clone()), pa as usize + i * PAGE_SIZE), perm })?;
        }
        Ok(())
    }

    /// Maps `len` bytes of a DMA buffer from `offset` at `va`.
    pub fn map_dma(&mut self, va: usize, buf: &Arc<crate::hw::DmaBuf>, offset: usize, len: usize, write: bool, uncached: bool) -> Result<(), VmError> {
        check_range(va, len)?;
        if offset % PAGE_SIZE != 0 || len % PAGE_SIZE != 0 || offset + len > buf.len() {
            return Err(VmError::BadAddress);
        }
        if (va..va + len).step_by(PAGE_SIZE).any(|p| self.pages.contains_key(&p)) {
            return Err(VmError::AlreadyMapped);
        }
        let uncached = uncached || buf.uncached();
        #[cfg(target_arch = "aarch64")]
        if uncached && !buf.uncached() {
            crate::arch::cpu::flush_dcache(phys_to_virt(buf.phys() as usize + offset), len);
        }
        let perm = Perm { write, exec: false };
        for (i, p) in (va..va + len).step_by(PAGE_SIZE).enumerate() {
            let pa = buf.phys() as usize + offset + i * PAGE_SIZE;
            self.install(p, Page { backing: Backing::Device(DeviceOwner::Dma(buf.clone(), uncached), pa), perm })?;
        }
        Ok(())
    }

    /// Maps `len` bytes of the screen from `offset` at `va`.
    #[cfg(target_arch = "aarch64")]
    pub fn map_fb(&mut self, va: usize, s: &Arc<crate::fbcon::Screen>, offset: usize, len: usize, write: bool) -> Result<(), VmError> {
        check_range(va, len)?;
        let size = (s.desc.size as usize).next_multiple_of(PAGE_SIZE);
        if offset % PAGE_SIZE != 0 || len % PAGE_SIZE != 0 || offset + len > size {
            return Err(VmError::BadAddress);
        }
        if (va..va + len).step_by(PAGE_SIZE).any(|p| self.pages.contains_key(&p)) {
            return Err(VmError::AlreadyMapped);
        }
        let perm = Perm { write, exec: false };
        for (i, p) in (va..va + len).step_by(PAGE_SIZE).enumerate() {
            let pa = s.desc.base as usize + offset + i * PAGE_SIZE;
            self.install(p, Page { backing: Backing::Device(DeviceOwner::Fb(s.clone()), pa), perm })?;
        }
        Ok(())
    }

    /// Maps `len` bytes of a claimed register window from `offset` at `va`
    /// (device memory: uncached, never copied on fork).
    pub fn map_mmio(&mut self, va: usize, claim: &Arc<crate::hw::MmioClaim>, offset: usize, len: usize, write: bool) -> Result<(), VmError> {
        check_range(va, len)?;
        let pa = claim.window(offset, len).ok_or(VmError::BadAddress)?;
        if pa % PAGE_SIZE as u64 != 0 || len % PAGE_SIZE != 0 {
            return Err(VmError::BadAddress);
        }
        if (va..va + len).step_by(PAGE_SIZE).any(|p| self.pages.contains_key(&p)) {
            return Err(VmError::AlreadyMapped);
        }
        let perm = Perm { write, exec: false };
        for (i, p) in (va..va + len).step_by(PAGE_SIZE).enumerate() {
            self.install(p, Page { backing: Backing::Device(DeviceOwner::Mmio(claim.clone()), pa as usize + i * PAGE_SIZE), perm })?;
        }
        Ok(())
    }

    pub fn unmap(&mut self, va: usize, len: usize) {
        if check_range(va, len).is_err() {
            return;
        }
        let keys: Vec<usize> = self.pages.range(va..va + len).map(|(k, _)| *k).collect();
        for k in keys {
            // SAFETY: k is mapped in this space; the frame is dropped only
            // after its page-table entry is cleared and flushed.
            unsafe { paging::unmap(self.root.start(), k) };
            self.pages.remove(&k);
        }
    }

    /// Changes permissions of mapped pages. Making a shared page writable
    /// gives this space a private copy first.
    pub fn protect(&mut self, va: usize, len: usize, perm: Perm) -> Result<(), VmError> {
        check_range(va, len)?;
        let keys: Vec<usize> = self.pages.range(va..va + len).map(|(k, _)| *k).collect();
        for k in keys {
            if matches!(self.pages[&k].backing, Backing::Device(..)) {
                if perm.exec {
                    return Err(VmError::PermissionDenied);
                }
                let p = self.pages.get_mut(&k).ok_or(VmError::NotMapped)?;
                p.perm = perm;
                let flags = page_flags(&p.backing, perm);
                // SAFETY: k is mapped in this space.
                unsafe { paging::set_flags(self.root.start(), k, flags) };
                continue;
            }
            let shared = matches!(self.pages[&k].backing, Backing::Shared(..));
            if perm.write && shared {
                let seg = frame::alloc_segment(1, Purpose::Other).ok_or(VmError::OutOfMemory)?;
                // SAFETY: copying one page between two frames we hold.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        phys_to_virt(self.pages[&k].phys()) as *const u8,
                        seg.kaddr() as *mut u8,
                        PAGE_SIZE,
                    )
                };
                // SAFETY: replace the entry before dropping the shared ref.
                unsafe { paging::unmap(self.root.start(), k) };
                self.pages.remove(&k);
                self.install(k, Page { backing: Backing::Owned(seg), perm })?;
            } else if let Some(p) = self.pages.get_mut(&k) {
                p.perm = perm;
                // SAFETY: k is mapped in this space.
                unsafe { paging::set_flags(self.root.start(), k, paging::leaf_flags(perm.write, perm.exec)) };
            }
        }
        Ok(())
    }

    pub fn perm_at(&self, va: usize) -> Option<Perm> {
        self.pages.get(&(va & !(PAGE_SIZE - 1))).map(|p| p.perm)
    }

    /// Copies from user memory (the page must be mapped).
    pub fn read(&self, va: usize, buf: &mut [u8]) -> Result<(), VmError> {
        let mut done = 0;
        while done < buf.len() {
            let a = va.checked_add(done).ok_or(VmError::BadAddress)?;
            let (page, off) = (a & !(PAGE_SIZE - 1), a % PAGE_SIZE);
            let p = self.pages.get(&page).ok_or(VmError::NotMapped)?;
            if matches!(p.backing, Backing::Device(DeviceOwner::Pci(_) | DeviceOwner::Mmio(_), _)) || is_fb(&p.backing) {
                return Err(VmError::PermissionDenied); // registers are not buffers
            }
            let k = (PAGE_SIZE - off).min(buf.len() - done);
            // SAFETY: the frame belongs to this space (owned or shared ref);
            // off + k <= PAGE_SIZE.
            unsafe { core::ptr::copy_nonoverlapping((phys_to_virt(p.phys()) + off) as *const u8, buf[done..].as_mut_ptr(), k) };
            done += k;
        }
        Ok(())
    }

    /// Copies into user memory (the pages must be mapped writable).
    pub fn write(&mut self, va: usize, data: &[u8]) -> Result<(), VmError> {
        let mut done = 0;
        while done < data.len() {
            let a = va.checked_add(done).ok_or(VmError::BadAddress)?;
            let (page, off) = (a & !(PAGE_SIZE - 1), a % PAGE_SIZE);
            let p = self.pages.get(&page).ok_or(VmError::NotMapped)?;
            let Backing::Owned(seg) = &p.backing else { return Err(VmError::PermissionDenied) };
            if !p.perm.write {
                return Err(VmError::PermissionDenied);
            }
            let k = (PAGE_SIZE - off).min(data.len() - done);
            // SAFETY: an owned, writable frame of this space; off + k <= PAGE_SIZE.
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), (seg.kaddr() + off) as *mut u8, k) };
            done += k;
        }
        Ok(())
    }

    /// Copies into user memory that the process itself may only read
    /// (a receive area the kernel fills, as Binder's). The pages must be
    /// this space's own (not shared, not device registers).
    pub fn write_kernel(&mut self, va: usize, data: &[u8]) -> Result<(), VmError> {
        let mut done = 0;
        while done < data.len() {
            let a = va.checked_add(done).ok_or(VmError::BadAddress)?;
            let (page, off) = (a & !(PAGE_SIZE - 1), a % PAGE_SIZE);
            let p = self.pages.get(&page).ok_or(VmError::NotMapped)?;
            let Backing::Owned(seg) = &p.backing else { return Err(VmError::PermissionDenied) };
            let k = (PAGE_SIZE - off).min(data.len() - done);
            // SAFETY: an owned frame of this space; off + k <= PAGE_SIZE.
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), (seg.kaddr() + off) as *mut u8, k) };
            done += k;
        }
        Ok(())
    }

    /// A copy for fork(): private pages are copied, shared pages shared.
    pub fn fork(&self) -> Result<VmSpace, VmError> {
        let mut child = VmSpace::new()?;
        for (&va, p) in &self.pages {
            let backing = match &p.backing {
                Backing::Owned(s) => {
                    let n = frame::alloc_segment(1, Purpose::Other).ok_or(VmError::OutOfMemory)?;
                    // SAFETY: copying one page between frames we hold.
                    unsafe { core::ptr::copy_nonoverlapping(s.kaddr() as *const u8, n.kaddr() as *mut u8, PAGE_SIZE) };
                    Backing::Owned(n)
                }
                Backing::Shared(sf, i) => Backing::Shared(sf.clone(), *i),
                Backing::Device(c, pa) => Backing::Device(c.clone(), *pa),
            };
            child.install(va, Page { backing, perm: p.perm })?;
        }
        Ok(child)
    }

    /// (private pages, shared pages)
    pub fn resident(&self) -> (usize, usize) {
        let own = self.pages.values().filter(|p| matches!(p.backing, Backing::Owned(_))).count();
        let shared = self.pages.values().filter(|p| matches!(p.backing, Backing::Shared(..))).count();
        (own, shared)
    }
}

impl Drop for VmSpace {
    fn drop(&mut self) {
        // Never free a root the CPU is still using.
        paging::deactivate(self.root.start());
    }
}
