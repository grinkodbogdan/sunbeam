#!/usr/bin/env python3
"""Find the Linux drivers a board needs, in Linux or Android kernel trees.

Fast porting for Sunbeam's driver host: give it the hardware (a device
tree, PCI ids, or both) and kernel source trees in order of preference -
mainline first, then an Android common or vendor kernel for whatever
mainline cannot drive - and it

  * reads every driver's match tables (of_device_id `.compatible`
    strings, pci_device_id entries) in each tree,
  * finds the Kconfig option that builds each driver (from the
    Makefiles, following composite objects),
  * picks, for every device, the first tree that has a driver,
  * writes a config fragment per tree (to append to the driver host's
    configuration) with the options' simple `depends on` symbols added,
  * and reports the devices no tree can drive.

    port-drivers.py --dtb board.dtb --pci-file proc_bus_pci_devices \\
        --tree mainline=~/linux --tree android=~/android-kernel \\
        --out build/port

Indexes are cached per tree (in the output directory), keyed by the
tree's git HEAD or the newest file time.
"""
import argparse
import json
import os
import re
import subprocess
import sys

COMPAT_RE = re.compile(r'\.compatible\s*=\s*"([^"]+)"')
PCI_RE = re.compile(r'\bPCI_(?:DEVICE|VDEVICE)\s*\(\s*([A-Za-z0-9_]+)\s*,\s*([A-Za-z0-9_]+)\s*[,)]')
PCI_DEVICE_SUB_RE = re.compile(r'\bPCI_DEVICE_SUB\s*\(\s*([A-Za-z0-9_]+)\s*,\s*([A-Za-z0-9_]+)\s*,')
PCI_CLASS_RE = re.compile(r'\bPCI_DEVICE_CLASS\s*\(\s*([A-Za-z0-9_()<> |]+?)\s*,\s*([A-Za-z0-9_ ~()]+)\)')
PCI_DATA_RE = re.compile(r'\bPCI_DEVICE_DATA\s*\(\s*(\w+)\s*,\s*(\w+)\s*,')
# early-boot drivers matched by compatible outside of_device_id tables
DECLARE_RE = re.compile(r'\b[A-Z]+(?:_OF)?_DECLARE\w*\s*\(\s*\w+\s*,\s*"([^"]+)"')
# a local wrapper: #define NAME(x) ... PCI_DEVICE(VENDOR, x)
WRAPPER_RE = re.compile(r'#\s*define\s+(\w+)\s*\(\s*(\w+)\s*\)[^\n]*(?:\\\n[^\n]*)*?PCI_(?:DEVICE|VDEVICE)\s*\(\s*(\w+)\s*,\s*\2\s*\)')
DEFINE_RE = re.compile(r'^\s*#\s*define\s+(PCI_\w+)\s+(0x[0-9A-Fa-f]+|\d+)\b', re.M)
# any numeric #define in the driver or the headers next to it (vendor
# drivers name their ids locally: #define EDU_VENDOR 0x1234)
LOCAL_DEFINE_RE = re.compile(r'^\s*#\s*define\s+(\w+)\s+\(?(0x[0-9A-Fa-f]+|[1-9]\d*|0)[uUlL]*\)?\s*$', re.M)
DRIVER_DIRS = ("drivers", "sound", "net", "arch")
# test and self-test code that happens to match real ids (drivers/of/
# unittest.c claims pci-testdev): never what a board wants
# SLIMbus devices: compatible "slimMMMM,PPPP" (hex) against slim_device_id
SLIM_TABLE_RE = re.compile(r'struct\s+slim_device_id\s+\w+\s*\[\s*\]\s*=\s*\{(.*?)\n\s*\}\s*;', re.S)
SLIM_ENTRY_RE = re.compile(r'\{\s*(\w+)\s*,\s*(\w+)\s*,')
TEST_CONFIG_RE = re.compile(r"UNITTEST|KUNIT|SELFTEST|_TEST$|_TESTS$")
# raw entries inside a pci_device_id table: { 0x8086, 0x7010, ... } and
# { .vendor = 0x1234, .device = 0x1111, ... }
PCI_TABLE_RE = re.compile(r'struct\s+pci_device_id\s+\w+\s*\[\s*\w*\s*\]\s*(?:__\w+\s*)*=\s*\{(.*?)\n\s*\}\s*;', re.S)
PCI_RAW_RE = re.compile(r'\{\s*(0x[0-9A-Fa-f]+|PCI_VENDOR_ID_\w+)\s*,\s*(0x[0-9A-Fa-f]+|PCI_DEVICE_ID_\w+)\s*[,}]')
PCI_DESIG_RE = re.compile(r'\.vendor\s*=\s*(\w+)\s*,\s*\.device\s*=\s*(\w+)')


