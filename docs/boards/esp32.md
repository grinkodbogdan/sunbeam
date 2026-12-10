# Sunbeam-M on ESP32 boards

| Board | Chip | Console | Status |
|---|---|---|---|
| Seeed XIAO ESP32C3 | ESP32-C3 (RISC-V RV32IMC), 4 MB flash, 400 KB SRAM | USB-C (native USB Serial/JTAG) | **supported**: needs a first run on hardware |
| ESP32-C3 DevKitM-1 and similar | ESP32-C3 | USB-UART bridge (UART0) **and** native USB | **supported**: needs a first run on hardware |
| Seeed XIAO ESP32S3 / S3 Sense | ESP32-S3 (Xtensa LX7, dual core), 8 MB flash, 8 MB PSRAM | USB-C (native USB Serial/JTAG) | planned: needs the Xtensa backend |
| ESP32-S3-WROOM-1 N16R8 dev board (two USB-C) | ESP32-S3, 16 MB flash, 8 MB octal PSRAM | "UART" port (bridge to UART0) and "USB" port (native) | planned: needs the Xtensa backend |

One image serves every ESP32-C3 board. The console service drives UART0
and the native USB port at the same time, so it works on any port the
board has.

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

## ESP32-S3: what is missing

The ESP32-S3 uses Xtensa LX7 cores, a sixth architecture for SBF. It
needs:

1. **A toolchain.** Upstream Rust/LLVM knows generic Xtensa but not the
   ESP32-S3 CPU, and `ld.lld` cannot link Xtensa. Espressif's toolchain
   (`cargo install espup && espup install`) provides both.
2. **An Xtensa arch backend.** It must handle the windowed-register ABI
   (spilling register windows on context switch), level-based interrupt
   vectors, the CCOUNT/CCOMPARE timer, and the S3 interrupt matrix.
3. **Board files** for the XIAO ESP32S3 and the WROOM-1 N16R8 board. The
   UART and USB Serial/JTAG drivers are already shared with the C3.
4. **Later:** the second core (SMP) and the octal PSRAM on N16R8 and
   XIAO S3 boards.
