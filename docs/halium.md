# The Halium layer: a phone's own Android drivers on Sunbeam

Halium runs a phone's vendor Android kernel and HALs underneath a Linux
userland. Sunbeam does the same thing, inside its own model. For the
parts of a phone that mainline Linux cannot drive, the **vendor's own
kernel runs as a library in a driver host**, unchanged, with the vendor
device tree. **Android's vendor HALs** run on the Android personality and
talk to it.

```
   Sunbeam programs, Android apps (droid), vendor HALs (bionic, Binder)
        |  /dev nodes forwarded by the driver hosts
   +----------------------------+   +-------------------------------------+
   | driver host: Linux 6.12    |   | Halium driver host: vendor kernel   |
   | mainline + msm8996-mainline|   | (Xiaomi 3.18) as a library, own DT  |
   | drivers (tools/port.py)    |   | camera, fingerprint, IPA, fallbacks |
   +-------------+--------------+   +------------------+------------------+
                 |   VFIO: MMIO, interrupts, DMA (SMMU), SCM calls          |
   +-------------+-------------------------------------+------------------+
   | SBF: claims each device for exactly one host; nothing else shares it |
   +----------------------------------------------------------------------+
```

## Which host gets a device

`tools/port.py` decides once per board:

1. If Linux 6.12 or the community 6.12 tree drives the device, it goes to
   the 6.12 host.
2. Otherwise it goes to the Halium host, whose drivers are the vendor's
   unchanged.
3. A device can be moved by hand, for example when a mainline driver
   misbehaves on that phone.

Each device is claimed by exactly one host. SBF enforces this.

For the Xiaomi Mi 5, `docs/boards/xiaomi-mi5.md` has the split. Almost
everything goes to 6.12. Camera, fingerprint and mobile data (IPA v3.0)
go to the Halium host.

## The vendor kernel as a library

LKL is the "Linux as a library" architecture. It is available for any
kernel version, so Sunbeam builds LKL as it was for Linux 4.3
(`lkl/linux` at `bc16e5b7`), moved down to the vendor's 3.18:

* `arch/lkl` and `tools/lkl` from that revision, plus one generic hook in
  `init/main.c`.
* 3.18 adaptations:
  * `thread_info` keeps `exec_domain` and `restart_block`;
  * the clock event uses `set_mode()`;
  * the generic `ioremap()` gives way to the host's (device BARs);
  * `asm/hash.h`, `pte_file()` and `cpu_relax_lowlatency()`.
* Vendor fixups:
  * Qualcomm calls `get_dma_ops()` and uses CMA without guards;
  * Xiaomi's core changes include ARM headers (`smp_plat.h`, `wfi()`);
  * `TIF_MM_RELEASED`.
* Built with GCC 9, which still accepts 3.18; the header installer was
  moved to Python 3.

Status: Xiaomi's Mi 5 kernel (3.18.20) builds as a library and boots in a
process: `make halium` (`drivers/halium/build.sh`, `lkl-3.18.patch`)
prints `Linux version 3.18.20+` and passes LKL's syscall tests (files,
directories, timers, `getdents64`). Mounting a disk does not work yet:
the 2015 test's virtio disk path doesn't attach on 3.18.
The vendor drivers themselves come next. They expect an ARM64
environment (cache maintenance, `scm_call()`, ION, the MSM IOMMU). The
Halium host provides that environment as a thin layer, mapping each
piece onto Sunbeam services:

| The vendor drivers expect | The Halium host provides it with |
|---|---|
| MMIO, interrupts | VFIO claims of the device-tree nodes (as for PCI today) |
| DMA, ION, IOMMU | SMMU domains from SBF, so a host's DMA reaches only its own buffers |
| `scm_call()` (TrustZone) | an SBF service that forwards only allow-listed SCM calls for that device |
| Clocks, regulators, RPM | the 6.12 host owns them; the Halium host asks it (a small IPC protocol) |
| Firmware (`/firmware`, `/vendor/firmware`) | files from the phone's own partitions |

## Vendor HALs

The vendor HALs are the camera provider, fingerprint, IMS and RIL. They
are bionic ARM64 programs and libraries. On Sunbeam they run on the
Android personality:

* Binder is already there.
* bionic's linker is an ordinary ELF interpreter.
* Their `/dev` nodes come from the driver hosts: the Halium host exports
  its character devices to Sunbeam processes. That bridge is the same
  for both hosts.

Apps and Sunbeam programs talk to the HALs over Binder, as on Android.

## Order of work

1. Vendor kernel as a library: **done** (boots, serves syscalls).
2. Device-tree devices in the driver host, for both 6.12 and 3.18.
3. `/dev` export from driver hosts to Sunbeam processes.
4. ARM64 LKL builds (Sunbeam runs the hosts on the phone's own CPU).
5. SMMU domains and the SCM forwarding service in SBF.
6. The Halium host's ARM64 environment layer, driver by driver: camera
   (CCI, CSID, CSIPHY, VFE, CPP, sensors), then fingerprint, then IPA.
7. Vendor HALs on the Android personality.
