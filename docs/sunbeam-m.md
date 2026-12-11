# Sunbeam-M: microcontroller profile

*Addendum to the Sunbeam OS Architecture Specification, Draft 0.1.
Status: draft. The conventions of the main spec apply (MUST/SHOULD/MAY,
numbered requirements).*

## 1. Purpose

Phones and PCs contain microcontrollers as well as application
processors: sensor hubs, power and battery controllers, touch and
fingerprint controllers, modem companions and wearables. Sunbeam-M brings
the Sunbeam programming model to them, so the same safe-Rust services and
drivers run on the phone's AArch64 application processor and on its
Cortex-M sensor hub.

Microcontrollers have no MMU, so the parts of the main spec that rely on
address translation do not apply. Sunbeam-M keeps everything else, and
where the CPU has a protection unit (RISC-V PMP, ARM MPU) it still
isolates user programs: see the micro Linux personality (section 5).

## 2. What carries over and what does not

| Main spec | Sunbeam | Sunbeam-M |
|---|---|---|
| Framekernel, ARCH-1 (`forbid(unsafe_code)` outside SBF) | yes | **yes, unchanged** |
| ARCH-2/3: hardware only via SBF, function calls not IPC | yes | **yes** |
| FW-1…FW-4: sound, justified, small trusted core | yes | **yes** (one SBF codebase) |
| HW-1: one platform description | device tree / Multiboot | device tree or **static board file** |
| Kernel services (scheduler, drivers, console) | yes | **same crate, same source** |
| VmSpace, user mode, UserPtr | yes | **region-based** VmSpace, U-mode confined by PMP (RV32 with atomics) |
| Linux / Android / Windows personalities | yes | **micro Linux personality** (opt-in, RV32; no fork, static-PIE programs) |
| Foreign (Linux) drivers via DDE, IOMMU | yes | **no**: native safe-Rust drivers only |
| BOOT-4 own EFI executable | yes | n/a (reset vector) |
| Boot budget 200–500 ms | yes | **≤ 50 ms** reset to shell (M-9) |

## 3. Requirements

**M-1** Sunbeam-M MUST be built from the same SBF generic core and the same
service crates as Sunbeam. Profile differences MUST be expressed only through
`sbf::profile` constants and the arch backend.

**M-2** Supported CPUs MUST either have compare-and-swap atomics
(ARMv7-M, ARMv8-M Mainline, RV32 with the A extension) or be single-core
with atomic loads and stores, in which case SBF emulates read-modify-write
by masking interrupts (`sbf/src/atomic.rs`). This covers the ESP32-C3
(RV32IMC) and would cover ARMv6-M. The ESP32-S3 has native
compare-and-swap (Xtensa `S32C1I`).

**M-3** Boards without a device tree MUST describe themselves through a
static board file in the arch backend, producing the same
`platform::BootData` as a device-tree parse (HW-1).

**M-4** Default granules: 1 KiB frames, 4 KiB task stacks, 4 KiB heap
growth. Kernel RAM after boot (kernel data, heap, shell task) SHOULD stay
under 64 KiB.

**M-5** On ARM, every context switch MUST go through PendSV at the lowest
exception priority. Tasks run on PSP and handlers on MSP. Cooperative and
preemptive switches MUST share that single path.

**M-6** The MPU (ARM) or PMP (RISC-V) SHOULD guard every task stack with a
no-access region. Until then, the per-switch stack canary MUST stay on.

**M-7** Drivers MUST be native safe Rust using `platform::Device`
capabilities. Foreign driver components (spec section 6) are not supported.

**M-8** Applications are safe-Rust tasks linked into the image, or (with
the micro Linux personality) separately loaded Linux programs confined by
the protection unit.

**M-9** Reset to shell (or first application) MUST be at most 50 ms.

**M-10** Idle MUST use WFI. Tickless idle (programming the next deadline
instead of a fixed tick) SHOULD follow for battery-powered devices.

**M-11** User programs without an MMU MUST run in the CPU's least
privileged mode with the protection unit programmed so that they reach
only their own regions. When the unit has no slot left for another
region, the allocation MUST fail; a region MUST never be widened or left
out to make room.

**M-12** The micro Linux personality MUST be opt-in at build time, so an
MCU image without it pays nothing for it (M-4).

## 4. Current implementation

| Target | Board (QEMU) | Kernel RAM after boot | Code (flash) | Boot to shell |
|---|---|---|---|---|
| Cortex-M4 (thumbv7em) | Arm MPS2 AN386 | **20 KiB** | 39 KB | ~4–10 ms |
| RV32IMAC, M-mode | virt (`-bios none`) | **73 KiB** | 51 KB | ~6–8 ms |
| **ESP32-C3** (RV32IMC) | XIAO ESP32C3, DevKitM-1 (C3 model; hardware run pending) | **20 KiB** | 41 KB | 34 ms in the model |
| **ESP32-S3** (Xtensa LX7, CALL0) | XIAO ESP32S3, WROOM-1 N16R8 (Espressif QEMU; hardware run pending) | 68 KiB (code in SRAM) | 49 KB | ~75 ms |

