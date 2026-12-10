#!/usr/bin/env python3
"""Build gate for ARCH-1 and FW-2.

ARCH-1: every workspace crate outside the trusted set must start with
        #![forbid(unsafe_code)], must not mention allow(unsafe_code), and
        must not depend on crates outside the workspace (third-party code
        could bring its own unsafe).
FW-2:   every `unsafe` block/impl/fn in a trusted crate must have a
        `SAFETY:` comment (or a `# Safety` doc section for unsafe fns)
        within the preceding lines.

Prints a TCB summary. Exits non-zero on any violation.
"""
import pathlib
import re
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
TRUSTED = {"sbf", "sunbeam-boot"}
LOOKBACK = 6

def crates():
    ws = tomllib.loads((ROOT / "Cargo.toml").read_text())
    for member in ws["workspace"]["members"]:
        d = ROOT / member
        manifest = tomllib.loads((d / "Cargo.toml").read_text())
        yield manifest["package"]["name"], d, manifest

def root_file(d, manifest):
    for b in manifest.get("bin", []):
        return d / b["path"]
    return d / "src" / "lib.rs"

def strip_comment(line):
    return line.split("//", 1)[0]

errors = []
tcb = {}

for name, d, manifest in crates():
    sources = sorted((d / "src").rglob("*.rs"))
    for dep, spec in manifest.get("dependencies", {}).items():
        if not (isinstance(spec, dict) and "path" in spec):
            errors.append(f"{name}: dependency '{dep}' is not a workspace path crate")

    if name not in TRUSTED:
        root = root_file(d, manifest).read_text()
        if "#![forbid(unsafe_code)]" not in root:
            errors.append(f"ARCH-1: {name}: crate root lacks #![forbid(unsafe_code)]")
        for f in sources:
            if "allow(unsafe_code)" in f.read_text():
                errors.append(f"ARCH-1: {f.relative_to(ROOT)}: allow(unsafe_code) is forbidden")
        continue

    count = 0
    for f in sources:
        lines = f.read_text().splitlines()
        for i, line in enumerate(lines):
            code = strip_comment(line)
            if not re.search(r"\bunsafe\b", code):
                continue
            if re.search(r'unsafe extern "', code):
                continue  # declarations of foreign symbols; each use site is checked
            count += 1
            window = "\n".join(lines[max(0, i - LOOKBACK): i + 1])
            if "SAFETY:" not in window and "# Safety" not in window:
                errors.append(f"FW-2: {f.relative_to(ROOT)}:{i+1}: unsafe without SAFETY comment")
    asm = sum(1 for p in (d / "src").rglob("*") if p.suffix in (".s", ".inc"))
    loc = sum(len(p.read_text().splitlines()) for p in sources) + \
          sum(len(p.read_text().splitlines()) for p in (d / "src").rglob("*") if p.suffix in (".s", ".inc"))
    tcb[name] = (count, loc, asm)

print("TCB register (trusted crates):")
total = 0
for name, (count, loc, asm) in tcb.items():
    total += loc
    print(f"  {name:<12} {loc:>5} lines ({asm} asm files), {count} unsafe sites, all justified" if not errors
          else f"  {name:<12} {loc:>5} lines, {count} unsafe sites")
print(f"  total trusted: {total} lines (FW-4 budget ~25,000)")
if total > 25000:
    errors.append("FW-4: trusted code exceeds ~25 kLoC: architecture review required")

if errors:
    print("\nGATE FAILED:")
    for e in errors:
        print("  " + e)
    sys.exit(1)
print("ARCH-1 / FW-2 gate: passed")
