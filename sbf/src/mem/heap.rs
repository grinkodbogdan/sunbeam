//! Kernel heap: an address-ordered, coalescing first-fit free list.
//!
//! The heap starts empty and grows in HEAP_STEP (64 KiB, or 4 KiB on
//! Sunbeam-M) steps by taking frames from
//! the frame allocator, so a small machine only pays for what it uses.
//! All blocks are 16-byte aligned and multiples of 16 bytes, so splitting
//! never leaves fragments too small to hold a free-list node.

use super::frame::{self, Purpose, FRAME_SIZE};
use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;

const MIN_BLOCK: usize = 16;
const GROW_FRAMES: usize = crate::profile::HEAP_STEP / FRAME_SIZE;

#[repr(C)]
struct Node {
    size: usize,
    next: usize,
}

struct Heap {
    head: usize,
    total: usize,
    used: usize,
    peak: usize,
    regions: usize,
}

static HEAP: SpinLock<Heap> = SpinLock::new(Heap { head: 0, total: 0, used: 0, peak: 0, regions: 0 });

#[derive(Clone, Copy, Debug, Default)]
pub struct HeapStats {
    pub total: usize,
    pub used: usize,
    pub peak: usize,
    pub regions: usize,
    pub free_blocks: usize,
}

const fn round_up(x: usize, a: usize) -> usize {
    (x + a - 1) & !(a - 1)
}

impl Heap {
    /// Inserts a free block, merging with neighbours.
    ///
    /// # Safety
    /// `[addr, addr+size)` must be unused memory owned by the heap, 16-byte
    /// aligned, size a non-zero multiple of 16, disjoint from all blocks.
    unsafe fn insert(&mut self, addr: usize, size: usize) {
        let mut prev = 0usize;
        let mut cur = self.head;
        while cur != 0 && cur < addr {
            prev = cur;
            // SAFETY: cur is a node in the free list, which only holds valid nodes.
            cur = unsafe { (*(cur as *const Node)).next };
        }
        let mut size = size;
        let mut next = cur;
        if cur != 0 && addr + size == cur {
            // SAFETY: cur is a valid free node adjacent to the new block.
            let n = unsafe { (cur as *const Node).read() };
            size += n.size;
            next = n.next;
        }
        if prev != 0 {
            // SAFETY: prev is a valid free node, not overlapping the new block.
            let p = unsafe { &mut *(prev as *mut Node) };
            if prev + p.size == addr {
                p.size += size;
                p.next = next;
                return;
            }
            p.next = addr;
        } else {
            self.head = addr;
        }
        // SAFETY: caller guarantees addr is owned, aligned and >= 16 bytes.
        unsafe { (addr as *mut Node).write(Node { size, next }) };
    }

    /// Carves an aligned block out of the free list.
    ///
    /// # Safety
    /// `size` and `align` must be multiples of 16, `align` a power of two.
    unsafe fn take(&mut self, size: usize, align: usize) -> Option<usize> {
        let mut prev = 0usize;
        let mut cur = self.head;
        while cur != 0 {
            // SAFETY: cur is a valid free node.
            let node = unsafe { (cur as *const Node).read() };
            let end = cur + node.size;
            let mut a = round_up(cur, align);
            if a != cur && a - cur < MIN_BLOCK {
                a = round_up(cur + MIN_BLOCK, align);
            }
            if a.checked_add(size).is_some_and(|e| e <= end) {
                if prev == 0 {
                    self.head = node.next;
                } else {
                    // SAFETY: prev is a valid free node.
                    unsafe { (*(prev as *mut Node)).next = node.next };
                }
                if a > cur {
                    // SAFETY: front remainder is part of the block we removed.
                    unsafe { self.insert(cur, a - cur) };
                }
                if end > a + size {
                    // SAFETY: back remainder is part of the block we removed.
                    unsafe { self.insert(a + size, end - (a + size)) };
                }
                return Some(a);
            }
            prev = cur;
            cur = node.next;
        }
        None
    }
}

pub(crate) struct KernelAllocator;

fn normalize(l: Layout) -> (usize, usize) {
    (round_up(l.size().max(1), MIN_BLOCK), l.align().max(MIN_BLOCK))
}

// SAFETY: blocks handed out are disjoint (removed from the free list under
// the HEAP lock), aligned as requested, and only returned by dealloc.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let (size, align) = normalize(layout);
        let mut h = HEAP.lock();
        loop {
            // SAFETY: size/align normalized to multiples of 16, align is a power of two.
            if let Some(a) = unsafe { h.take(size, align) } {
                h.used += size;
                h.peak = h.peak.max(h.used);
                return a as *mut u8;
            }
            let need = (size + align).div_ceil(FRAME_SIZE).max(GROW_FRAMES);
            match frame::alloc_segment(need, Purpose::Heap) {
                Some(seg) => {
                    let (start, frames) = seg.leak();
                    let start = super::phys_to_virt(start);
                    h.total += frames * FRAME_SIZE;
                    h.regions += 1;
                    // SAFETY: freshly allocated frames, now owned by the heap.
                    unsafe { h.insert(start, frames * FRAME_SIZE) };
                }
                None => return null_mut(),
            }
        }
    }

    // SAFETY: see the impl-level comment; the caller passes a block from alloc.
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let (size, _) = normalize(layout);
        let mut h = HEAP.lock();
        h.used -= size;
        // SAFETY: GlobalAlloc contract: ptr came from alloc with this layout,
        // so [ptr, ptr+size) is a block we handed out and it is now unused.
        unsafe { h.insert(ptr as usize, size) };
    }
}

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

pub fn stats() -> HeapStats {
    let h = HEAP.lock();
    let mut free_blocks = 0;
    let mut cur = h.head;
    while cur != 0 {
        free_blocks += 1;
        // SAFETY: walking the free list under the lock.
        cur = unsafe { (*(cur as *const Node)).next };
    }
    HeapStats { total: h.total, used: h.used, peak: h.peak, regions: h.regions, free_blocks }
}
