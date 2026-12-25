# Sunbeam

A framekernel: one small trusted core, SBF (Sunbeam Framework), plus
safe-Rust services. It boots on PCs, phones and microcontrollers.

## Linux programs run on Sunbeam

On x86-64 (PCs), AArch64 (phones) and RISC-V RV64, the **Linux
personality** runs unmodified static Linux binaries: Ubuntu's own
`busybox` (glibc) for each architecture, plus C programs built with musl
or glibc. They run in 8 MB of RAM, on SBF's `VmSpace` and `user::run`,
with the personality written in safe Rust only. One personality serves
all three architectures.

```
make ARCH=x86_64 linux                # boots to a BusyBox shell on a PC
make ARCH=aarch64 linux               # the same on an ARM64 phone-class machine
make ARCH=riscv64 linux               # the same on a RISC-V RV64GC machine (OpenSBI)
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

| Goal | Result |
|---|---|
| Runs a minimal Linux userspace | BusyBox `sh` with pipes, redirection, jobs, Ctrl-C, `ps`, `free`; musl and glibc programs, including POSIX threads |
| Fast boot on QEMU | **20–22 ms** from kernel entry to the first user instruction on all three, initramfs unpack included |

`tools/linux_test.py --arch x86_64|aarch64|riscv64` runs the same 30
checks on each, including a pthreads program (musl on x86-64, glibc on
AArch64 and RV64), a dynamically linked program with its own shared
library and `dlopen` (musl's ld.so), and no memory growth over 50
fork+exec cycles, and PCI enumeration (QEMU's `edu` device found, its
BAR assigned and interrupt routed). With `sh` running, under 1.2 MB of the 8 MB is in use
besides the files of the RAM file system (2.8–3.4 MB: BusyBox, libc.so
and the test programs). No unimplemented syscall is hit in the test
session.

What the personality provides (`personalities/linux`, ~3,200 lines, no
`unsafe`):

* **Processes:** fork/vfork/clone, execve (static ELF, static-PIE,
  dynamically linked ELF, `#!` scripts), wait4, process groups and
  sessions.
