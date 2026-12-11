# Sunbeam-M on ESP32 boards

| Board | Chip | Console | Status |
|---|---|---|---|
| Seeed XIAO ESP32C3 | ESP32-C3 (RISC-V RV32IMC), 4 MB flash, 400 KB SRAM | USB-C (native USB Serial/JTAG) | **supported**: needs a first run on hardware |
| ESP32-C3 DevKitM-1 and similar | ESP32-C3 | USB-UART bridge (UART0) **and** native USB | **supported**: needs a first run on hardware |
| Seeed XIAO ESP32S3 / S3 Sense | ESP32-S3 (Xtensa LX7, dual core), 8 MB flash, 8 MB PSRAM | USB-C (native USB Serial/JTAG) | **runs on hardware** (2026-12-10): boots to the shell in 13 ms; tasks, preemption, debug exception, heap and OOM all check out |
| ESP32-S3-WROOM-1 N16R8 dev board (two USB-C) | ESP32-S3, 16 MB flash, 8 MB octal PSRAM | "UART" port (bridge to UART0) and "USB" port (native) | **supported** (QEMU-tested): needs a first run on hardware |

One image serves every ESP32-C3 board, and one every ESP32-S3 board. The
console service drives UART0 and the native USB port at the same time, so
it works on any port the board has.

## Flashing an ESP32-C3 board

You need [espflash](https://github.com/esp-rs/espflash) on your computer
(`cargo install espflash`), or any tool that can write a binary at
address 0.

**Option A, from the ELF file:**

```
espflash flash --chip esp32c3 --monitor build/esp32c3/sunbeam
```

**Option B, the ready-made full flash image** (bootloader, partition table
and Sunbeam; no Rust toolchain needed):

```
espflash write-bin 0x0 sunbeam-esp32c3-merged.bin
espflash monitor
```

esptool works too (`esptool.py --chip esp32c3 write_flash 0x0
sunbeam-esp32c3-merged.bin`), and so do browser flashers based on
esptool-js, with address 0x0.

If the board isn't detected, hold **BOOT** (on the XIAO, the small "B"
button), tap **RESET**, release BOOT, then flash again.

Expected output on the serial console (115200 baud; any baud on the native
USB port):

```
[sbf] Sunbeam-M riscv32 on ESP32-C3 (XIAO ESP32C3 / DevKitM-1) (ESP32-C3 (RV32IMC, M-mode)): 376 KiB RAM, counter 16 MHz
[svc] console: esp-uart + esp-usb-serial-jtag driver

Sunbeam-M 0.2 on riscv32 (ESP32-C3 (XIAO ESP32C3 / DevKitM-1)) - type 'help'
sunbeam>
```

Try `about`, `mem`, `ps`, `spawn 3`, `hog 1000` followed by `echo hi`,
`boot`, and `reboot`.

**If it doesn't reach the prompt**, copy everything `espflash monitor`
prints from reset onward. The ROM and bootloader lines before `[sbf]`
show where it stopped.

## How the ESP32-C3 port works

* **Boot:** ROM → ESP-IDF 2nd-stage bootloader (bundled by espflash) →
  `_start` in flash-mapped code at 0x4200_0100. The image carries an
  `esp_app_desc_t` in `.flash.appdesc`, as the bootloader expects.
* **Memory:** code runs from flash through the cache; data, heap and
  stacks live in internal SRAM 0x3FC8_0000–0x3FCD_E000 (376 KiB). The top
  of SRAM is left to the ROM.
* **Watchdogs:** the bootloader leaves the RTC, super and TIMG0
  watchdogs armed, so Sunbeam disables them at entry. A kernel watchdog
  service that feeds them is planned.
* **Interrupts:** the interrupt matrix maps each source to a CPU line;
  traps use vectored mode. SYSTIMER target 0 provides the 100 Hz tick,
  and its 16 MHz counter is the cycle counter.
* **Atomics:** the C3 has no "A" extension. On this single-core chip, SBF
  emulates atomic read-modify-write by masking interrupts around loads and
  stores (`sbf/src/atomic.rs`).
* **Drivers (safe Rust, `services/kernel/src/drivers/uart.rs`):**
  Espressif UART and USB Serial/JTAG. The USB driver drops output when no
  host is reading, rather than blocking the kernel.

Register offsets were checked against Espressif's `esp32c3` PAC (0.35) and
`esp-hal` (1.3).

## Testing without hardware

`make ARCH=esp32c3 test` runs the kernel ELF on a model of the C3
(`tools/esp32c3_sim.py`): a Unicorn RISC-V CPU plus models of UART0, USB
Serial/JTAG, SYSTIMER and the interrupt matrix. All 10 checks pass,
including preemption, sleep and wake, the debug exception and
out-of-memory. The model leaves out the ROM, the bootloader, the flash
cache and the clock tree, so the first run on a real board is still the
real test.

## ESP32-S3 (Xtensa)

```
make ARCH=esp32s3            # build/esp32s3/sunbeam
make ARCH=esp32s3 test       # 14 checks in Espressif's QEMU (real SoC model)
make ARCH=esp32s3 flash      # espflash flash --chip esp32s3 --monitor
```

The first build runs `tools/get-xtensa-tools.sh`. It fetches two pinned,
SHA-256-checked releases from Espressif's GitHub into `build/deps`: the
`xtensa-esp-elf` binutils (for GNU ld; `ld.lld` cannot link Xtensa) and
Espressif's QEMU fork. The compiler is ordinary rustc: its LLVM includes
the Xtensa backend, so no `espup` toolchain fork is needed.

