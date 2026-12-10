# Oxide: phase 0 core

The first working slice of the Oxide framekernel from *Oxide OS
Architecture Specification, Draft 0.1*. Hardware target: x86-64. RAM
target: 8 MB.

## Results (QEMU 8.2, TCG, `-m 8M`)

| | |
|---|---|
| Kernel image | 60 KB on disk; 144 KiB in memory incl. .bss (boot + 3 IST stacks, page tables) |
| RAM in use at the shell prompt | **228 KiB** of 7,672 KiB managed (3%) |
| Kernel entry → shell | **~6–7 ms** (budget 500 ms) |
| Smallest RAM that passes the test suite | 4 MB (at 2 MB everything runs, but a 2 MiB test allocation can't fit) |
| Trusted code | ~2,550 lines incl. assembly (budget 25 k) |

`make test` boots QEMU at 8 MB and runs 13 checks. They cover boot,
memory accounting and the boot budget. They also run three tasks through
sleep, wake, exit and reaping, and take a breakpoint exception and resume
from it. The heap grows to 2 MiB and is freed again, and a 64 MiB request
fails cleanly without bringing the kernel down. The last two checks are
a clean power-off and the panic path.

## How 8 MB is respected

* Nothing is sized for the largest machine. The frame bitmap is placed at
  boot in free RAM and costs 1 bit per 4 KiB (256 bytes for 8 MB).
* The heap starts empty and grows in 64 KiB steps from the frame
  allocator.
* Low memory (0–640 KiB) is used too, except for frame 0.
* Frames are zeroed when they are allocated, not up front.
* Task stacks are 16 KiB each and are returned when a task dies.
* `opt-level = "s"`, LTO, and no third-party crates.

## Layout

```
oxf/                    TRUSTED - the only code allowed `unsafe` (ARCH-1)
  src/arch/x86_64/      boot.s (Multiboot -> long mode), trap.s, switch.s,
                        GDT/TSS/IST, IDT, PIC, PIT, early serial
  src/mem/              frame allocator (Segment = owned frames), heap
  src/task.rs           tasks, WaitQueue, SchedPolicy trait
  src/io.rs, irq.rs     IoPortRange / IrqLine capabilities
services/kernel/        SAFE RUST ONLY - #![forbid(unsafe_code)]
  src/sched.rs          round-robin policy (plugs into OXF)
  src/drivers/          native 16550 UART driver (ports + IRQ via OXF)
  src/shell.rs          kernel shell (phase-0 stand-in for userspace)
boot/                   link crate: one function, part of the TCB
tools/check_tcb.py      ARCH-1 / FW-2 / FW-4 build gate
tools/qemu_test.py      automated boot test
TCB.md                  trusted computing base register
```

The UART driver shows the framekernel split. It is ordinary safe Rust. It
gets the COM1 ports and IRQ 4 as exclusive capabilities from OXF, and it
cannot touch any other port or memory.

## Build and run

Tested with Rust 1.97 (edition 2024), `ld.lld`, `objcopy`, `qemu-system-x86_64`.

```
make            # gate + build  -> build/oxide.mb
make run        # interactive shell on the terminal (halt to exit)
make test       # automated checks at 8 MB  (MEM=4M make test, etc.)
```

Shell commands: `mem`, `ps`, `boot`, `uptime`, `spawn [n]`, `alloc [KiB]`,
`int3`, `about`, `panic`, `halt`, `reboot`.

## Spec status (phase 0)

| Requirement | Status |
|---|---|
| ARCH-1 forbid(unsafe) enforced, build fails otherwise | done (`make check`) |
| ARCH-2 hardware only via OXF | done (UART via IoPortRange/IrqLine) |
| ARCH-3 function calls, no IPC | done |
| FW-1/FW-2 sound APIs, every unsafe justified | justified + gated; **no proofs yet** |
| FW-3 no arch semantics in generic core | done; port I/O is an optional capability |
| FW-4 small TCB | ~2.5 kLoC |
| HW-1 single platform description | done (Multiboot → `platform`) |
| BOOT-1/BOOT-5 boot chart, budget | done; CI check in `qemu_test.py` |
| BOOT-4 own EFI executable | **not yet**: Multiboot used for phase 0 |
| Phase 0 exit: frame allocator proven in SPARK | **not yet**: GNAT/gnatprove unavailable here |

## Known limitations (details in TCB.md)

* Built against the host `core` (`x86_64-unknown-linux-gnu`, no_std).
  The bare-metal target couldn't be downloaded in this environment.
  Because of that, every interrupt runs on an IST stack and scheduling is
  cooperative. Switching to `x86_64-unknown-none` enables preemption.
* Single CPU, legacy PIC/PIT, identity map with no NX/W^X or guard pages,
  RAM above 1 GiB ignored.
* No user mode, syscalls, VFS or storage yet. Those are phase 1 (Linux
  personality).

## Next steps

1. Switch to `x86_64-unknown-none`, then add preemption (trap frames on
   per-task stacks) and guard pages.
2. Port the frame allocator to SPARK (phase 0 exit criterion).
3. Add an EFI stub entry (BOOT-4) alongside Multiboot.
4. Add a higher-half kernel, VmSpace/UserPtr, ring 3, and a first syscall.
