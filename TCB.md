# Oxide trusted computing base register

Required by spec §4.2 and FW-2. Version: phase 0, Draft 0.1 spec.
`make check` (`tools/check_tcb.py`) regenerates the counts below and fails
the build if any trusted `unsafe` site lacks a `SAFETY:` justification, or
if any other crate lacks `#![forbid(unsafe_code)]`.

## Trusted code

| Component | Path | Notes |
|---|---|---|
| OXF generic core | `oxf/src/*.rs`, `oxf/src/mem/` | Safe APIs: SpinLock, Segment, heap, tasks, WaitQueue, IoPortRange, IrqLine, clock, boot chart |
| OXF x86-64 backend | `oxf/src/arch/x86_64/` | boot.s, trap.s, switch.s, GDT/TSS/IST, IDT, PIC, PIT, early serial, Multiboot parser |
| Link crate | `boot/src/main.rs` | One `no_mangle` function; no logic |
| Runtime symbols | `oxf/src/rt.rs` | memcpy/memmove/memset/memcmp/bcmp for the prebuilt `core` |

Phase 0 size: ~2,550 lines incl. assembly (FW-4 budget: ~25,000).

## Verification status (FW-2)

Every `unsafe` site carries a reviewed `SAFETY:` justification. **No
machine-checked proofs exist yet.** Planned per spec §4:

| Item | Planned tool | Status |
|---|---|---|
| Frame allocator (`mem/frame.rs`) | SPARK | Rust stand-in with double-free assertion; SPARK port is the phase 0 exit criterion |
| Heap free list (`mem/heap.rs`) | Verus | reviewed only |
| Page-table encoder | SPARK (HW-2) | boot.s builds a fixed 2 MiB identity map; no runtime page-table code yet |
| Context switch, trap entry | Verus + review | reviewed only |

GNAT/gnatprove, Verus and F* are not installed in the current build
environment.

## Known assumptions and deviations (all to be removed)

1. **Single CPU.** `reschedule()` holds a raw pointer to the outgoing
   task's saved-SP slot across the lock release; sound only because
   interrupts are off and there is one CPU.
2. **Identity map, RWX, 1 GiB.** No W^X, no NX, no guard pages. Task stack
   overflow is caught by a canary check on each switch, not prevented.
   RAM above 1 GiB is ignored.
3. **Prebuilt host `core` with red zone.** The kernel links against the
   x86_64-unknown-linux-gnu `core`, which uses the SysV red zone and SSE.
   Mitigations: every vector runs on an IST stack (never the interrupted
   stack), trap entry saves/restores SSE state with FXSAVE, and OXF and
   service crates are built with `-C no-redzone`. Consequence:
   scheduling is cooperative (traps cannot switch tasks). Moving to
   `x86_64-unknown-none` removes this item.
4. **Panic path takes COM1** directly, even after the UART service has
   claimed it. Acceptable: all other activity has stopped.
5. **Power off** writes ACPI PM port 0x604 only when CPUID reports a
   hypervisor; the isa-debug-exit port 0xF4 only with `qemu_exit` on the
   command line.

## Toolchain and platform trust (spec §4.2)

rustc 1.97.0 + LLVM, ld.lld, binutils objcopy; QEMU 8.2 + SeaBIOS as the
Multiboot loader; CPU, PIC, PIT behaving to specification.