Board details and flashing: [boards/esp32.md](boards/esp32.md).

Both pass the same 14 automated checks as the full profile: preemption,
sleep and wake, reaping, heap growth, clean out-of-memory, the debug
exception, panic, and halt. The only exception is the 8 MB check, which
does not apply to MCUs.

## 5. Micro Linux personality (no MMU)

`make ARCH=riscv32 LINUX=1` builds `build/riscv32/sunbeam-linux`: the
same Linux personality as on the MMU targets, in its no-MMU variant.
`make ARCH=riscv32 linux` boots it with the micro initramfs;
`tools/micro_linux_test.py` runs 37 checks in 4 MB of RAM: 17 from a
test `/init`, then a session with unmodified BusyBox (NOMMU, musl).

It runs the way Linux does on MMU-less CPUs (uClinux):

* **Programs** are static-PIE ELF32 (RV32IMAC, soft-float, ILP32). The
  loader puts the whole image, the signal trampoline and the stack into
  one region at whatever address is free; the program applies its own
  relative relocations, as musl's `rcrt1` does. There is no
  execute-in-place yet: every process gets its own copy of its code.
* **Processes**: `vfork`, `execve`, `waitid`; `fork` fails with ENOSYS.
  A vfork child runs on its parent's memory itself: the parent's
  `VmSpace` and mappings move to the child and come back when it execs
  or exits, while the parent sleeps. Whatever the child maps or frees
  meanwhile is therefore the parent's, as with `CLONE_VM` on Linux (hush
  allocates in its vfork children). `/proc/<pid>/exe` names the loaded
  binary, which NOMMU BusyBox re-execs instead of forking.
* **Memory**: `mmap` hands out whole page-aligned regions (file mappings
  are private copies), `munmap` frees whole mappings, `brk` never grows
  (C libraries fall back to mmap). Nothing is demand-paged.
* **The RV32 ABI** has only 64-bit-time calls (`clock_gettime64`,
  `clock_nanosleep_time64`, `ppoll_time64`), `statx` instead of `stat`,
  `waitid` instead of `wait4`, `_llseek` and `mmap2`.
* **Isolation**: `VmSpace` (`sbf/src/vm_nommu.rs`) is a set of owned
  regions at physical addresses. Before every entry to
  U-mode, SBF programs them into PMP as TOR pairs (16 entries: up to 8
  merged runs). Nothing else matches, so a stray user access faults and
  the process gets SIGSEGV: the test kills children that read kernel
  memory or their parent's memory.

Measured on QEMU virt (RV32IMAC, 4 MB): 14–15 ms from kernel entry to the
first user instruction; 1.2 MB of the 4 MB used with the BusyBox shell
running; no memory growth over 30 vfork+exec cycles. The image costs about
104 KB more code than the plain kernel (155 KB against 51 KB).

Userland: `tools/build-micro-userland.sh` downloads musl 1.2.5 and
BusyBox 1.36.1 once (SHA-256 pinned), builds musl `-fPIE` for
rv32imac/ILP32 with one addition (a riscv32 `vfork`, which 1.2.5 lacks:
`userspace/musl/riscv32-vfork.s`), and BusyBox NOMMU with the lean
config in `userspace/micro/busybox.config` (about 260 KB: every process
gets its own copy of the code). `tools/rv32-musl-cc` is the compiler:
`riscv64-unknown-elf-gcc` against musl, linked static-PIE by `ld.lld`.
The test `/init` (`userspace/micro/init.c`) uses its own tiny runtime of
raw system calls, then execs `/bin/sh`.

Not yet: the ESP32-C3 (no atomics, and the personality needs them),
Cortex-M (unprivileged Thread mode with MPU regions, the ARM Linux
FDPIC/flat ABI), execute-in-place, and more than 8 regions per process.
Threads (clone with CLONE_VM, futexes) are implemented by the shared
personality and the kernel side is sound without an MMU, but the micro
userland has no pthreads test yet.

## 6. Open questions

1. First real boards: **decided.** ESP32-C3 (XIAO ESP32C3, DevKitM-1) is
   supported. ESP32-S3 (XIAO ESP32S3, WROOM-1 N16R8) is supported through
   an Xtensa (CALL0) backend and tested in Espressif's QEMU
   (boards/esp32.md). Both chips still need a first run on hardware.
2. TrustZone-M on Cortex-M33: should Sunbeam-M run in the non-secure world,
   or own the secure side?
3. How should the application processor and the MCU talk to each other
   (shared-memory mailbox, RPMsg-style)? This should be one SBF API on
   both sides.
4. Execute-in-place from flash on real parts: are the linker-script and
   board-file conventions enough as they are?