Flashing works as on the C3, with `--chip esp32s3`. On the WROOM-1 N16R8
board, either USB-C port works. On the XIAO ESP32S3, hold **B** (BOOT)
while plugging in if the port isn't detected.

**With esptool instead of espflash** (for example, ESP-IDF's or Arduino's
esptool on Windows, port COM3): convert the ELF, then write it with any
ESP32-S3 2nd-stage bootloader and a partition table that has a factory
app at 0x10000:

```
esptool --chip esp32s3 elf2image --flash_mode dio --flash_freq 80m --flash_size 8MB -o sunbeam.bin build/esp32s3/sunbeam
esptool --chip esp32s3 --port COM3 write_flash --flash_mode keep 0x0 bootloader.bin 0x8000 partitions.bin 0x10000 sunbeam.bin
```

Then connect any serial terminal to the port (PuTTY, `idf.py monitor`,
`python -m serial.tools.miniterm COM3 115200`) and press Enter. The
`[sbf]` banner goes only to UART0. The XIAO has no USB-UART bridge, so on
the USB port output starts at the `[svc] console` line.

Expected output:

```
[sbf] Sunbeam-M xtensa on ESP32-S3 (XIAO ESP32S3 / WROOM-1 DevKit) (ESP32-S3 Xtensa LX7, core 0): 332 KiB RAM, counter 16 MHz
[svc] console: esp-uart + esp-usb-serial-jtag driver

Sunbeam-M 0.2 on xtensa (ESP32-S3 (XIAO ESP32S3 / WROOM-1 DevKit)) - type 'help'
sunbeam>
```

### How the ESP32-S3 port works

* **ABI: CALL0.** Upstream LLVM has no `esp32s3` CPU and no windowed
  calling convention, so all kernel code uses the CALL0 ABI. That also
  simplifies the kernel: `PS.WOE` stays 0, window overflow and underflow
  never happen, and a context switch saves only `a0` and `a12`–`a15`.
  The Makefile names the core's ISA options explicitly (`KFLAGS_esp32s3`).
  rustc warns that `windowed` should be enabled for this target; those
  warnings are expected.
* **Boot:** ROM → ESP-IDF 2nd-stage bootloader → `_start` in IRAM. The
  kernel runs from RAM: the bootloader copies it into internal SRAM, so
  Sunbeam needs no flash cache or MMU setup. Core 1 stays parked. The
  bootloader has no RAM-only app path, though. It always maps a DROM and
  an IROM flash segment, and aborts in `mmu_hal_map_region` if either is
  missing. So the image carries two tiny ones: the app descriptor (DROM)
  and an unused marker (IROM), on separate 64 KiB MMU pages. The QEMU
  test uses `-kernel` and skips the bootloader, so it cannot catch this.
  Booting a merged flash image in the same QEMU (`-drive
  file=merged.bin,if=mtd,format=raw`) does run the bootloader.
* **Memory:** SRAM1 appears twice, as IRAM at 0x4037_8000 and as DRAM at
  0x3FC8_8000. Code goes into IRAM, and data starts in DRAM just above the
  code's alias (`linker/esp32s3.ld`). SBF manages 0x3FC8_8000–0x3FCD_B000
  (332 KiB), and the image is counted as reserved. The loaded image must
  stay below 0x3FCC_A000, where the bootloader is running while it loads
  us; the linker checks this. The kernel image uses 62 KiB of SRAM (49 KB
  of it code) because, unlike the C3, the code is not executed from flash.
* **Exceptions and interrupts:** `VECBASE` points at the table in
  `entry.s`. All level-1 exceptions and interrupts enter through the User
  vector (`PS.UM=1`). The handler saves a 96-byte frame on the task stack,
  leaves exception mode with `INTLEVEL=3`, and calls Rust. Preemption
  switches tasks inline, as on RISC-V. The interrupt matrix maps sources
  to the 12 level-1, level-triggered CPU lines, and parks unused sources
  on line 6, an internal line (as ESP-IDF does). `SYSCALL` is the
  resumable debug exception, because `BREAK` needs a debugger attached.
* **Atomics:** native, with `S32C1I`. `ATOMCTL` is set to 0x29 at entry;
  the reset value traps on atomics to uncached memory such as internal SRAM.
* **Shared with the C3** (`sbf/src/arch/esp_common.rs`, plus
  `riscv/console.rs`): SYSTIMER (16 MHz counter and 100 Hz tick), the
  app descriptor, the early UART console, and the safe-Rust UART and USB
  Serial/JTAG drivers. Only base addresses and interrupt-source numbers
  differ (UART0 27, SYSTIMER target 0 57, USB Serial/JTAG 96). They were
  checked against Espressif's `esp32s3` PAC (0.38).

### Still to do on the S3

1. A first run on the WROOM-1 N16R8 board (the XIAO runs).
2. A flash-boot QEMU test (bootloader + partition table + app) in
   `make test`, so that bootloader regressions are caught without a board.
3. The second core (SMP), and the octal PSRAM (8 MB) on the N16R8 and
   XIAO S3, through the cache and MMU.
4. Execute-in-place from flash, which would free about 49 KB of SRAM.
5. A watchdog service. As on the C3, the watchdogs are switched off at
   entry.