def git_head(tree):
    """HEAD, if the tree is a whole, unmodified git checkout (else the
    index is keyed by file times)."""
    try:
        g = lambda *a: subprocess.run(["git", "-C", tree, *a], capture_output=True, text=True, check=True).stdout.strip()
        if os.path.realpath(g("rev-parse", "--show-toplevel")) != os.path.realpath(tree):
            return None
        if g("status", "--porcelain", "--untracked-files=no", "--", *[d for d in DRIVER_DIRS if os.path.isdir(os.path.join(tree, d))]):
            return None
        return g("rev-parse", "HEAD")
    except Exception:
        return None


def tree_key(tree):
    h = git_head(tree)
    if h:
        return h
    newest, count = 0, 0
    for d in [d for d in DRIVER_DIRS if os.path.isdir(os.path.join(tree, d))] or ["."]:
        for root, _, files in os.walk(os.path.join(tree, d)):
            for f in files:
                if f.endswith((".c", ".h", "Makefile", "Kbuild")):
                    newest = max(newest, os.path.getmtime(os.path.join(root, f)))
                    count += 1
    return f"mtime-{int(newest)}-{count}"


def pci_macros(tree):
    """PCI_VENDOR_ID_* / PCI_DEVICE_ID_* values from include/linux/pci_ids.h."""
    vals = {}
    p = os.path.join(tree, "include", "linux", "pci_ids.h")
    if os.path.exists(p):
        with open(p, errors="replace") as f:
            for name, v in DEFINE_RE.findall(f.read()):
                vals[name] = int(v, 0)
    return vals


def num(tok, macros):
    tok = tok.strip()
    if re.fullmatch(r"0x[0-9A-Fa-f]+|\d+", tok):
        return int(tok, 0)
    if tok == "PCI_ANY_ID":
        return -1
    return macros.get(tok) or macros.get("PCI_VENDOR_ID_" + tok)


def makefile_objects(dirpath, cache={}):
    """object file name -> CONFIG symbol, for one directory's Makefile/Kbuild."""
    if dirpath in cache:
        return cache[dirpath]
    text = ""
    for name in ("Makefile", "Kbuild"):
        p = os.path.join(dirpath, name)
        if os.path.exists(p):
            with open(p, errors="replace") as f:
                text += f.read().replace("\\\n", " ") + "\n"
    direct, composite = {}, {}
    for line in text.splitlines():
        # out-of-tree module repositories (Android vendor modules): no
        # Kconfig, built as modules unconditionally; named by the object
        m = re.match(r"\s*obj-m\s*[+:]?=\s*(.*)", line)
        if m:
            for o in m.group(1).split():
                if o.endswith(".o"):
                    direct[o[:-2]] = "CONFIG_SBPORT_" + re.sub(r"\W", "_", o[:-2]).upper()
            continue
        m = re.match(r"\s*obj-\$\((CONFIG_\w+)\)\s*[+:]?=\s*(.*)", line)
        if m:
            for o in m.group(2).split():
                if o.endswith(".o"):
                    direct[o[:-2]] = m.group(1)
            continue
        m = re.match(r"\s*([\w-]+)-(?:y|objs|\$\((CONFIG_\w+)\))\s*[+:]?=\s*(.*)", line)
        if m:
            for o in m.group(3).split():
                if o.endswith(".o"):
                    composite.setdefault(o[:-2], []).append((m.group(1), m.group(2)))
    out = dict(direct)
    for part, owners in composite.items():
        for owner, cond in owners:
            sym = direct.get(owner)
            if sym and part not in out:
                out[part] = sym
            elif cond and part not in out:
                out[part] = cond
    cache[dirpath] = out
    return out


def config_for(tree, cfile):
    """The option that builds a source file: from its directory's
    Makefile, or a parent's that names it by relative path
    (msm-$(CONFIG_DRM_MSM_DSI) += dsi/dsi.o)."""
    d, base = os.path.split(cfile)
    obj = base[:-2]
    rel = obj
    while True:
        m = makefile_objects(os.path.join(tree, d))
        if rel in m:
            return m[rel]
        if not d or d in DRIVER_DIRS or d == ".":
            return None
        d, last = os.path.split(d)
        rel = f"{last}/{rel}"


