# Sunbeam

A framekernel built to the *Sunbeam OS Architecture Specification, Draft 0.1*.
One trusted core, SBF (Sunbeam Framework), plus safe-Rust services boot
on PCs, phones and microcontrollers. Requirement numbers (ARCH-1, FW-2,
...) refer to the spec.

## Linux programs run on Sunbeam (phase 1)

On x86-64 (PCs) and AArch64 (phones), the **Linux personality** runs
unmodified static Linux binaries: Ubuntu's own `busybox` (glibc) for each
architecture, plus C programs built with musl or glibc. They run in 8 MB
of RAM, on SBF's `VmSpace` and `user::run`, with the personality written
in safe Rust only. One personality serves both architectures.

```
make ARCH=x86_64 linux                # boots to a BusyBox shell on a PC
make ARCH=aarch64 linux               # the same on an ARM64 phone-class machine
```

```
sunbeam:~# seq 1 100 | grep 7 | wc -l
19
sunbeam:~# sleep 1 & wait; echo done
done
sunbeam:~# free
              total        used        free
Mem:           7672        3044        4628
```

| Phase 1 exit criterion (spec section 11) | Result |
|---|---|
| Runs a minimal Linux userspace | BusyBox `sh` with pipes, redirection, jobs, Ctrl-C, `ps`, `free`; musl programs |
| Boot budget met on QEMU | **22 ms** (x86-64) and **22–32 ms** (AArch64) from kernel entry to the first user instruction, initramfs unpack included |

`tools/linux_test.py --arch x86_64|aarch64` runs the same 18 checks on
both, including no memory growth over 50 fork+exec cycles. With BusyBox
loaded and `sh` running, 3.0 MB (x86-64) and 3.2 MB (AArch64) of the
8 MB are in use. No unimplemented syscall is hit in the test session.

What the personality provides (`personalities/linux`, ~3,100 lines, no
`unsafe`):

* **Processes:** fork/vfork/clone (no threads yet), execve (static ELF,
  static-PIE, `#!` scripts), wait4, process groups and sessions.
* **Memory:** program text is shared read-only from the RAM file system's
  frames, so every BusyBox process shares one copy of its 2 MB. Data is
  private. Stack, heap (brk) and mmap are demand-paged.
* **Signals:** real delivery with rt_sigframe and rt_sigreturn, masks,
  sigsuspend, SA_RESTART, and SIGCHLD/SIGPIPE/SIGINT behaving as on Linux.
* **Files:** about 110 syscalls in total, covering files and directories,
  pipes, a tty with termios (canonical and raw), poll, and `/proc` (`ps`,
  `free`, `/proc/self`).
* **Per-architecture ABI** (`src/abi/`): AArch64 syscall numbers are
  translated to one internal table; each architecture supplies its
  `struct stat`, signal frame (AArch64 adds an FP/SIMD record and a shared
  sigreturn trampoline page, the role of the vDSO), syscall restart rule,
  ELF machine and auxv `HWCAP`.

SBF additions for user mode (trusted):

* Higher-half kernel with a direct map on both architectures.
* x86-64: 4-level page tables, with NX, SMEP and SMAP when the CPU has
  them. AArch64: 39-bit TTBR0/TTBR1 split, user pages with UXN/PXN and
  ASID-free switching.
* `VmSpace` with shared frames and fork.
* `user::run`, which returns on a syscall or fault with an
  architecture-neutral `Exit`. FPU/SIMD state, TLS (FS base or
  TPIDR_EL0) and the address space are saved across preemption from user
  mode.
* The initrd comes from Multiboot, the device tree's `/chosen`
  (`linux,initrd-start/end`), or `initrd=ADDR,SIZE` on the command line.

The VFS (`services/kernel/src/vfs`) is a core service, so the NT
personality can share it later.

## Targets

