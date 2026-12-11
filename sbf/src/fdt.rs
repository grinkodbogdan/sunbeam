//! Flattened device tree reader (TRUSTED: the input is firmware data).
//!
//! Parses once at boot into the platform description (HW-1, BOOT-3). All
//! reads go through a bounds-checked byte slice; malformed input stops the
//! walk rather than reading out of range. Planned: replace with a
//! verified Low* parser (spec section 4).

use crate::platform::{BootData, DeviceDesc, DeviceKind, MemKind, PciHost, PowerOff, RegSpace, MAX_PCI_IMAP};

const MAGIC: u32 = 0xD00D_FEED;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;
const MAX_DEPTH: usize = 12;

pub(crate) struct Fdt<'a> {
    data: &'a [u8],
}

fn be32(d: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(off..off + 4)?.try_into().ok()?))
}

fn cells(d: &[u8], off: usize, n: u32) -> Option<u64> {
    let mut v: u64 = 0;
    for i in 0..n as usize {
        v = (v << 32) | be32(d, off + 4 * i)? as u64;
    }
    Some(v)
}

fn cstr(d: &[u8]) -> &[u8] {
    let end = d.iter().position(|&b| b == 0).unwrap_or(d.len());
    &d[..end]
}

fn compat_has(list: &[u8], name: &[u8]) -> bool {
    list.split(|&b| b == 0).any(|s| s == name)
}

#[derive(Clone, Copy, Default)]
struct Node<'a> {
    name: &'a [u8],
    compatible: &'a [u8],
    reg: &'a [u8],
    interrupts: &'a [u8],
    device_type: &'a [u8],
    status: &'a [u8],
    method: &'a [u8],
    bootargs: &'a [u8],
    initrd_start: &'a [u8],
    initrd_end: &'a [u8],
    ranges: &'a [u8],
    interrupt_map: &'a [u8],
    interrupt_map_mask: &'a [u8],
    bus_range: &'a [u8],
    timebase: u32,
    reg_shift: u32,
    fb_width: u32,
    fb_height: u32,
    fb_stride: u32,
    fb_format: &'a [u8],
    no_map: bool,
    model: &'a [u8],
    addr_cells: u32,
    size_cells: u32,
}