def index_tree(tree):
    """{'compatible': {string: [(file, CONFIG)]}, 'pci': [[vendor, device, file, CONFIG]], 'class': [...]}"""
    macros = pci_macros(tree)
    idx = {"compatible": {}, "pci": [], "class": [], "amba": []}
    # a kernel tree's driver directories, or all of a module repository
    tops = [d for d in DRIVER_DIRS if os.path.isdir(os.path.join(tree, d))] or ["."]
    for top in tops:
        for root, dirs, files in os.walk(os.path.join(tree, top)):
            dirs[:] = [d for d in dirs if not d.startswith(".")]
            for fn in files:
                if not fn.endswith(".c"):
                    continue
                path = os.path.join(root, fn)
                try:
                    with open(path, errors="replace") as f:
                        src = f.read()
                except OSError:
                    continue
                has_of = "of_device_id" in src or "_DECLARE" in src
                has_pci = "pci_device_id" in src
                has_amba = "amba_driver" in src
                has_slim = "slim_device_id" in src
                if not (has_of or has_pci or has_amba or has_slim):
                    continue
                rel = os.path.relpath(path, tree)
                cfg = config_for(tree, rel)
                local = dict(macros)
                for name, v in DEFINE_RE.findall(src) + LOCAL_DEFINE_RE.findall(src):
                    local[name] = int(v, 0)
                if has_amba and cfg:
                    idx["amba"].append([rel, cfg])
                if has_of:
                    for c in set(COMPAT_RE.findall(src)) | set(DECLARE_RE.findall(src)):
                        idx["compatible"].setdefault(c, []).append((rel, cfg))
                if has_slim:
                    defs = dict(local)
                    for h in os.listdir(root):
                        if h.endswith(".h"):
                            try:
                                defs.update({n: int(v, 0) for n, v in LOCAL_DEFINE_RE.findall(open(os.path.join(root, h), errors="replace").read())})
                            except (OSError, ValueError):
                                pass
                    for table in SLIM_TABLE_RE.findall(src):
                        for m_, p_ in SLIM_ENTRY_RE.findall(table):
                            mv, pv = num(m_, defs), num(p_, defs)
                            if mv is not None and pv is not None:
                                idx["compatible"].setdefault(f"slim{mv:x},{pv:x}", []).append((rel, cfg))
                if has_pci:
                    pairs = PCI_RE.findall(src) + PCI_DEVICE_SUB_RE.findall(src)
                    pairs += [("PCI_VENDOR_ID_" + v, f"PCI_DEVICE_ID_{v}_{d}") for v, d in PCI_DATA_RE.findall(src)]
                    for table in PCI_TABLE_RE.findall(src):
                        pairs += PCI_RAW_RE.findall(table) + PCI_DESIG_RE.findall(table)
                    # wrappers defined here or in the driver's own headers
                    headers = src
                    for h in os.listdir(root):
                        if h.endswith(".h"):
                            try:
                                with open(os.path.join(root, h), errors="replace") as f:
                                    hs = f.read()
                                if "PCI_DEVICE" in hs:
                                    headers += hs
                                for name, v in DEFINE_RE.findall(hs) + LOCAL_DEFINE_RE.findall(hs):
                                    local.setdefault(name, int(v, 0))
                            except OSError:
                                pass
                    for wrap, _, vend in WRAPPER_RE.findall(headers):
                        for arg in re.findall(r"\b" + wrap + r"\s*\(\s*(\w+)\s*\)", src):
                            pairs.append((vend, arg))
                    for v, d in pairs:
                        vv, dd = num(v, local), num(d, local)
                        if vv is not None and dd is not None:
                            idx["pci"].append([vv, dd, rel, cfg])
                    for cls, mask in PCI_CLASS_RE.findall(src):
                        try:
                            c = eval(re.sub(r"PCI_CLASS_\w+", lambda m: str(local.get(m.group(0), 0)), cls), {}, {})
                            mk = eval(re.sub(r"PCI_ANY_ID", "0xffffffff", mask), {}, {}) & 0xFFFFFF
                            idx["class"].append([int(c), int(mk), rel, cfg])
                        except Exception:
                            pass
    return idx


def load_index(tree, cache_dir):
    key = tree_key(tree)
    os.makedirs(cache_dir, exist_ok=True)
    p = os.path.join(cache_dir, f"index-{re.sub(r'[^A-Za-z0-9]', '_', os.path.abspath(tree))}-{key[:16]}.json")
    if os.path.exists(p):
        with open(p) as f:
            return json.load(f)
    idx = index_tree(tree)
    with open(p, "w") as f:
        json.dump(idx, f)
    return idx


