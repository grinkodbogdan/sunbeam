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

## Porting a board: `tools/port-drivers.py`

The fast path to a new board or phone: give the tool the hardware and
kernel trees in order of preference.

```
tools/port-drivers.py --dtb board.dtb --pci-file proc_bus_pci_devices \
    --tree mainline=~/linux --tree android=~/vendor-kernel --out build/port
```

It indexes every driver's match tables in each tree (`of_device_id`
compatibles, early-boot `*_DECLARE` compatibles, AMBA drivers, PCI ids
including drivers' own wrapper macros), resolves each driver file to its
Kconfig option through the Makefiles (composite objects included), and
for every device takes the first tree that drives it: **mainline first,
then the Android (common or vendor) kernel** for what mainline lacks. It
writes one config fragment per tree, with the options' `depends on`
symbols, and reports the devices nothing drives. Against Linux 6.12 and
QEMU's ARM64 virt machine plus a PC's PCI devices it finds drivers for
47 of 49 devices in about 3 seconds (the other two are QEMU's test
device and the board node itself). `tools/port_drivers_test.py` checks
the mainline-first, Android-fallback logic on two fixture trees.

The fragments go into the driver host's configuration
(`drivers/linuxdrv/config-qemu` is this machine's); a vendor tree is
built as a second driver host from that tree.

## Not yet

* IOMMU domains (VT-d, SMMUv3, RISC-V IOMMU): until then no foreign
  driver can use DMA, which rules out NICs, storage and GPUs. MSI waits
  for the same reason.
* One device per LKL instance (LKL's VFIO host bridge takes one).
* Device-tree (platform) devices for the driver host: MMIO regions and
  interrupts of non-PCI devices, as flare's `/dev/flarehw` gives them.
* The driver host is tested on x86-64; ARM64 and RISC-V need LKL built
  for them (flare's build does ARM64).
