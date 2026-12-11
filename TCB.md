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
| RV64 higher half: boot root table, MMU-on jump | `sbf/src/arch/riscv/rv64s.inc`, `linker/riscv64.ld` |
| RV64 user mode: Sv39 page tables, U-mode entry/exit, FP state | `sbf/src/arch/riscv/{paging.rs,user.rs,user.s,fp64.s}` |
| RV32 user mode without an MMU: U-mode entry/exit from M-mode, PMP image | `sbf/src/arch/riscv/{user.rs,user.s}` |
| VmSpace without an MMU (regions at physical addresses) | `sbf/src/vm_nommu.rs` |
| Cortex-M backend + MPS2 board file | `sbf/src/arch/cortex_m/` |
| Xtensa backend (CALL0) + ESP32-S3 board file: vectors, traps, switch | `sbf/src/arch/xtensa/`, `linker/esp32s3.ld` |
| ESP chip code shared by C3 and S3: SYSTIMER, app descriptor | `sbf/src/arch/esp_common.rs` |
| x86-64 user mode: page tables, ring-3 entry/exit, syscall MSRs | `sbf/src/arch/x86_64/{paging.rs,user.rs,user.s}` |
| VmSpace and user::run (generic) | `sbf/src/vm.rs`, `sbf/src/user.rs` |
| Link crate | `boot/src/main.rs` |
| Linker scripts | `linker/*.ld` |

Size: about 8,900 lines including 18 assembly files, with 335 `unsafe`
sites (FW-4 budget: 25,000).

Not trusted: the VFS (`services/kernel/src/vfs`) and the Linux
personality (`personalities/linux`, including its micro variant), about
4,400 lines with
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
| User page tables (x86-64, AArch64, RV64 Sv39), VmSpace | SPARK (HW-2) + Verus | reviewed |
| Ring-3 / EL0 / U-mode entry and exit, syscall entry | Verus + review | reviewed |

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
* **Frame lifetime.** `user::run` takes a reference to the `SharedSpace`
  for the whole time user code runs, so the root and its frames outlive
  it. Other threads may change the space meanwhile (the lock is held
  only to read the root): every unmap invalidates the TLB of the CPU if
  the space is active there, and switching to a space flushes. With one
  CPU this leaves no stale translation; SMP will need TLB shootdown.
  Dropping a VmSpace first switches CR3 away from it.

### RV64 differences

* **Kernel half.** Root entries 256–511 hold global gigapages without the
  U bit (the direct map of physical 0–4 GiB), copied from the boot root;
  VmSpace edits only entries 0–255 and always sets U. `sstatus.SUM` stays
  clear, so the hardware also stops the kernel touching user pages.
  There is no equivalent of SMEP needed: S-mode never executes U pages.
* **Trap entry from U-mode.** While user code runs, `stvec` points at a
  dedicated entry and `sscratch` holds the context pointer, so the user
  `sp` is never trusted. Both are switched only with `sstatus.SIE`
  clear, and the kernel vector and `sscratch = 0` are restored before
  any Rust code runs.
* **Re-entry.** `user.s` forces `SPP = U` and `SPIE = 1` before `sret`;
  RISC-V has no user-writable status bits to sanitize. FP state is the
  personality's to edit (any 264-byte image is valid).
* **TLB.** No ASIDs: switching `satp` flushes everything, and every
  leaf change in the active space is followed by `sfence.vma` (Sv39 may
  cache invalid entries, so mappings get one too).

### RV32 without an MMU (Sunbeam-M micro personality)

* **What user code can reach.** A no-MMU `VmSpace` is a set of owned
  segments. Before every entry to U-mode, `user::run`
  builds a PMP image from exactly those regions (adjacent ones with equal
  permissions merged) as TOR pairs. All other memory matches no entry, so
  U-mode cannot touch it; M-mode is unaffected by unlocked entries.
  `VmSpace::alloc` refuses a region the 8 PMP pairs could not cover, so
  nothing a process owns is ever left out and nothing is widened.
* **Lifetime.** A region is freed only when it is unmapped or its space
  drops. A space may be shared (a vfork child, threads), and another
  context may free a region while this one is suspended, so the PMP
  image is rebuilt from the space's current regions on every entry and
  whenever the context resumes after preemption (`user::refresh_regions`;
  the lock is free then, since holders never get preempted). `user::run`
  holds a reference to the space the whole time user code runs.
* **No pointer checks are needed for pc and sp.** RISC-V has no
  equivalent of the x86 non-canonical `sysret` hazard; a bad pc or sp
  faults in U-mode and becomes SIGSEGV.
* **Kernel copies.** `VmSpace::read`/`write` check that the whole range
  lies inside the space's regions (and is writable for writes) before
  copying, so a bad user pointer is EFAULT.
* **Not covered:** the ESP32-C3 (RV32IMC, no atomics, no user mode
  yet); Cortex-M and the ESP32-S3 (Xtensa) have no user mode yet.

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
2. **No isolation inside the kernel.** Direct map (x86-64: 1 GiB,
   AArch64 and RV64: 4 GiB, RV64 as RWX gigapages) or physical addressing
   (RV32, Cortex-M). No W^X, NX or guard pages for kernel memory; stack
   overflow is detected by a canary. User address spaces are isolated on
   x86-64, AArch64 and RV64 by page tables, and on RV32 by PMP.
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
Firmware: SeaBIOS (x86 Multiboot loader), OpenSBI (RV64, which also
keeps M-mode and delegates traps to S-mode), and QEMU's
reset stubs (AArch64, RV32, Cortex-M). The CPU and interrupt controllers
(PIC, PLIC, GICv3, NVIC) and the timers are assumed to behave to
specification.