def dt_devices(dtb):
    """(node path, [compatible strings]) for every enabled node."""
    if dtb.endswith(".dts"):
        with open(dtb) as f:
            dts = f.read()
    else:
        dts = subprocess.run(["dtc", "-I", "dtb", "-O", "dts", "-q", dtb], capture_output=True, text=True, check=True).stdout
    out, stack = [], []
    node = None
    for line in dts.splitlines():
        s = line.strip()
        m = re.match(r"([\w@,.+-]+|/)\s*\{", s)
        if m:
            stack.append(m.group(1))
            node = {"path": "/".join(stack).replace("//", "/") or "/", "compatible": [], "disabled": False}
            out.append(node)
            continue
        if s.startswith("};"):
            stack.pop()
            continue
        if node is not None and s.startswith("compatible ="):
            node["compatible"] = re.findall(r'"([^"]*)"', s.replace('\\0', '","'))
        if node is not None and s.startswith("status =") and "disabled" in s:
            node["disabled"] = True
    core = re.compile(r"(^|/)(cpus|cpu@|memory|chosen|aliases|psci|platform-bus)")
    return [(n["path"], n["compatible"]) for n in out if n["compatible"] and not n["disabled"] and n["path"] != "/" and not core.search(n["path"])]


def pci_devices(text):
    """(slot, vendor, device, class) from /proc/bus/pci/devices or 'vvvv:dddd[:cccccc]' lines."""
    out = []
    for line in text.splitlines():
        f = line.split()
        if not f:
            continue
        if re.fullmatch(r"[0-9a-fA-F]{4}", f[0]) and len(f) > 1 and re.fullmatch(r"[0-9a-fA-F]{8}", f[1]):
            out.append((f[0], int(f[1][:4], 16), int(f[1][4:], 16), None))
        else:
            p = f[0].split(":")
            if len(p) >= 2:
                out.append((f[0], int(p[0], 16), int(p[1], 16), int(p[2], 16) if len(p) > 2 else None))
    return out