| Target | Profile | Board (QEMU) | Kernel RAM at shell | Code | Boot to shell | Checks |
|---|---|---|---|---|---|---|
| x86-64 (PCs) | Sunbeam | PC, Multiboot, 8 MB | 204 KiB | 41 KB | ~7 ms | 15/15 |
| AArch64 (phones) | Sunbeam | virt, GICv3, Cortex-A53, 8 MB | 164 KiB | 53 KB | ~10 ms | 15/15 |
| RISC-V RV64 | Sunbeam | virt + OpenSBI, 8 MB | 148 KiB | 44 KB | ~6 ms | 15/15 |
| Cortex-M4 (MCU) | Sunbeam-M | Arm MPS2 AN386 | **20 KiB** | 40 KB | ~4–10 ms | 14/14 |
| RISC-V RV32 (MCU) | Sunbeam-M | virt, M-mode, 4 MB | 69 KiB | 48 KB | ~6–8 ms | 14/14 |
| **ESP32-C3** (XIAO ESP32C3, DevKitM-1) | Sunbeam-M | C3 model (Unicorn); flash image ready | 20 KiB | 41 KB | 34 ms (model) | 10/10 |

ESP32 boards, flashing and ESP32-S3 status: [docs/boards/esp32.md](docs/boards/esp32.md).

All times were measured under QEMU TCG emulation, against a 500 ms
budget. On RV64, OpenSBI additionally reserves 384 KiB of RAM for itself;
the table counts only the kernel's own use.

## What runs on every target

The same source runs everywhere; only the arch backend differs:

* **Boot.** Each backend builds one platform description (HW-1): from
  Multiboot on PCs, a device tree on RISC-V and AArch64, or a static
  board file on MCUs. Nothing above SBF knows which one booted it.
* **Memory.** The frame allocator covers only the RAM that exists, with
  one bit per frame. The heap grows on demand, and memory the firmware
  reserved is kept out. The device tree is reclaimed after parsing.
* **Preemptive scheduling.** Every interrupt ends with a preemption
  point. On MMU-class CPUs the switch happens on the interrupted task's
  own stack; on Cortex-M it goes through PendSV. The scheduling policy
  (round-robin) is a safe-Rust service.
* **Device capabilities.** Services claim devices from the platform
  description and get a bounds-checked register window (MMIO, or port
  I/O on x86) plus an `IrqLine`. One safe console service drives the
  three UART types: 16550, PL011 and CMSDK.
* **Kernel shell.** `mem`, `ps`, `boot`, `uptime`, `spawn`, `hog`,
  `alloc`, `int3`, `about`, `panic`, `halt`, `reboot`.

## Profiles

* **Sunbeam** covers PCs, phones and RISC-V application processors. The
  whole spec applies.
* **Sunbeam-M** covers microcontrollers without an MMU. It uses the same
  SBF API and the same service crates, with smaller granules (1 KiB
  frames, 4 KiB stacks), and has no personalities or foreign drivers. See
  [docs/sunbeam-m.md](docs/sunbeam-m.md), the spec addendum.

## Layout

```
sbf/src/                 TRUSTED - the only code allowed `unsafe` (ARCH-1)
  arch/mod.rs            the arch contract every backend implements
  arch/x86_64/           Multiboot -> long mode, GDT/IDT, PIC/PIT
  arch/aarch64/          EL1 higher half, EL0 user mode, GICv3, generic timer, PSCI
  arch/riscv/            RV64 S-mode (SBI) and RV32 M-mode (CLINT), PLIC
  arch/cortex_m/         vectors, NVIC, SysTick, PendSV, MPS2 board file
  fdt.rs                 device-tree parser (bounds-checked)
  platform.rs, io.rs     platform description, device claims, Regs
  mem/, task.rs, trap.rs frames, heap, tasks, preemption hooks
services/kernel/         SAFE RUST ONLY - #![forbid(unsafe_code)]
  drivers/console.rs     console service; drivers/uart.rs: 16550, PL011, CMSDK
  sched.rs, shell.rs     round-robin policy, kernel shell
boot/                    link crate (one function)
linker/<arch>.ld         image layout per target
tools/check_tcb.py       ARCH-1 / FW-2 / FW-4 build gate
tools/qemu_test.py       boot test, any target
docs/sunbeam-m.md          Sunbeam-M spec addendum
TCB.md                   trusted computing base register
```

