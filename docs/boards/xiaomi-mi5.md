# Xiaomi Mi 5 (gemini, Snapdragon 820)

Status: **boot image ready for its first run on the phone**
(`make mi5` makes `build/mi5/boot.img`). In QEMU, with the phone's
memory layout and LK's load addresses, it boots to the BusyBox shell and
shows everything on the splash framebuffer (`make test-mi5`). The device
drivers (display, touch, GPU and the rest) come next; see the end of this
file.

## What LK leaves behind (and Sunbeam handles)

Found on a real Mi 5 by the earlier rpiios and DragonFly ports, and
handled in `sbf/src/arch/aarch64/msm8996.rs`:

* The APSS watchdog keeps running: stopped first thing, or the phone
  resets within seconds.
* The panel is a command-mode one: nothing drawn shows until the frame is
  sent with a "start" request (after each burst of console output).
  Address, stride and depth of LK's buffer are read back from the MDP.
* LK puts the kernel at 0x80080000 and the ramdisk at 0x82a00000
  whatever the boot image header says; a ramdisk over ~10 MB would reach
  the splash buffer at 0x83401000, so the display gets its own buffer.
* The secure firmware forbids `GICR_WAKER` (touching it hangs the CPU),
  and LK leaves the interrupt controller live with interrupts pending:
  Sunbeam quiesces it before enabling interrupts.
* Kryo's instruction cache is virtually indexed: the whole I-cache is
  invalidated when a page becomes executable.
* The console is also copied to Android's ramoops zone (0x92920000),
  which survives a warm reset.

**First try (11 December 2026):** the phone stayed on the fastboot logo.
That image lacked all of the above: it touched `GICR_WAKER` and never
refreshed the command-mode panel, so even text it drew could not appear.

**Second try:** the boot log appeared and stopped at `KERNEL PANIC:`. The
phone's own tree marks Android's ramoops zone no-map, so Sunbeam's new
fine-grained map left it unmapped, and the first write to the RAM log
faulted (and again inside the panic handler, which cut the message). The
QEMU test now uses the phone's real memory banks (the one above 4 GiB
listed first) and every carve-out of its tree; it reproduced the panic,
and passes with the zone mapped. The panic handler now collects its text
first and shows it in one piece, and a nested panic shows on the screen.

**Third try:** boots to the BusyBox prompt on the phone (photo of the
screen, 11 December 2026).

## Linux's drivers on the phone (stage 1: keys and touch)

`tools/port.py` builds the driver host for the phone from its own device
tree, the same way for any board:

```
python3 tools/port.py --name mi5 --arch arm64 --dtb build/mi5/gemini.dtb \
    --host-tree build/deps/lkl-arm64 --tree msm8996=~/msm8996-mainline \
    --include "$(grep -v '^#' boards/mi5/port-stage1.txt | tr -d '\n')" \
    --config-extra boards/mi5/config-extra --build
RAMDISK=build/port/mi5/initramfs.cpio CMDLINE="hw=1 dthost" sh tools/build-mi5.sh
```

Stage 1 (`boards/mi5/port-stage1.txt`) is the SoC base and the input
devices:
* clocks (GCC, RPM clocks over GLINK and shared memory);
* pins;
* PMICs over SPMI;
* RPM and PMIC regulators;
* the power and volume keys, the home key, and the Synaptics touchscreen
  on BLSP2 I2C 6.

It leaves out everything that needs DMA (display, GPU, UFS, USB, the
DSPs), since there are no IOMMU domains yet. Linux runs with
`clk_ignore_unused pd_ignore_unused regulator_ignore_unused`, so it
switches off nothing that the boot loader, the console or devices
without drivers depend on. With `sunbeam_nodma`, I2C uses PIO.

With `hw=1 dthost` the image starts the driver host at boot. Its lines
start with `linuxdrv:`:
* each Linux driver that bound to a device of the phone;
* then key presses (`key 116` power, `115` volume up, `114` volume down,
  `102` home);
* then touches (`touch x,y`).

## Trying it (nothing is written to the phone)

With the bootloader unlocked, hold Volume Down + Power to reach fastboot,
connect USB, and run:

```
fastboot boot build/mi5/boot.img
```

The screen should keep the boot splash, then turn black and show white
text: Sunbeam's boot log, ending with the BusyBox welcome and a
`sunbeam:~#` prompt. There is no input device yet, so the prompt just
sits there. Hold Power for about 10 s to reboot. If it hangs or reboots,
a photo of the screen (or how many seconds it took to reboot) is the
debug information. If the screen shows nothing new, the log is still in
RAM: hold Power until the phone restarts, `fastboot boot` TWRP for gemini,
and run `adb shell cat /sys/fs/pstore/console-ramoops-0`.

## Where each driver comes from

Drivers are taken from three sources, in this order:

1. **Linux 6.12**, the driver host's own kernel. Drivers here build
   unchanged.