def kconfig_depends(tree, symbols):
    """What the given options need switched on: simple `depends on A && B`
    symbols and enclosing `if A` blocks, followed transitively."""
    table = {}  # symbol -> set of symbols it needs
    for root, dirs, files in os.walk(tree):
        dirs[:] = [d for d in dirs if d not in (".git", "Documentation", "tools", "scripts", "samples")]
        for fn in files:
            if not fn.startswith("Kconfig"):
                continue
            try:
                with open(os.path.join(root, fn), errors="replace") as f:
                    lines = f.read().splitlines()
            except OSError:
                continue
            cur, ifs = None, []
            for l in lines:
                m = re.match(r"\s*if\s+([A-Za-z0-9_ &()]+?)\s*(#.*)?$", l)
                if m:
                    ifs.append(set(re.findall(r"\b[A-Z][A-Z0-9_]+\b", m.group(1))) if "|" not in m.group(1) and "!" not in m.group(1) else set())
                    cur = None
                    continue
                if re.match(r"\s*endif\b", l):
                    if ifs:
                        ifs.pop()
                    cur = None
                    continue
                m = re.match(r"\s*(?:menu)?config\s+(\w+)", l)
                if m:
                    cur = m.group(1)
                    t = table.setdefault(cur, set())
                    for e in ifs:
                        t |= e
                    continue
                if re.match(r"\s*(choice|endchoice|menu\b|endmenu|comment|source)", l):
                    cur = None
                    continue
                if cur:
                    m = re.match(r"\s*depends on\s+(.*)", l)
                    if m and "||" not in m.group(1) and "!" not in m.group(1) and "=" not in m.group(1):
                        table[cur] |= set(re.findall(r"\b[A-Z][A-Z0-9_]+\b", m.group(1)))
    deps = {}
    # Never switch on architecture or core options from a driver's
    # dependencies (the driver host's kernel is its own architecture: LKL),
    # and follow direct dependencies only (deeper, Kconfig's "if" blocks
    # pull in whole unrelated subsystems; olddefconfig drops what is
    # still missing, and the build reports it).
    deny = re.compile(r"^(MMU|SMP|64BIT|ARM|ARM64|X86|X86_64|RISCV|PPC.*|MIPS.*|COMPILE_TEST|EXPERT|BROKEN|NUMA|"
                      r"HAVE_.*|ARCH_HAS_.*|ARCH_WANT.*|ARCH_SUPPORTS.*|GENERIC_.*|CPU_.*|.*TRACE.*|.*TRACING.*|"
                      r"DEBUG_.*|STACKTRACE.*|PCI_MSI|IOMMU_DMA|DMA_.*|SWIOTLB|KVM.*)$")
    for sym in symbols:
        seen, frontier = set(), [sym[len("CONFIG_"):]]
        for _ in range(1):
            nxt = []
            for f in frontier:
                for d in table.get(f, ()):
                    if d not in seen and d not in ("y", "m", "n", "MODULES") and not deny.match(d):
                        seen.add(d)
                        nxt.append(d)
            frontier = nxt
        deps[sym] = {"CONFIG_" + d for d in seen}
    return deps


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--dtb", help="the board's device tree (.dtb, or .dts source)")
    ap.add_argument("--pci-file", help="/proc/bus/pci/devices from the board, or vvvv:dddd[:class] lines")
    ap.add_argument("--tree", action="append", default=[], help="NAME=PATH, in order of preference (repeatable)")
    ap.add_argument("--out", default="build/port")
    ap.add_argument("--json", action="store_true", help="also print the result as JSON")
    a = ap.parse_args()
    if not a.tree:
        ap.error("at least one --tree")
    trees = []
    for t in a.tree:
        name, _, path = t.partition("=")
        if not path:
            name, path = os.path.basename(os.path.normpath(t)), t
        trees.append((name, os.path.expanduser(path)))
    os.makedirs(a.out, exist_ok=True)
    idx = [(name, path, load_index(path, os.path.join(a.out, "cache"))) for name, path in trees]

    devices = []
    if a.dtb:
        for path, compats in dt_devices(a.dtb):
            devices.append(("dt", path, compats))
    if a.pci_file:
        with open(a.pci_file) as f:
            for slot, v, d, c in pci_devices(f.read()):
                devices.append(("pci", f"{slot} [{v:04x}:{d:04x}]", (v, d, c)))

    chosen = {name: set() for name, _, _ in idx}
    result = []
    for kind, where, key in devices:
        hit = None
        for name, path, ix in idx:
            if kind == "dt":
                for c in key:  # most specific compatible first
                    drv = [e for e in ix["compatible"].get(c, []) if e[1] and not TEST_CONFIG_RE.search(e[1])]
                    if drv:
                        hit = (name, c, drv[0][0], drv[0][1])
                        break
                if not hit and "arm,primecell" in key:
                    # AMBA devices match on the peripheral ID the hardware
                    # reports; the driver is the AMBA driver named after it.
                    for c in key:
                        model = c.split(",")[-1]
                        drv = [e for e in ix.get("amba", []) if model in os.path.basename(e[0])]
                        if model != "primecell" and drv:
                            hit = (name, c, drv[0][0], drv[0][1])
                            break
            else:
                v, d, cls = key
                # exact ids only: wildcard entries (PCI_ANY_ID) come with
                # class conditions this index does not keep
                drv = [e for e in ix["pci"] if e[3] and e[0] == v and e[1] == d and not TEST_CONFIG_RE.search(e[3])]
                if not drv and cls is not None:
                    drv = [e for e in ix["class"] if e[3] and (cls & e[1]) == (e[0] & e[1]) and not TEST_CONFIG_RE.search(e[3])]
                    drv = [[0, 0, e[2], e[3]] for e in drv]
                if drv:
                    hit = (name, f"{v:04x}:{d:04x}", drv[0][2], drv[0][3])
            if hit:
                break
        result.append({"device": where, "kind": kind, "tree": hit[0] if hit else None, "match": hit[1] if hit else None,
                       "driver": hit[2] if hit else None, "config": hit[3] if hit else None})
        if hit:
            chosen[hit[0]].add(hit[3])

    for name, path, _ in idx:
        syms = sorted(chosen[name])
        if not syms:
            continue
        deps = kconfig_depends(path, syms)
        extra = sorted({d for s in syms for d in deps.get(s, ())} - set(syms))
        frag = os.path.join(a.out, f"config-{name}")
        with open(frag, "w") as f:
            f.write(f"# Drivers for this board from {name} ({path}), by tools/port-drivers.py\n")
            for s in syms:
                f.write(f"{s}=y\n")
            if extra:
                f.write("# what they depend on\n")
                for s in extra:
                    f.write(f"{s}=y\n")
        print(f"port-drivers: {frag}: {len(syms)} drivers, {len(extra)} dependencies")

    width = max((len(r["device"]) for r in result), default=10)
    found = 0
    for r in result:
        if r["tree"]:
            found += 1
            print(f"  {r['device']:<{width}}  {r['tree']:<10} {r['config']:<28} {r['driver']}  ({r['match']})")
        else:
            print(f"  {r['device']:<{width}}  -- no driver in any tree")
    print(f"port-drivers: {found} of {len(result)} devices have a driver" +
          "".join(f"; {name}: {len(chosen[name])}" for name, _, _ in idx))
    with open(os.path.join(a.out, "report.json"), "w") as f:
        json.dump(result, f, indent=1)
    if a.json:
        print(json.dumps(result, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
