# Drivers: native, and Linux's own

Sunbeam drives hardware in two ways (spec section 6).

* **Native drivers** are safe Rust services in the kernel: the console
  UARTs today, the boot path later (DRV-3).
* **Foreign drivers** are Linux's own drivers, unmodified, running in a
  user process: the **driver host**. The process gets only the devices
  the machine owner gives away, and it can crash and be restarted
  without a reboot (DRV-1, DRV-2).

## Finding the hardware

At boot SBF enumerates PCI (`sbf/src/pci.rs`): ECAM from the device
tree (`pci-host-ecam-generic`) or ACPI MCFG, or the PC's configuration
ports. It sizes BARs, assigns them where no firmware did (QEMU virt),
and routes INTx (device tree `interrupt-map`, or the PC firmware's
interrupt line). Device-tree devices are in the platform description
already. The Linux personality shows all of it as Linux does:
`/sys/bus/pci/devices/*` (with `uevent` and `MODALIAS`),
`/proc/bus/pci/devices` and `/sys/firmware/acpi/tables`.

## Giving a device away: VFIO

The boot argument `vfio=0000:00:06.0,...` lists PCI functions that user
processes may own. Each becomes an IOMMU group with `/dev/vfio/N`, and
`/sys/bus/pci/devices/<slot>/iommu_group` points at it, so any VFIO user
works unchanged: LKL's VFIO backend, DPDK, `userspace/vfio-test.c`.

| VFIO | Sunbeam |
|---|---|
| configuration space (pread/pwrite) | `PciClaim::config_read/write`: BARs emulated (sizing works, they never move); bus mastering refused; MSI/MSI-X capabilities and extended space read-only |
| BARs | mmap of whole-page memory BARs (uncached, never executable); smaller BARs and I/O BARs through pread/pwrite |
| INTx | an eventfd, automasked until the owner unmasks |
| DMA (`VFIO_IOMMU_MAP_DMA`) | accepted but unused: without IOMMU domains a device can never master the bus (HW-4), so DMA drivers fail safely |

The claim lives as long as any descriptor or mapping of the device.
When the owner dies, the device is quiesced (INTx off, no DMA) and can
be given out again.

## The driver host