Trusted code: about 4,900 lines including 12 assembly files, with 180
`unsafe` sites, each with a justification (FW-4 budget: 25,000).
Services: about 500 lines with no `unsafe`.

## Build and test

Requires Rust 1.97 with the matching `rust-src` (core and alloc are built
from source), `ld.lld`, `objcopy`, and `qemu-system-{x86_64,aarch64,riscv64,riscv32,arm}`.

```
make ARCH=aarch64           # gate + build build/aarch64/sunbeam
make ARCH=cortex-m test     # boot in QEMU and run the checks
make ARCH=riscv64 run       # interactive shell
make ARCH=aarch64 linux     # BusyBox shell on AArch64 in 8 MB
make test-all               # every target plus BusyBox on x86-64 and AArch64
```

ARCH is one of `x86_64`, `aarch64`, `riscv64`, `cortex-m`, `riscv32`,
`esp32c3`. For `esp32c3`, `make` also produces a merged flash image, and
`make ARCH=esp32c3 flash` flashes a connected board (needs `espflash`).

## Spec status

| Item | Status |
|---|---|
| Phase 0: SBF core, x86-64, safe services, boot to shell | done, except the SPARK proof of the frame allocator |
| Phase 2: RISC-V and AArch64 backends, unified platform description | **done**: all ISAs boot to the same shell in tests |
| ARCH-1/2/3, FW-1/3/4, HW-1, BOOT-1/3/5 | done; gated in the build |
| FW-2 machine-checked proofs | **not yet**: every unsafe site has a reviewed justification |
| HW-2 page tables specified in SPARK | not yet (fixed boot-time identity maps) |
| HW-3 weak-memory litmus tests | not yet (AArch64 and RISC-V boot, but no litmus suite) |
| BOOT-4 own EFI executable | not yet (Multiboot on PCs) |
| Phase 1: Linux personality (user mode, syscalls, VFS) | **done on x86-64 and AArch64**: BusyBox in 8 MB, ~22 ms to first user instruction |
| Phase 1 on RISC-V | next: needs its VmSpace (Sv39) and `user::run` backend |

## Known limitations

* One CPU per system. SMP needs per-CPU run queues; `reschedule` relies
  on a single CPU.
* User mode exists on x86-64 and AArch64, not yet RISC-V. The kernel's own memory has
  no W^X or guard pages yet; task stack overflow is detected by a canary
  check on each switch.
* x86-64 still uses the legacy PIC/PIT and a fixed COM1 entry, instead
  of x2APIC and ACPI discovery.
* On Cortex-M the cycle counter starts with SysTick, so the boot chart
  misses the first ~0.1 ms of reset code.

## Next steps

1. Linux personality on RISC-V: Sv39 page tables and `user::run`, plus
   an `abi/riscv64.rs` (it shares AArch64's asm-generic syscall table).
2. Threads (clone with CLONE_VM, futex), dynamic linking (ld.so), and
   more of /proc and /dev.
3. SPARK frame allocator and the page-table spec (phase 0 exit, HW-2).
4. Sunbeam-M: ESP32-S3 (Xtensa) backend, MPU/PMP stack guards, tickless
   idle.
5. SMP bring-up.

## License

Sunbeam is licensed under the [Mozilla Public License 2.0](LICENSE).
MPL-2.0 is file-level copyleft. It fits the spec's plan to run GPLv2
Linux drivers as separate user-mode components (section 6), which needs
its own legal review.

The CI workflow (`.github/workflows/ci.yml`) runs `make test-all` on every
push: the build gate, all six targets in QEMU or the C3 model, and the
BusyBox test on x86-64 and AArch64.