* **Dynamic linking:** for a program with PT_INTERP the kernel also
  loads the interpreter (ld.so) into the mmap area and starts there,
  with AT_BASE, AT_ENTRY and AT_PHDR; ld.so maps libc and the other
  libraries with ordinary file mmap (read-only parts shared from the
  RAM file system's frames). Tested with musl's ld.so; glibc's works the
  same way but its libc.so.6 (1.7 MB) does not fit the 8 MB test
  machine alongside BusyBox.
* **Threads:** clone with CLONE_VM/CLONE_THREAD shares the address space,
  mappings and (with CLONE_FILES) the descriptor table; TLS, set/clear
  child tid, gettid, tkill/tgkill. Futexes (wait, wake, bitsets,
  requeue, timeouts) carry pthread mutexes, condition variables, joins
  and barriers. exit() ends one thread, exit_group() and fatal signals
  end them all, even ones blocked in a futex or computing. Each thread
  has its own signal mask and directed signals; other signals go to a
  thread that takes them.
* **Memory:** program text is shared read-only from the RAM file system's
  frames, so every BusyBox process shares one copy of its 2 MB. Data is
  private, copy-on-write after fork. Stack, heap (brk) and mmap are
  demand-paged; anonymous MAP_SHARED memory is shared with children.
* **Signals:** real delivery with rt_sigframe and rt_sigreturn, masks,
  sigsuspend, SA_RESTART, and SIGCHLD/SIGPIPE/SIGINT behaving as on Linux.
* **Files:** files and directories, pipes, a tty with termios (canonical
  and raw), poll, select, epoll, eventfd, timerfd, Unix and loopback
  sockets, file locks, and `/proc` (`ps`, `free`, `/proc/self`). About
  180 syscalls in total. Nothing polls: whatever makes a file ready
  wakes its waiters.
* **Per-architecture ABI** (`src/abi/`): AArch64 and RISC-V share the
  asm-generic syscall table (`abi/generic.rs`), translated to one
  internal numbering; each architecture supplies its `struct stat`,
  `struct sigaction` layout (RISC-V has no `sa_restorer`), signal frame
  (AArch64 and RISC-V use a shared sigreturn trampoline page, the role
  of the vDSO), syscall restart rule, ELF machine and auxv `HWCAP`.

SBF additions for user mode (trusted):

* Higher-half kernel with a direct map on all three architectures.
* x86-64: 4-level page tables, with NX, SMEP and SMAP when the CPU has
  them. AArch64: 39-bit TTBR0/TTBR1 split, user pages with UXN/PXN and
  ASID-free switching. RV64: Sv39, the kernel in the upper half (a
  gigapage direct map set up by a static boot table), user pages in the
  lower 256 GiB, ASID-free switching; traps from U-mode enter through
  their own `stvec` with the context pointer in `sscratch`.
* `VmSpace` with shared frames and fork; `SharedSpace` lets the threads
  of a process run in one space while any of them may change it.
* `user::run`, which returns on a syscall or fault with an
  architecture-neutral `Exit`. FPU/SIMD state, TLS (FS base, TPIDR_EL0
  or `tp`) and the address space are saved across preemption from user
  mode.
* **Device enumeration** (`sbf/src/pci.rs`, `sbf/src/acpi.rs`): PCI
  configuration space through ECAM (device tree `pci-host-ecam-generic`,
  or ACPI MCFG on PCs) or the legacy 0xCF8 ports; bridges are followed,
  BARs sized, and on boards without PCI firmware (QEMU virt) assigned
  from the host bridge's window; INTx is routed through the device
  tree's `interrupt-map` or the PC firmware's interrupt line. Bus
  mastering stays off until IOMMU domains exist. ACPI tables are found
  and checked (RSDP, RSDT/XSDT, MCFG, FADT/DSDT) but AML is not run.
  The Linux personality shows the result in `/sys/bus/pci/devices`
  (vendor, device, class, irq, resource, config, uevent with MODALIAS),
  `/proc/bus/pci/devices` and `/sys/firmware/acpi/tables`.
* The initrd comes from Multiboot, the device tree's `/chosen`
  (`linux,initrd-start/end`), or `initrd=ADDR,SIZE` on the command line.

The VFS (`services/kernel/src/vfs`) is a core service, so the NT
personality can share it later.

## …and on microcontrollers without an MMU

On Sunbeam-M, the same personality has a **micro (no-MMU) variant**, the
way Linux runs on MMU-less CPUs (uClinux). `make ARCH=riscv32 linux`
boots RV32 in 4 MB of RAM and runs **unmodified BusyBox** (built NOMMU
against musl, static-PIE ELF32) in U-mode:

* **Processes:** `vfork` (the child runs on the parent's memory, which
  comes back when it execs or exits), `execve`, `waitid`, pipes, job
  control and Ctrl-C, signals with handlers, preemption. `fork` fails
  with ENOSYS, so the shell is hush, which re-execs itself through
  `/proc/self/exe` where other shells would fork.
* **Memory:** each program image, with its stack, is one region at an
  address the kernel picks, and the program relocates itself. `mmap`
  hands out whole page-aligned regions; nothing is demand-paged.
* **Isolation without an MMU:** SBF programs each process's regions into
  RISC-V PMP before entering U-mode. A child that reads kernel memory, or
  its parent's, is killed with SIGSEGV.
* **The RV32 ABI:** ILP32 structure layouts and the 64-bit-time-only
  system calls (`clock_gettime64`, `statx`, `waitid`, `mmap2`,
  `_llseek`).

`tools/micro_linux_test.py` runs 37 checks: 17 from a test `/init`, then
a BusyBox shell session (pipelines, subshells, jobs, Ctrl-C, `ps`, a musl
program using `posix_spawn`). 14–16 ms from kernel entry to the first
user instruction, 1.2 MB of the 4 MB used with the shell running, and no
memory growth over 30 vfork+exec cycles. `tools/build-micro-userland.sh`
builds musl 1.2.5 and BusyBox 1.36.1 from checksummed sources. The
personality is opt-in (`LINUX=1`), because it adds about 100 KB of code
to an MCU image. Details and limits:
[docs/sunbeam-m.md](docs/sunbeam-m.md#5-micro-linux-personality-no-mmu).

## Targets

| Target | Profile | Board (QEMU) | Kernel RAM at shell | Code | Boot to shell | Checks |
|---|---|---|---|---|---|---|
| x86-64 (PCs) | Sunbeam | PC, Multiboot, 8 MB | 352 KiB | 170 KB | ~7 ms | 15/15 + 18/18 Linux |
| AArch64 (phones) | Sunbeam | virt, GICv3, Cortex-A53, 8 MB | 300 KiB | 181 KB | ~7 ms | 15/15 + 18/18 Linux |
| RISC-V RV64 | Sunbeam | virt + OpenSBI, 8 MB | 268 KiB | 160 KB | ~7 ms | 15/15 + 18/18 Linux |
| Cortex-M4 (MCU) | Sunbeam-M | Arm MPS2 AN386 | **20 KiB** | 40 KB | ~4–10 ms | 14/14 |
| RISC-V RV32 (MCU) | Sunbeam-M | virt, M-mode, 4 MB | 73 KiB | 51 KB | ~6–8 ms | 14/14 + 37/37 micro Linux |
| **ESP32-C3** (XIAO ESP32C3, DevKitM-1) | Sunbeam-M | C3 model (Unicorn); flash image ready | 20 KiB | 41 KB | 34 ms (model) | 10/10 |
| **ESP32-S3** (XIAO ESP32S3, WROOM-1 N16R8) | Sunbeam-M | Espressif QEMU `esp32s3`; **runs on a real XIAO ESP32S3** | 68 KiB (image in SRAM) | 49 KB | ~75 ms (QEMU), 13 ms (XIAO) | 14/14 |

ESP32 boards (C3 and S3), flashing and the Xtensa port: [docs/boards/esp32.md](docs/boards/esp32.md).

All times were measured under QEMU TCG emulation, against a 500 ms
budget. On the three MMU targets, kernel RAM and code (`.text` +
`.rodata`) include the VFS and the Linux personality. On RV64, OpenSBI additionally reserves 384 KiB of RAM for itself;
the table counts only the kernel's own use.

## What runs on every target

The same source runs everywhere; only the arch backend differs:

* **Boot.** Each backend builds one platform description: from
  Multiboot on PCs, a device tree on RISC-V and AArch64, or a static
  board file on MCUs. Nothing above SBF knows which one booted it.
* **Memory.** The frame allocator covers only the RAM that exists, with
  one bit per frame. The heap grows on demand, and memory the firmware
  reserved is kept out. The device tree is reclaimed after parsing.
* **Preemptive scheduling.** Every interrupt ends with a preemption
  point. On MMU-class CPUs the switch happens on the interrupted task's
  own stack; on Cortex-M it goes through PendSV. The scheduling policy
  is a safe-Rust service: fair shares of the CPU on 64-bit systems (as
  Linux's), round robin on microcontrollers. 64-bit systems program the
  timer for the next thing due, so sleeps end on time (about 0.2 ms late
  in QEMU) instead of at the next 10 ms tick.
* **Device capabilities.** Services claim devices from the platform
  description and get a bounds-checked register window (MMIO, or port
  I/O on x86) plus an `IrqLine`. One safe console service drives the
  three UART types: 16550, PL011 and CMSDK.
* **Kernel shell.** `mem`, `ps`, `boot`, `uptime`, `spawn`, `hog`,
  `alloc`, `int3`, `about`, `panic`, `halt`, `reboot`.

## Profiles

* **Sunbeam** covers PCs, phones and RISC-V application processors. The
  full design applies: MMU isolation, personalities and foreign drivers.
* **Sunbeam-M** covers microcontrollers without an MMU. It uses the same
  SBF API and the same service crates, with smaller granules (1 KiB
  frames, 4 KiB stacks), and has no foreign drivers. Its only
  personality is the opt-in micro Linux one (RV32, PMP-isolated). See
  [docs/sunbeam-m.md](docs/sunbeam-m.md).

## Layout

```
sbf/src/                 TRUSTED - the only code allowed `unsafe`
  arch/mod.rs            the arch contract every backend implements
  arch/x86_64/           Multiboot -> long mode, GDT/IDT, PIC/PIT
  arch/aarch64/          EL1 higher half, EL0 user mode, GICv3, generic timer, PSCI
  arch/riscv/            RV64 S-mode (SBI, Sv39 higher half, U-mode) and
                         RV32 M-mode (CLINT, U-mode confined by PMP), PLIC
  arch/cortex_m/         vectors, NVIC, SysTick, PendSV, MPS2 board file
  fdt.rs                 device-tree parser (bounds-checked)
  platform.rs, io.rs     platform description, device claims, Regs
  mem/, task.rs, trap.rs frames, heap, tasks, preemption hooks
  vm.rs, vm_nommu.rs     user address spaces: page tables, or PMP regions
personalities/linux/     SAFE RUST ONLY - the Linux personality (mm_nommu.rs: micro variant)
userspace/micro/         micro personality: test /init (own tiny C runtime), musl test
                         program, BusyBox config; userspace/musl: riscv32 vfork for musl
services/kernel/         SAFE RUST ONLY - #![forbid(unsafe_code)]
  drivers/console.rs     console service; drivers/uart.rs: 16550, PL011, CMSDK
  sched.rs, shell.rs     fair and round-robin policies, kernel shell
boot/                    link crate (one function)
linker/<arch>.ld         image layout per target
tools/check_tcb.py       build gate: no unsafe outside SBF, every unsafe justified, size budget
tools/qemu_test.py       boot test, any target
tools/linux_test.py      BusyBox test (MMU targets); micro_linux_test.py: RV32 no-MMU
tools/build-micro-userland.sh, rv32-musl-cc   musl + NOMMU BusyBox for RV32
tools/build-musl.sh      musl (static and libc.so) for AArch64/RV64 test programs
drivers/halium/          the Halium layer's kernel: a vendor Android kernel (Mi 5, 3.18) as a library
docs/halium.md           Halium layer design; docs/boards/xiaomi-mi5.md: Mi 5 driver survey
tools/port.py            port a machine's drivers in one command (probe, match, carry in, build)
tools/port-drivers.py    which Linux/Android drivers a board needs (config fragments)
tools/linuxdrv_test.py   driver host test (make test-drivers)
drivers/linuxdrv/        the driver host: Linux's drivers in a process (LKL over VFIO)
docs/drivers.md          native and foreign drivers, VFIO, porting
docs/android.md          Binder and droid
compat/android/          droid (runs APKs) and the test apps, from flare
tools/build-android.sh   droid + APKs; android_test.py
personalities/nt/        NT personality: PE parser, service numbers; dlls/: Sunbeam's
                         ntdll and kernel32 (MinGW); tests/: Win32 test programs
personalities/linux/src/nt.rs  PE loader, NT objects and services (in the process layer)
docs/windows.md          Windows programs; tools/build-windows.sh, windows_test.py
docs/sunbeam-m.md        the Sunbeam-M microcontroller profile
TCB.md                   trusted computing base register
```

Trusted code: about 8,200 lines including 17 assembly files, with 312
`unsafe` sites, each with a justification (budget: 25,000 lines).
Services: about 500 lines with no `unsafe`.

## Build and test

Requires Rust 1.100 with the matching `rust-src` (core and alloc are built
from source; older releases cannot build Xtensa), `ld.lld`, `objcopy`, and
`qemu-system-{x86_64,aarch64,riscv64,riscv32,arm}`. The ESP32-S3 target
fetches its own GNU ld and QEMU (`tools/get-xtensa-tools.sh`); that QEMU
needs the SDL2, slirp, pixman and libgcrypt runtime libraries.
The initramfs needs `busybox-static` and the cross compilers for each
Linux target; the micro one needs `riscv64-unknown-elf-gcc` (its rv32imac
multilib).

```
make ARCH=aarch64           # gate + build build/aarch64/sunbeam
make ARCH=cortex-m test     # boot in QEMU and run the checks
make ARCH=riscv64 run       # interactive shell
make ARCH=aarch64 linux     # BusyBox shell on AArch64 in 8 MB
make ARCH=riscv32 linux     # micro Linux personality on RV32, no MMU, 4 MB
make ARCH=riscv32 LINUX=1   # just build build/riscv32/sunbeam-linux
make test-windows           # Win32 programs on x86-64 (needs MinGW-w64)
make test-all               # every target, BusyBox on x86-64, AArch64 and RV64,
                            # and the micro personality on RV32
```

ARCH is one of `x86_64`, `aarch64`, `riscv64`, `cortex-m`, `riscv32`,
`esp32c3`, `esp32s3`. For the ESP32 targets, `make` also produces a merged
flash image when `espflash` is installed, and `make ARCH=esp32c3 flash`
(or `esp32s3`) flashes a connected board. `esp32s3` fetches Espressif's
Xtensa binutils and QEMU on first use (`tools/get-xtensa-tools.sh`).

## Status

| Area | Status |
|---|---|
| Trusted core, safe services, boot to shell on x86-64 | done |
| RISC-V and AArch64 backends, one platform description for all | done: every architecture boots to the same shell in tests |
| Build gate: no `unsafe` outside SBF, every `unsafe` justified, size budget | done, enforced on every build |
| Linux programs (user mode, syscalls, file system, threads, dynamic linking) | done on x86-64, AArch64 and RISC-V RV64: BusyBox in 8 MB, ~20–22 ms to the first user instruction |
| Device enumeration | PCI (ECAM or ports, ACPI MCFG, device-tree routing) on PCs, ARM64 and RISC-V boards; shown in `/sys` and `/proc` |
| Android | Binder (native service) and Android apps from their APKs with droid (both from flare), in 8 MB on all three architectures ([docs/android.md](docs/android.md)) |
| Windows programs | 64-bit Win32 console programs run unmodified on x86-64: kernel PE loader, Sunbeam's ntdll and kernel32, threads, events, mutexes, files, heap ([docs/windows.md](docs/windows.md)). No SEH, CRT DLLs or GUI yet |
| Foreign drivers | Linux's own drivers in a user-mode driver host (LKL) over VFIO; kill and restart without reboot; one-command porting: the driver host's Linux first, then Android and vendor trees whose drivers are carried in and built, with a report of those that need hand porting ([docs/drivers.md](docs/drivers.md)). No DMA until IOMMU domains |
| Phones (Halium layer) | Xiaomi Mi 5 surveyed: Linux 6.12 drives 143 of its devices unchanged, charger and fuel gauge come from the msm8996 tree; Xiaomi's own Android kernel (3.18) boots as a library for camera, fingerprint and mobile data ([docs/halium.md](docs/halium.md), [Mi 5](docs/boards/xiaomi-mi5.md)). Not booted on the phone yet |
| Linux programs without an MMU (Sunbeam-M) | done on RV32 with PMP isolation: unmodified BusyBox (NOMMU, musl) in 4 MB; Cortex-M not yet |
| Machine-checked proofs of the trusted core | not yet: every `unsafe` site has a reviewed justification |
| Formally specified page tables | not yet |
| Weak-memory litmus tests | not yet |
| Own EFI boot executable | not yet (Multiboot on PCs) |

## Known limitations

Where Linux programs will notice they are not on Linux
(`userspace/linux-compat.c` tests what does work, on Linux too):

* No network interfaces: sockets are Unix domain and loopback TCP/UDP.
  Wi-Fi works inside the driver host only.
* `MAP_SHARED` of files gives a private copy (anonymous shared memory is
  shared). File times and link counts are not kept. No inotify,
  signalfd, FIFOs, ptrace, namespaces, cgroups, io_uring or kernel
  modules; `fcntl` record locks always succeed.
* Everything runs as root; files are in memory.
* Drivers are Linux's, but only those built into the driver host and
  bound to devices the board describes; each needs its firmware and
  testing on the hardware.

* One CPU per system. SMP needs per-CPU run queues; `reschedule` relies
  on a single CPU.
* The kernel's own memory has no W^X or guard pages yet (on RV64 the
  direct map is one set of RWX gigapages); task stack overflow is
  detected by a canary check on each switch.
* x86-64 still uses the legacy PIC/PIT and a fixed COM1 entry, instead
  of x2APIC and ACPI discovery.
* On Cortex-M the cycle counter starts with SysTick, so the boot chart
  misses the first ~0.1 ms of reset code.

## Next steps

1. IOMMU domains (VT-d first) so foreign drivers can use DMA (NICs,
   storage, USB, Wi-Fi); device-tree devices for the driver host.
2. NT: SEH, the CRT DLLs, then Wine's PE DLLs over Sunbeam's ntdll.
   Android's memfd/dma-buf heaps, then ART.
3. A network path from the driver host's stack to programs; execve from a multithreaded
   process, and more of /proc and /dev.
4. Machine-checked proofs: the frame allocator and page tables first.
5. Sunbeam-M: ESP32-S3 on real hardware, then its second core and PSRAM;
   MPU/PMP stack guards, tickless idle. Micro Linux personality on Cortex-M (unprivileged Thread mode,
   MPU regions) and execute-in-place.
6. SMP bring-up.

## License

Sunbeam is licensed under the [Mozilla Public License 2.0](LICENSE).
MPL-2.0 is file-level copyleft. Running GPLv2 Linux drivers as separate
user-mode components, as planned, will need its own legal review.

The CI workflow (`.github/workflows/ci.yml`) runs `make test-all` on every
push: the build gate, all seven targets in QEMU or the C3 model, the
BusyBox test on x86-64, AArch64 and RV64, and the micro Linux test on
RV32.

