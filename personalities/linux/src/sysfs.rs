//! /sys: the devices the kernel found, in Linux's layout, so that `lspci`,
//! udev-style tools and drivers' user-space helpers can enumerate them.
//!
//! * /sys/bus/pci/devices/DDDD:BB:DD.F/ with vendor, device, class,
//!   revision, subsystem_vendor, subsystem_device, irq, resource, config
//!   and uevent (also reachable as /sys/devices/pci0000:00/...);
//! * /sys/firmware/acpi/tables/<signature> on PCs;
//! * /proc/bus/pci/devices in the classic text format.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::pci::{BarKind, PciDevice};
use sunbeam_kernel::vfs::{self, Inode};

fn text(f: impl Fn() -> String + Send + Sync + 'static) -> Arc<Inode> {
    Inode::new_generated(Arc::new(move || f().into_bytes()))
}

fn dir(f: impl Fn() -> Vec<(String, Arc<Inode>)> + Send + Sync + 'static) -> Arc<Inode> {
    Inode::new_generated_dir(Arc::new(f))
}

/// One line per BAR (and the ROM slot): start end flags, as Linux prints.
fn resource(d: &PciDevice) -> String {
    let mut s = String::new();
    for b in d.bars.iter().take(6) {
        match b {
            Some(b) if b.base != 0 => {
                let flags: u64 = match b.kind {
                    BarKind::Io => 0x101,
                    BarKind::Mem32 => 0x40200 | if b.prefetchable { 0x2000 } else { 0 },
                    BarKind::Mem64 => 0x140204 | if b.prefetchable { 0x2000 } else { 0 },
                };
                s += &format!("0x{:016x} 0x{:016x} 0x{:016x}\n", b.base, b.base + b.size - 1, flags);
            }
            _ => s += "0x0000000000000000 0x0000000000000000 0x0000000000000000\n",
        }
    }
    s += "0x0000000000000000 0x0000000000000000 0x0000000000000000\n";
    s
}

fn uevent(d: &PciDevice) -> String {
    format!(
        "PCI_CLASS={:X}\nPCI_ID={:04X}:{:04X}\nPCI_SUBSYS_ID={:04X}:{:04X}\nPCI_SLOT_NAME={}\nMODALIAS=pci:v{:08X}d{:08X}sv{:08X}sd{:08X}bc{:02X}sc{:02X}i{:02X}\n",
        d.class,
        d.vendor,
        d.device,
        d.subsystem_vendor,
        d.subsystem_device,
        d.slot_name(),
        d.vendor,
        d.device,
        d.subsystem_vendor,
        d.subsystem_device,
        d.class >> 16,
        (d.class >> 8) & 0xFF,
        d.class & 0xFF
    )
}

fn pci_device_dir(d: PciDevice) -> Arc<Inode> {
    let d = Arc::new(d);
    dir(move || {
        let attr = |name: &str, v: String| (name.to_string(), text(move || v.clone()));
        let (bus, dev, func) = (d.bus, d.dev, d.func);
        alloc::vec![
            attr("vendor", format!("0x{:04x}\n", d.vendor)),
            attr("device", format!("0x{:04x}\n", d.device)),
            attr("class", format!("0x{:06x}\n", d.class)),
            attr("revision", format!("0x{:02x}\n", d.revision)),
            attr("subsystem_vendor", format!("0x{:04x}\n", d.subsystem_vendor)),
            attr("subsystem_device", format!("0x{:04x}\n", d.subsystem_device)),
            attr("irq", format!("{}\n", d.irq.unwrap_or(0))),
            attr("resource", resource(&d)),
            attr("uevent", uevent(&d)),
            (
                "iommu_group".to_string(),
                Inode::new_generated_link(Arc::new(move || iommu_group(bus, dev, func).into_bytes())),
            ),
            (
                "config".to_string(),
                Inode::new_generated(Arc::new(move || sbf::pci::config(bus, dev, func).map(|c| c.to_vec()).unwrap_or_default())),
            ),
        ]
    })
}

fn iommu_group(bus: u8, dev: u8, func: u8) -> String {
    #[cfg(target_pointer_width = "64")]
    if let Some(l) = crate::vfio::iommu_group_link(bus, dev, func) {
        return l;
    }
    let _ = (bus, dev, func);
    String::new()
}

fn pci_devices() -> Vec<(String, Arc<Inode>)> {
    sbf::pci::devices().into_iter().map(|d| (d.slot_name(), pci_device_dir(d))).collect()
}

/// /proc/bus/pci/devices: bus/devfn, vendor+device, irq, 7 bases, 7 sizes.
pub fn proc_pci_devices() -> String {
    let mut s = String::new();
    for d in sbf::pci::devices() {
        s += &format!("{:02x}{:02x}\t{:04x}{:04x}\t{:x}", d.bus, (d.dev << 3) | d.func, d.vendor, d.device, d.irq.unwrap_or(0));
        for b in d.bars.iter() {
            let flags = match b {
                Some(b) if b.kind == BarKind::Io => 1,
                Some(b) if b.kind == BarKind::Mem64 => 4 | if b.prefetchable { 8 } else { 0 },
                Some(b) => if b.prefetchable { 8 } else { 0 },
                None => 0,
            };
            s += &format!("\t{:x}", b.map(|b| b.base | flags).unwrap_or(0));
        }
        s += "\t0";
        for b in d.bars.iter() {
            s += &format!("\t{:x}", b.map(|b| b.size).unwrap_or(0));
        }
        s += "\t0\n";
    }
    s
}

#[cfg(target_arch = "x86_64")]
fn acpi_tables() -> Vec<(String, Arc<Inode>)> {
    sbf::acpi::tables()
        .into_iter()
        .map(|(sig, _)| {
            let name = String::from_utf8_lossy(&sig).to_string();
            (name, Inode::new_generated(Arc::new(move || sbf::acpi::table_bytes(&sig).unwrap_or_default())))
        })
        .collect()
}

fn firmware() -> Vec<(String, Arc<Inode>)> {
    #[allow(unused_mut)]
    let mut v = Vec::new();
    #[cfg(target_arch = "x86_64")]
    v.push(("acpi".to_string(), dir(|| alloc::vec![("tables".to_string(), dir(acpi_tables))])));
    v
}

fn sys_root() -> Vec<(String, Arc<Inode>)> {
    let pci_bus = || {
        dir(|| {
            alloc::vec![
                ("devices".to_string(), dir(pci_devices)),
                ("drivers".to_string(), dir(Vec::new)),
            ]
        })
    };
    alloc::vec![
        ("bus".to_string(), dir(move || alloc::vec![("pci".to_string(), pci_bus())])),
        ("devices".to_string(), dir(|| alloc::vec![("pci0000:00".to_string(), dir(pci_devices))])),
        ("class".to_string(), dir(Vec::new)),
        ("firmware".to_string(), dir(firmware)),
        ("kernel".to_string(), dir(Vec::new)),
    ]
}

pub fn mount() {
    let root = vfs::root();
    let _ = root.unlink("sys", true);
    let _ = root.link("sys", dir(sys_root));
}
