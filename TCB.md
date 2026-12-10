# Sunbeam trusted computing base register

Required by spec section 4.2 and FW-2. `make check` (`tools/check_tcb.py`)
regenerates the counts and fails the build if any `unsafe` site in trusted
code lacks a `SAFETY:` justification, or if any other crate lacks
`#![forbid(unsafe_code)]` or depends on a non-workspace crate.

## Trusted code

| Component | Path |
|---|---|
| SBF generic core | `sbf/src/*.rs`, `sbf/src/mem/` |
| Device-tree parser (firmware input) | `sbf/src/fdt.rs` |
| x86-64 backend | `sbf/src/arch/x86_64/` |
| AArch64 backend | `sbf/src/arch/aarch64/` |
| RISC-V backend (RV64 S-mode, RV32 M-mode) | `sbf/src/arch/riscv/` |
| Cortex-M backend + MPS2 board file | `sbf/src/arch/cortex_m/` |
| x86-64 user mode: page tables, ring-3 entry/exit, syscall MSRs | `sbf/src/arch/x86_64/{paging.rs,user.rs,user.s}` |
| VmSpace and user::run (generic) | `sbf/src/vm.rs`, `sbf/src/user.rs` |
| Link crate | `boot/src/main.rs` |
| Linker scripts | `linker/*.ld` |

Size: about 6,500 lines including 14 assembly files, with 248 `unsafe`
sites (FW-4 budget: 25,000).

Not trusted: the VFS (`services/kernel/src/vfs`) and the Linux
personality (`personalities/linux`), about 3,350 lines with
`#![forbid(unsafe_code)]`. A bug there cannot corrupt kernel memory; it
can only misbehave through SBF's safe APIs. One image contains the generic core plus one
backend.

## Verification status (FW-2)

Every `unsafe` site has a reviewed justification. **There are no
machine-checked proofs yet.**

| Item | Planned tool | Status |
|---|---|---|
| Frame allocator | SPARK | Rust with double-free assertion |
| Heap free list | Verus | reviewed |
| Device-tree parser | Low* (verified parser) | bounds-checked Rust |
| Page tables (boot identity maps) | SPARK (HW-2) | fixed tables in boot asm |
| Context switch, trap entry, PendSV | Verus + review | reviewed |
| User page tables (x86-64), VmSpace | SPARK (HW-2) + Verus | reviewed |
| Ring-3 entry/exit, syscall entry | Verus + review | reviewed |

## User-mode soundness argument (x86-64)

* **Kernel memory is never mapped into user space.** VmSpace edits only
  PML4 entries 0–255, always with the user bit. The kernel half is copied
  from the boot tables and never changes.
* **No aliasing of foreign frames.** Every user page is an owned
  `Segment` or a reference into an immutable, reference-counted
  `SharedFrames`. Frames are freed only after their entry is cleared, and
  the TLB is flushed when that space is active.
* **The kernel never dereferences user pointers.** `VmSpace::read` and
  `write` look the page up and copy through the direct map, so a bad
  pointer becomes EFAULT. SMAP, when the CPU has it, enforces this in
  hardware.
* **SMEP** stops the kernel executing user pages. **NX** is set on user
  pages that are not executable.
* **Safe re-entry into ring 3.** `user::run` re-checks pc and sp (both
  must be in the lower half) and sanitizes RFLAGS (IF on, IOPL 0) and
  MXCSR, so the personality cannot make `iretq` or `fxrstor` fault in the
  kernel.
* **Frame lifetime.** `user::run` borrows the `VmSpace` for the whole time
  user code runs. Dropping a VmSpace first switches CR3 away from it.

## Assumptions and deviations

0. **Per-CPU user-entry state is global.** The resume stack pointer,
   context pointer and TSS.rsp0 are single globals. They are saved and
   restored around preemption from ring 3, which is correct on one CPU.
   SMP needs these to be per-CPU.
1. **Single CPU.** `reschedule()` holds a raw pointer to the outgoing
   task's saved-SP slot across the lock release. That is sound only with
   interrupts off and one CPU. On Cortex-M a higher-priority interrupt
   can run in that window, but it never resizes the task table (only
   `spawn` does, in task context).
2. **No address-space isolation.** Identity map (x86-64: 1 GiB, AArch64:
   4 GiB) or physical addressing (RISC-V, Cortex-M). No W^X, NX or guard
   pages; stack overflow is detected by a canary.
3. **Claimable devices do no DMA.** The `Regs` safety argument relies on
   this; DMA-capable devices will need `DmaBuffer`/IOMMU capabilities
   first.
4. **The panic path writes to the console UART directly**, even after the
   console service has claimed it.
5. **Power control uses firmware conduits** taken from the platform
   description (PSCI, SBI SRST, the SiFive test device). On x86, the
   ACPI PM port is written only under a hypervisor, and isa-debug-exit
   only with `qemu_exit` on the command line.
6. **Builds use `-Zbuild-std` via `RUSTC_BOOTSTRAP=1`** on the stable
   1.97 toolchain, because the bare-metal targets ship no prebuilt
   `core`.

## Toolchain and platform trust

rustc 1.97 with LLVM and rust-src 1.97.1, ld.lld, and binutils objcopy.
Firmware: SeaBIOS (x86 Multiboot loader), OpenSBI (RV64), and QEMU's
reset stubs (AArch64, RV32, Cortex-M). The CPU and interrupt controllers
(PIC, PLIC, GICv3, NVIC) and the timers are assumed to behave to
specification.