`drivers/linuxdrv` builds `linuxdrv`: Linux 6.12 as a library (LKL,
github.com/lkl/linux) with LKL's VFIO PCI backend, linked into one static
program (after flare's `compat/linux/linuxdrv`). It starts Linux with the
device, Linux probes it with its own driver, and `linuxdrv` reports which
driver bound.

```
sunbeam:~# linuxdrv 0000:00:06.0
linuxdrv: starting Linux 6.12 (LKL) with 24 MiB for 0000:00:06.0
linux: [    0.385565] i6300ESB timer 0000:00:00.0: initialized. heartbeat=30 sec (nowayout=0)
linuxdrv: 0000:00:06.0 [0x8086:0x25ab] bound to Linux driver "i6300ESB timer"
linuxdrv: watchdog: timeout 30 s, set to 20 s (ok), keepalive ok
```

`make test-drivers` builds it and runs `tools/linuxdrv_test.py`: the
driver binds, drives the watchdog through Linux's watchdog API, is killed
with `kill -9` while it owns the device, and binds again when restarted.

## Porting a machine in one command: `tools/port.py`

```
tools/port.py --name pc --qemu x86_64 --qemu-device edu,addr=0x5 \
    --tree android=~/android-common --tree vendor=~/vendor-kernel --build
tools/port.py --name phone --pci-file pci.txt --dtb phone.dtb --tree vendor=~/vendor-modules --build
make test-port               # the whole loop on QEMU's PC, then boot and bind
```

1. **Hardware.** `--qemu` boots Sunbeam with the machine's devices and
   reads `/proc/bus/pci/devices` from its shell, plus the device tree QEMU
   generates on ARM and RISC-V. For a real board, give Sunbeam's own
   `/proc/bus/pci/devices` (`--pci-file`) and/or the board's `--dtb`.
   `--only` limits the port to some PCI slots.
2. **Drivers, best source first.** For each device, `tools/port-drivers.py`
   (below) looks first in the driver host's own kernel (Linux 6.12). A
   driver found there is built unchanged. After that it tries each
   `--tree` in the order given: a newer mainline, Android common, a vendor
   kernel, or an out-of-tree vendor module repository (`Kbuild` with
   `obj-m`, the way Android device trees ship their `.ko` files).
3. **Carry-in.** A driver found only in another tree, usually an Android
   vendor driver, is copied with its directory's sources and headers into
   an overlay (`drivers/sbport` in the driver host's kernel). The overlay
   gets a generated Makefile, including any composite objects. The
   driver's own option is defined for its code, and its Kconfig
   dependencies, followed transitively through `depends on` and enclosing
   `if` blocks, go into the board's config fragment.
4. **Build with triage** (`--build`). The driver host is built from a
   copy of its kernel tree (`build/deps/lkl-port`) with the fragment and
   the overlay. Only what changed is rebuilt: about 20 s to 2.5 min after
   the first build. Each carried driver is first compiled on its own. A
   driver that does not build against 6.12 is left out, and the
   compiler's errors are reported next to it. That driver is the one that
   needs hand porting. Finally the driver host goes into the initramfs.

Output, in `build/port/NAME`: `PORT.txt` (the summary), `report.json`,
`config-board`, `overlay/`, `linuxdrv` and `initramfs.cpio`.

On QEMU's PC (`make test-port`):

```
  0028 [1234:11e8]  CONFIG_VENDOR_EDU_ACCEL from vendor: drivers/misc/edu/edu_accel.c - carried in, builds
  0030 [8086:25ab]  CONFIG_I6300ESB_WDT (Linux 6.12, unchanged)
  0038 [1b36:0005]  CONFIG_VENDOR_LEGACY_TESTDEV from vendor: ... - carried in, needs hand porting:
      legacy_testdev.c:16:16: error: implicit declaration of function 'pci_set_dma_mask'
```

The test then boots the result. The vendor accelerator driver binds
through VFIO and drives its device (ID, liveness and factorial unit).
Linux's watchdog driver binds from the same build. The device whose
driver was left out is reported as having no driver. The vendor trees in
this test are fixtures (`tools/tests/port-drivers/android-vendor`,
`vendor-modules`).

## Device-tree boards: the board's own devices

Phones and ARM boards describe their hardware in a device tree, not on a
PCI bus. The driver host takes the whole board from that tree:

* **`/dev/sunbeam-hw`** (kernel booted with `hw=1`, `personalities/linux/src/hwdev.rs`):
  * `read` gives the board's device tree, as the firmware passed it;
  * `SBHW_MAP` + `mmap` give a register window;
  * `SBHW_IRQ` forwards an interrupt line to an eventfd. The line stays
    masked after each interrupt until `SBHW_IRQ_MASK` unmasks it.

  The kernel (`sbf/src/hw.rs`) refuses RAM, the interrupt controller,
  PCI configuration space and the devices it uses itself. It does hand
  out firmware's no-map carve-outs, such as Qualcomm's shared memory.
  Ranges the kernel only borrows, like the boot display controller, are
  handed over: the console stops drawing there. Everything is released
  when the driver host closes the file or dies.
* **Linux with Sunbeam's device-tree patch**
  (`drivers/linuxdrv/lkl/sunbeam-dt.patch`): LKL unflattens the board's
  tree and populates its devices as on that board. The board's GIC or
  PLIC node is matched by a host interrupt controller (`hostirq.c`).
  Interrupts requested by drivers are forwarded by the host, and end of
  interrupt unmasks the line. Interrupt controllers inside the tree
  (GPIO, PMIC) work as usual, chained to the forwarded lines.
* **`linuxdrv --dt`** connects the two (`drivers/linuxdrv/dthost.c`).
  It reports what bound and shows input events.

Nothing in this is board-specific. A board port is its device tree (which
the firmware already passes) plus a configuration with its drivers
(`tools/port.py --arch arm64 --dtb ...`).

```
make test-hw         # /dev/sunbeam-hw on QEMU virt: windows, refusals, an interrupt
make test-dthost     # ARM64 driver host on QEMU virt's tree: PL061 GPIO, gpio-keys,
                     # PL031 RTC bind; the power key arrives as KEY_POWER
```

## The matcher: `tools/port-drivers.py`

```
tools/port-drivers.py --dtb board.dtb --pci-file proc_bus_pci_devices \
    --tree mainline=~/linux --tree android=~/vendor-kernel --out build/port
```

The tool indexes every driver's match tables in each tree:

* `of_device_id` compatibles and early-boot `*_DECLARE` compatibles,
* AMBA drivers and SLIMbus devices (`slimMMM,PPP` against
  `slim_device_id`),
* PCI ids, including drivers' own wrapper macros, raw `{ 0x8086, 0x7010 }`
  and `.vendor =`/`.device =` table entries, and ids defined in the
  driver's own headers.

It resolves each driver file to its Kconfig option through the Makefiles,
composite objects and parent Makefiles that name a subdirectory's files
included. For every device it takes the first tree
that drives it. Test and self-test code (`*_UNITTEST`, KUnit) is never
picked. It writes one config fragment per tree, with each option's
dependencies, and reports the devices nothing drives.

Indexes are cached per tree. The cache key is the tree's git HEAD when
the tree is a clean, whole checkout, and its file times otherwise.
Against Linux 6.12 and QEMU's ARM64 virt machine plus a PC's PCI devices,
it finds drivers for 47 of 49 devices in about 3 seconds.
`tools/port_drivers_test.py` checks the logic on fixture trees, including
the overlay that `port.py` generates.

## Not yet

* IOMMU domains (VT-d, SMMUv3, RISC-V IOMMU): until then no foreign
  driver can use DMA, which rules out NICs, storage and GPUs. MSI waits
  for the same reason.
* One device per LKL instance (LKL's VFIO host bridge takes one).
* Carried-in drivers are built into the driver host. Loading a vendor's
  prebuilt `.ko` against Android's GKI ABI would need a GKI-compatible
  driver host kernel. Ported drivers are built from source.
* Device-tree (platform) devices for the driver host: MMIO regions and
  interrupts of non-PCI devices, as flare's `/dev/flarehw` gives them.
* The driver host is tested on x86-64; ARM64 and RISC-V need LKL built
  for them (flare's build does ARM64).