impl<'a> Fdt<'a> {
    /// # Safety
    /// `addr` must point to readable memory; at most `totalsize` bytes
    /// (capped at 1 MiB) are read.
    pub(crate) unsafe fn from_addr(addr: usize) -> Option<Fdt<'static>> {
        if addr == 0 || addr % 4 != 0 {
            return None;
        }
        // SAFETY: caller guarantees the header is readable.
        let addr = crate::mem::phys_to_virt(addr);
        let hdr = unsafe { core::slice::from_raw_parts(addr as *const u8, 8) };
        if be32(hdr, 0)? != MAGIC {
            return None;
        }
        let size = be32(hdr, 4)? as usize;
        if !(40..=1 << 20).contains(&size) {
            return None;
        }
        // SAFETY: firmware placed a `size`-byte blob here (header checked).
        Some(Fdt { data: unsafe { core::slice::from_raw_parts(addr as *const u8, size) } })
    }

    /// Fills memory, reserved ranges, devices and boot arguments.
    pub(crate) fn fill(&self, b: &mut BootData) -> Option<()> {
        let d = self.data;
        let off_struct = be32(d, 8)? as usize;
        let off_strings = be32(d, 12)? as usize;
        let off_rsv = be32(d, 16)? as usize;

        // The part of the blob in use is kept for driver hosts (QEMU pads
        // it to 1 MiB; the padding is reclaimed).
        let used = [(off_struct, be32(d, 36)?), (off_strings, be32(d, 32)?)]
            .iter()
            .map(|&(o, l)| o + l as usize)
            .max()
            .unwrap_or(d.len())
            .min(d.len());
        let pa = (d.as_ptr() as usize - crate::arch::PHYS_OFFSET) as u64;
        b.dtb = (pa, used as u64);
        b.add_reserved(pa, used as u64);
        let mut r = off_rsv;
        loop {
            let (a, s) = (cells(d, r, 2)?, cells(d, r + 8, 2)?);
            if a == 0 && s == 0 {
                break;
            }
            b.add_reserved(a, s);
            r += 16;
        }

        let mut stack = [Node::default(); MAX_DEPTH];
        let mut depth = 0usize;
        let mut off = off_struct;
        loop {
            let tok = be32(d, off)?;
            off += 4;
            match tok {
                BEGIN_NODE => {
                    let name = cstr(d.get(off..)?);
                    off = (off + name.len() + 1 + 3) & !3;
                    if depth >= MAX_DEPTH {
                        return None;
                    }
                    stack[depth] = Node { name, addr_cells: 2, size_cells: 1, ..Node::default() };
                    depth += 1;
                }
                END_NODE => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                    let parent = if depth > 0 { stack[depth - 1] } else { Node { addr_cells: 2, size_cells: 1, ..Node::default() } };
                    self.process(b, &stack[depth], &parent, depth);
                }
                PROP => {
                    let len = be32(d, off)? as usize;
                    let nameoff = be32(d, off + 4)? as usize;
                    let val = d.get(off + 8..off + 8 + len)?;
                    off = (off + 8 + len + 3) & !3;
                    let pname = cstr(d.get(off_strings + nameoff..)?);
                    if depth == 0 {
                        return None;
                    }
                    let n = &mut stack[depth - 1];
                    match pname {
                        b"compatible" => n.compatible = val,
                        b"reg" => n.reg = val,
                        b"interrupts" => n.interrupts = val,
                        b"device_type" => n.device_type = cstr(val),
                        b"status" => n.status = cstr(val),
                        b"method" => n.method = cstr(val),
                        b"bootargs" => n.bootargs = cstr(val),
                        b"linux,initrd-start" => n.initrd_start = val,
                        b"linux,initrd-end" => n.initrd_end = val,
                        b"ranges" => n.ranges = val,
                        b"interrupt-map" => n.interrupt_map = val,
                        b"interrupt-map-mask" => n.interrupt_map_mask = val,
                        b"bus-range" => n.bus_range = val,
                        b"timebase-frequency" => n.timebase = be32(val, 0).unwrap_or(0),
                        b"reg-shift" => n.reg_shift = be32(val, 0).unwrap_or(0),
                        b"width" => n.fb_width = be32(val, 0).unwrap_or(0),
                        b"height" => n.fb_height = be32(val, 0).unwrap_or(0),
                        b"stride" => n.fb_stride = be32(val, 0).unwrap_or(0),
                        b"format" => n.fb_format = cstr(val),
                        b"no-map" => n.no_map = true,
                        b"model" => n.model = cstr(val),
                        b"#address-cells" => n.addr_cells = be32(val, 0).unwrap_or(2),
                        b"#size-cells" => n.size_cells = be32(val, 0).unwrap_or(1),
                        _ => {}
                    }
                }
                NOP => {}
                END => return Some(()),
                _ => return None,
            }
        }
    }

    fn reg_entries<'b>(n: &'b Node, parent: &Node) -> impl Iterator<Item = (u64, u64)> + 'b {
        let (ac, sc) = (parent.addr_cells, parent.size_cells);
        let stride = 4 * (ac + sc) as usize;
        let count = if stride == 0 { 0 } else { n.reg.len() / stride };
        (0..count).filter_map(move |i| {
            let o = i * stride;
            Some((cells(n.reg, o, ac)?, cells(n.reg, o + 4 * ac as usize, sc)?))
        })
    }

    fn irq_of(n: &Node) -> Option<u32> {
        match n.interrupts.len() {
            0 => None,
            4..=8 => be32(n.interrupts, 0),
            _ => {
                // GIC style: <type number flags>
                let (ty, num) = (be32(n.interrupts, 0)?, be32(n.interrupts, 4)?);
                Some(if ty == 1 { 16 + num } else { 32 + num })
            }
        }
    }

    /// A generic ECAM host bridge: its 32-bit memory window (`ranges`)
    /// and INTx routing (`interrupt-map`). The map's entry size depends
    /// on the interrupt controller: 3 child address cells + pin +
    /// phandle, then the parent's unit address and specifier (PLIC: 0 +
    /// 1 cells; GICv3 on QEMU virt: 2 + 3).
    fn pci_host(n: &Node, base: u64, len: u64) -> PciHost {
        let bus = |i: usize| n.bus_range.get(4 * i..4 * i + 4).and_then(|_| be32(n.bus_range, 4 * i));
        let (b0, b1) = (bus(0).unwrap_or(0) as u8, bus(1).unwrap_or(255).min(255) as u8);
        let mut host = PciHost { ecam: Some((base, len, b0, b1)), mem32: None, imap: [(0, 0, 0); MAX_PCI_IMAP], nimap: 0, imask: (0xFFFF_FFFF, 7) };
        // ranges: <flags pci.hi pci.lo  cpu(2)  size(2)>, 7 cells each
        for e in n.ranges.chunks_exact(28) {
            let flags = be32(e, 0).unwrap_or(0);
            let pci = cells(e, 4, 2).unwrap_or(0);
            let cpu = cells(e, 12, 2).unwrap_or(0);
            let size = cells(e, 20, 2).unwrap_or(0);
            if (flags >> 24) & 3 == 2 && host.mem32.is_none() {
                host.mem32 = Some((pci, cpu, size));
            }
        }
        if let (Some(mh), Some(mp)) = (be32(n.interrupt_map_mask, 0), be32(n.interrupt_map_mask, 12)) {
            host.imask = (mh, mp);
        }
        let m = n.interrupt_map;
        for (pac, pic) in [(0usize, 1usize), (2, 3), (0, 3), (1, 1)] {
            let stride = 4 * (5 + pac + pic);
            if m.is_empty() || m.len() % stride != 0 {
                continue;
            }
            // (no heap yet: the boot data is parsed before memory is set up)
            let ph = be32(m, 16);
            if m.chunks_exact(stride).any(|e| be32(e, 16) != ph) {
                continue;
            }
            for e in m.chunks_exact(stride).take(MAX_PCI_IMAP) {
                let spec = 4 * (5 + pac);
                let irq = if pic == 3 {
                    let (ty, num) = (be32(e, spec).unwrap_or(0), be32(e, spec + 4).unwrap_or(0));
                    if ty == 1 { 16 + num } else { 32 + num }
                } else {
                    be32(e, spec).unwrap_or(0)
                };
                host.imap[host.nimap] = (be32(e, 0).unwrap_or(0), be32(e, 12).unwrap_or(0), irq);
                host.nimap += 1;
            }
            break;
        }
        host
    }

    fn process(&self, b: &mut BootData, n: &Node, parent: &Node, depth: usize) {
        if n.status == b"disabled" {
            return;
        }
        if depth == 0 {
            // boards Sunbeam knows by name (the rest keep the arch default)
            if compat_has(n.compatible, b"xiaomi,gemini") {
                b.board = "Xiaomi Mi 5";
            }
            b.msm8996 = compat_has(n.compatible, b"qcom,msm8996")
                || compat_has(n.compatible, b"qcom,msm8996pro")
                || compat_has(n.compatible, b"qcom,apq8096");
            if b.msm8996 {
                b.gic_no_waker = true;
            }
            return;
        }
        if n.device_type == b"memory" {
            for (base, len) in Self::reg_entries(n, parent) {
                b.add_region(base, len, MemKind::Usable);
            }
            return;
        }
        if parent.name == b"reserved-memory" {
            for (base, len) in Self::reg_entries(n, parent) {
                b.add_reserved(base, len);
                if n.no_map && b.nnomap < b.nomap.len() {
                    b.nomap[b.nnomap] = (base, len);
                    b.nnomap += 1;
                }
            }
            return;
        }
        if depth == 1 && n.name == b"chosen" {
            b.set_cmdline(n.bootargs);
            let num = |v: &[u8]| if v.is_empty() { None } else { cells(v, 0, (v.len() / 4) as u32) };
            let range = match (num(n.initrd_start), num(n.initrd_end)) {
                (Some(s), Some(e)) => Some((s, e)),
                // Boot loaders that cannot edit the tree (QEMU's generic
                // loader): "initrd=<start>,<size>" on the command line.
                _ => cmdline_initrd(n.bootargs),
            };
            if let Some((s, e)) = range.filter(|&(s, e)| e > s) {
                b.initrd = Some((s, e));
                b.add_reserved(s, e - s);
            }
            return;
        }
        if depth == 1 && n.name == b"cpus" && n.timebase != 0 {
            b.timebase_hz = n.timebase as u64;
            return;
        }
        let c = n.compatible;
        let first_reg = Self::reg_entries(n, parent).next();
        let mmio = |kind| {
            first_reg.map(|(base, len)| DeviceDesc {
                kind,
                regs: RegSpace::Mmio { base, len },
                irq: Self::irq_of(n),
                reg_shift: n.reg_shift as u8,
            })
        };
        if compat_has(c, b"simple-framebuffer") {
            let bpp = match n.fb_format {
                b"r5g6b5" => 2,
                b"r8g8b8" => 3,
                b"a8r8g8b8" | b"x8r8g8b8" | b"a8b8g8r8" | b"x8b8g8r8" => 4,
                _ => 0,
            };
            if let (Some((base, size)), true) = (first_reg, bpp != 0 && b.fb.is_none()) {
                b.fb = Some(crate::fbcon::FbDesc {
                    base,
                    size,
                    width: n.fb_width,
                    height: n.fb_height,
                    stride: if n.fb_stride != 0 { n.fb_stride } else { n.fb_width * bpp },
                    bpp,
                });
            }
            return;
        }
        if compat_has(c, b"ns16550a") || compat_has(c, b"ns16550") {
            if let Some(d) = mmio(DeviceKind::Uart16550) {
                b.add_device(d);
            }
        } else if compat_has(c, b"pci-host-ecam-generic") {
            if let Some((base, len)) = first_reg {
                b.pci = Some(Self::pci_host(n, base, len));
            }
        } else if compat_has(c, b"arm,pl011") {
            if let Some(d) = mmio(DeviceKind::Pl011) {
                b.add_device(d);
            }
        } else if compat_has(c, b"riscv,plic0") || compat_has(c, b"sifive,plic-1.0.0") {
            if let Some((base, _)) = first_reg {
                b.intc[0] = base;
            }
        } else if compat_has(c, b"qcom,msm-watchdog") || compat_has(c, b"qcom,kpss-wdt") || compat_has(c, b"qcom,apss-wdt-msm8996") {
            if let Some((base, _)) = first_reg {
                b.wdt_base = base;
            }
        } else if compat_has(c, b"arm,gic-v3") {
            if compat_has(c, b"qcom,msm8996-gic-v3") {
                b.gic_no_waker = true;
            }
            let mut regs = Self::reg_entries(n, parent);
            b.intc[0] = regs.next().map(|r| r.0).unwrap_or(0);
            b.intc[1] = regs.next().map(|r| r.0).unwrap_or(0);
        } else if compat_has(c, b"riscv,clint0") || compat_has(c, b"sifive,clint0") {
            if let Some((base, _)) = first_reg {
                b.timer_base = base;
            }
        } else if compat_has(c, b"sifive,test0") || compat_has(c, b"sifive,test1") {
            if let Some((base, _)) = first_reg {
                b.poweroff = PowerOff::SifiveTest(base);
            }
        } else if compat_has(c, b"arm,psci-0.2") || compat_has(c, b"arm,psci-1.0") || compat_has(c, b"arm,psci") {
            b.poweroff = if n.method == b"smc" { PowerOff::PsciSmc } else { PowerOff::PsciHvc };
        }
    }
}

fn parse_num(s: &[u8]) -> Option<u64> {
    let (digits, radix) = match s {
        [b'0', b'x' | b'X', rest @ ..] => (rest, 16),
        _ => (s, 10),
    };
    let t = core::str::from_utf8(digits).ok()?;
    u64::from_str_radix(t, radix).ok()
}

fn cmdline_initrd(args: &[u8]) -> Option<(u64, u64)> {
    let arg = args.split(|&c| c == b' ').find_map(|a| a.strip_prefix(b"initrd="))?;
    let mut it = arg.splitn(2, |&c| c == b',');
    let start = parse_num(it.next()?)?;
    let size = parse_num(it.next()?)?;
    Some((start, start.checked_add(size)?))
}
