# Oxide-M: microcontroller profile

*Addendum to the Oxide OS Architecture Specification, Draft 0.1.
Status: draft. The conventions of the main spec apply (MUST/SHOULD/MAY,
numbered requirements).*

## 1. Purpose

Phones and PCs contain microcontrollers as well as application
processors: sensor hubs, power and battery controllers, touch and
fingerprint controllers, modem companions and wearables. Oxide-M brings
the Oxide programming model to them, so the same safe-Rust services and
drivers run on the phone's AArch64 application processor and on its
Cortex-M sensor hub.

Microcontrollers have no MMU, so the parts of the main spec that rely on
address-space isolation do not apply. Oxide-M keeps everything else.

## 2. What carries over and what does not

| Main spec | Oxide | Oxide-M |
|---|---|---|
| Framekernel, ARCH-1 (`forbid(unsafe_code)` outside OXF) | yes | **yes, unchanged** |
| ARCH-2/3: hardware only via OXF, function calls not IPC | yes | **yes** |
| FW-1…FW-4: sound, justified, small trusted core | yes | **yes** (one OXF codebase) |
| HW-1: one platform description | device tree / Multiboot | device tree or **static board file** |
| Kernel services (scheduler, drivers, console) | yes | **same crate, same source** |
| VmSpace, user mode, UserPtr | yes | no (no MMU) |
| Linux / Android / Windows personalities | yes | **no** |
| Foreign (Linux) drivers via DDE, IOMMU | yes | **no**: native safe-Rust drivers only |
| BOOT-4 own EFI executable | yes | n/a (reset vector) |
| Boot budget 200–500 ms | yes | **≤ 50 ms** reset to shell (M-9) |

## 3. Requirements

**M-1** Oxide-M MUST be built from the same OXF generic core and the same
service crates as Oxide. Profile differences MUST be expressed only through
`oxf::profile` constants and the arch backend.

**M-2** Supported CPUs MUST have compare-and-swap atomics: ARMv7-M
(Cortex-M3/M4/M7), ARMv8-M Mainline (Cortex-M33/M55), and RV32 with the A
extension. ARMv6-M (Cortex-M0/M0+) is out of scope until OXF has a
critical-section atomic fallback.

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

**M-8** Applications in the first version are safe-Rust tasks linked into
the image. Separately loaded, MPU-isolated application images MAY follow.

**M-9** Reset to shell (or first application) MUST be at most 50 ms.

**M-10** Idle MUST use WFI. Tickless idle (programming the next deadline
instead of a fixed tick) SHOULD follow for battery-powered devices.

## 4. Current implementation

| Target | Board (QEMU) | Kernel RAM after boot | Code (flash) | Boot to shell |
|---|---|---|---|---|
| Cortex-M4 (thumbv7em) | Arm MPS2 AN386 | **20 KiB** | 39 KB | ~4–10 ms |
| RV32IMAC, M-mode | virt (`-bios none`) | **69 KiB** | 48 KB | ~6–8 ms |

Both pass the same 14 automated checks as the full profile: preemption,
sleep and wake, reaping, heap growth, clean out-of-memory, the debug
exception, panic, and halt. The only exception is the 8 MB check, which
does not apply to MCUs.

## 5. Open questions

1. First real boards: which phone or wearable MCUs matter first (e.g.
   STM32 or nRF52 on Cortex-M4/M33, ESP32-C3 on RV32)? Each needs a board
   file and, where it differs, a UART driver.
2. TrustZone-M on Cortex-M33: should Oxide-M run in the non-secure world,
   or own the secure side?
3. How should the application processor and the MCU talk to each other
   (shared-memory mailbox, RPMsg-style)? This should be one OXF API on
   both sides.
4. Execute-in-place from flash on real parts: are the linker-script and
   board-file conventions enough as they are?
