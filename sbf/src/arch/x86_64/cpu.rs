//! CPU primitives (TRUSTED).

use core::arch::asm;

/// # Safety
/// Port I/O can reconfigure hardware. The caller must own the device behind `port`.
#[inline]
pub(crate) unsafe fn outb(port: u16, val: u8) {
    // SAFETY: forwarded to caller.
    unsafe { asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags)) }
}

/// # Safety
/// See [`outb`]. Reads can have side effects (e.g. popping a FIFO).
#[inline]
pub(crate) unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: forwarded to caller.
    unsafe { asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags)) }
    v
}

/// # Safety
/// See [`outb`].
#[inline]
pub(crate) unsafe fn outw(port: u16, val: u16) {
    // SAFETY: forwarded to caller.
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags)) }
}

/// # Safety
/// See [`outb`].
#[inline]
pub(crate) unsafe fn outl(port: u16, val: u32) {
    // SAFETY: forwarded to caller.
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags)) }
}

/// # Safety
/// See [`outb`].
#[inline]
pub(crate) unsafe fn inw(port: u16) -> u16 {
    let v: u16;
    // SAFETY: forwarded to caller.
    unsafe { asm!("in ax, dx", out("ax") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// See [`outb`].
#[inline]
pub(crate) unsafe fn inl(port: u16) -> u32 {
    let v: u32;
    // SAFETY: forwarded to caller.
    unsafe { asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

#[inline]
pub(crate) fn cycles() -> u64 {
    let lo: u32;
    let hi: u32;
    // SAFETY: RDTSC has no memory effects; CR4.TSD is clear in ring 0.
    unsafe { asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags)) }
    ((hi as u64) << 32) | lo as u64
}

#[inline]
pub(crate) fn irqs_enabled() -> bool {
    let flags: u64;
    // SAFETY: reads RFLAGS via the stack; no other effect. Kernel crates are
    // built with no-redzone, so the push is safe.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(preserves_flags)) }
    flags & (1 << 9) != 0
}

/// Disabling interrupts is always memory-safe. Not `nomem`: it must act as
/// a compiler barrier for critical sections.
#[inline]
pub(crate) fn disable_irqs() {
    // SAFETY: CLI only masks maskable interrupts.
    unsafe { asm!("cli", options(nostack)) }
}

/// # Safety
/// GDT, TSS and IDT must be loaded, and the caller must not be inside a
/// critical section that relies on interrupts being off.
#[inline]
pub(crate) unsafe fn enable_irqs() {
    // SAFETY: forwarded to caller.
    unsafe { asm!("sti", options(nostack)) }
}

/// Atomically enables interrupts and halts until the next one; returns
/// with interrupts disabled again. STI's one-instruction shadow means no
/// wake-up can be lost between the caller's check and HLT.
#[inline]
pub(crate) fn wait_for_interrupt() {
    // SAFETY: only called after the IDT is set up (from the idle loop).
    unsafe { asm!("sti", "hlt", "cli", options(nostack)) }
}

pub(crate) fn halt_forever() -> ! {
    loop {
        // SAFETY: stops the CPU; no memory effects.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) }
    }
}

#[inline]
pub(crate) fn read_cr2() -> u64 {
    let v: u64;
    // SAFETY: reading CR2 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack, preserves_flags)) }
    v
}

#[inline]
pub(crate) fn breakpoint() {
    // SAFETY: vector 3 is handled by sbf_trap, which logs and returns.
    unsafe { asm!("int3", options(nomem, nostack)) }
}

/// True when running under a hypervisor (CPUID.1:ECX bit 31).
pub(crate) fn hypervisor_present() -> bool {
    let r = core::arch::x86_64::__cpuid(1);
    r.ecx & (1 << 31) != 0
}

pub(crate) fn name() -> &'static str {
    let r = core::arch::x86_64::__cpuid(0);
    match (r.ebx, r.edx, r.ecx) {
        (0x756E_6547, _, _) => "Intel x86-64",
        (0x6874_7541, _, _) => "AMD x86-64",
        _ => "x86-64",
    }
}

/// # Safety
/// Writing an MSR can change CPU behaviour arbitrarily; SBF-internal only.
pub(crate) unsafe fn wrmsr(msr: u32, v: u64) {
    // SAFETY: forwarded to caller.
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack)) }
}

pub(crate) fn read_cr3() -> usize {
    let v: usize;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v & !0xFFF
}

/// # Safety
/// `root` must be the physical address of a valid PML4 that maps the
/// kernel half like the boot tables.
pub(crate) unsafe fn write_cr3(root: usize) {
    // SAFETY: forwarded to caller.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags)) };
}

/// # Safety
/// Only after a page-table entry for `va` changed.
pub(crate) unsafe fn invlpg(va: usize) {
    // SAFETY: forwarded to caller.
    unsafe { asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags)) };
}