2. **msm8996-mainline 6.12** (`gitlab.com/msm8996-mainline/linux`, branch
   `msm8996-stable-6.12.y`). This is the community tree for Snapdragon 820
   phones. Its drivers are carried in with `tools/port.py`. It is the same
   kernel version, so they build.
3. **Xiaomi's own Android kernel**, Linux 3.18.20
   (`github.com/MiCode/Xiaomi_Kernel_OpenSource`, branch `gemini-m-oss`).
   It covers what neither 6.12 tree drives. It runs as a second, *Halium
   layer* driver host with its own device tree (`docs/halium.md`), so its
   drivers run unchanged.

## Survey

```
tools/port-drivers.py --dtb msm8996-xiaomi-gemini.dtb \
    --tree host=build/deps/lkl --tree msm8996=~/msm8996-mainline
```

* **Mainline device tree** (`msm8996-xiaomi-gemini.dts`): 165 nodes.
  * 145 have a driver: 143 from Linux 6.12 unchanged, and 2 (charger and
    fuel gauge) from msm8996-mainline.
  * The other 20 are not devices: OPP tables, reserved memory, `syscon`
    and `sram` blocks, battery data, and CoreSight debug funnels.
* **Xiaomi's device tree** (`a1-msm8996-v3-pmi8994-mtp.dts`; `a1` is
  Xiaomi's internal name for the Mi 5): 562 nodes.
  * 486 have a driver in Xiaomi's 3.18 kernel.
  * Downstream describes the phone at a finer grain: every RPM regulator,
    CoreSight block and audio front end is its own node.

| Function | Driver | Source |
|---|---|---|
| CPU, interrupts, timers, clocks, pin control, RPM, regulators | GICv3, arch timer, GCC/MMCC 8996, RPM-SMD | Linux 6.12 |
| Storage (UFS) | `ufs-qcom` + QMP UFS PHY | Linux 6.12 |
| USB (device and host) | DWC3 + QUSB2 PHY; TUSB320 Type-C | Linux 6.12 |
| Display | MDP5 + DSI + JDI R63452 panel, WLED backlight | Linux 6.12 |
| GPU (Adreno 530) | `msm` DRM | Linux 6.12 |
| Video codec | Venus | Linux 6.12 |
| Touch | Synaptics RMI4 | Linux 6.12 |
| Wi-Fi (QCA6174 on PCIe) | PCIe host + ath10k (bound by PCI id) | Linux 6.12 |
| Bluetooth | `hci_uart` (QCA) | Linux 6.12 |
| Modem, audio DSP, sensor hub | Q6V5 MSS, PAS remoteprocs, SMEM/SMP2P/GLINK, FastRPC | Linux 6.12 |
| Audio | QDSP6 (APR, AFE, ASM, ADM) + WCD9335 over SLIMbus | Linux 6.12 |
| NFC | NXP NCI (I²C) | Linux 6.12 |
| Vibrator, IR, LEDs, power key | DRV260x, PWM IR, LPG/LP5562, PM8941 PON | Linux 6.12 |
| Thermal, ADC, RTC | TSENS, SPMI VADC, temp alarm, PM8xxx RTC | Linux 6.12 |
| Charging, fuel gauge | `qcom-smbchg`, `qcom-fg` (PMI8994) | msm8996-mainline |
| **Camera** (IMX298 rear, OV4688 front, ISP) | `msmb` camera stack, CCI, CSID, CSIPHY, CPP, sensors, flash | **Halium layer** (no mainline sensor drivers; the mainline Mi 5 device tree has no camera) |
| **Fingerprint** (FPC1020) | `fpc1020` + QSEECOM (the matching runs in a TrustZone app) | **Halium layer** |
| **Mobile data** (IPA v3.0) | `ipa3` + `rmnet_ipa` | **Halium layer** (mainline IPA starts at v3.1) |
| Speaker amplifier (TFA9890) | `tfa989x` | Linux 6.12 has the driver; the mainline Mi 5 device tree doesn't enable it yet |

If a mainline driver misbehaves on this phone, that device can be moved
to the Halium layer instead. Examples from postmarketOS: charging needs
a reboot to recovery, and Wi-Fi is unstable.

## What has to be built before it boots

1. **Boot.** An Android boot image with the device tree appended, for
   Xiaomi's bootloader.
2. **Snapdragon support in SBF:**
   * the BLSP UART console;
   * PSCI;
   * the four Kryo cores (SMP);
   * the ARM SMMU, so foreign drivers can use DMA.
3. **Driver host additions:**
   * device-tree (platform) devices;
   * one driver host for the whole SoC, not one per device;
   * LKL built for ARM64.
4. **The Halium layer:** Xiaomi's 3.18 kernel as a library, plus Android's
   vendor HALs (`docs/halium.md`).
5. **Firmware** from the phone's own partitions: modem, ADSP, SLPI, Venus,
   Adreno zap shader, Wi-Fi.

Testing on the phone needs an unlocked bootloader. A UART on the board's
test points makes the first boots much easier.
