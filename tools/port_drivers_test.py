#!/usr/bin/env python3
"""Tests tools/port-drivers.py on two small fixture trees (a "mainline" and
an "android" kernel): mainline is preferred, Android fills the gaps, and
devices neither can drive are reported."""
import json
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
F = os.path.join(ROOT, "tools", "tests", "port-drivers")
passed = 0


def check(cond, what):
    global passed
    if not cond:
        print(f"FAIL: {what}")
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


with tempfile.TemporaryDirectory() as out:
    r = subprocess.run([sys.executable, os.path.join(ROOT, "tools", "port-drivers.py"), "--dtb", os.path.join(F, "board.dts"),
                        "--pci-file", os.path.join(F, "pci.txt"), "--tree", "mainline=" + os.path.join(F, "mainline"),
                        "--tree", "android=" + os.path.join(F, "android"), "--out", out], capture_output=True, text=True)
    print(r.stdout, end="")
    check(r.returncode == 0, "port-drivers runs")
    rep = {d["device"]: d for d in json.load(open(os.path.join(out, "report.json")))}
    uart = rep["/serial@1000"]
    check(uart["tree"] == "mainline" and uart["config"] == "CONFIG_SERIAL_ACME", "mainline preferred; composite object resolved to its option")
    hap = rep["/haptics@2000"]
    check(hap["tree"] == "android" and hap["config"] == "CONFIG_QCOM_VENDOR_HAPTICS", "vendor-only device falls back to the Android tree")
    check(rep["/mystery@3000"]["tree"] is None, "a device no tree drives is reported")
    check("/old@4000" not in rep, "disabled nodes are skipped")
    wdt = [d for k, d in rep.items() if "8086:25ab" in k][0]
    check(wdt["config"] == "CONFIG_I6300ESB_WDT", "PCI ids through pci_ids.h macros")
    check([d for k, d in rep.items() if "1234:11e8" in k][0]["tree"] is None, "PCI device without a driver reported")
    android = open(os.path.join(out, "config-android")).read()
    check("CONFIG_QCOM_VENDOR_HAPTICS=y" in android and "CONFIG_ARCH_QCOM=y" in android and "CONFIG_INPUT=y" in android,
          "Android fragment carries the driver and its dependencies")
    mainline = open(os.path.join(out, "config-mainline")).read()
    check("CONFIG_SERIAL_ACME=y" in mainline and "CONFIG_OF=y" in mainline and "CONFIG_PCI=y" in mainline,
          "mainline fragment carries its drivers and dependencies")

# One-command port (tools/port.py) without building: a vendor-only driver
# (ids defined in its own header) is carried into an overlay.
with tempfile.TemporaryDirectory() as tmp:
    pci = os.path.join(tmp, "pci.txt")
    open(pci, "w").write("0028\t123411e8\t0\n0030\t808625ab\t0\n")
    name = "fixture-" + str(os.getpid())
    r = subprocess.run([sys.executable, os.path.join(ROOT, "tools", "port.py"), "--name", name, "--pci-file", pci,
                        "--host-tree", os.path.join(F, "mainline"), "--tree", "vendor=" + os.path.join(F, "android-vendor")],
                       capture_output=True, text=True)
    out = os.path.join(ROOT, "build", "port", name)
    print(r.stdout[-600:], end="")
    check(r.returncode == 0, "port.py runs")
    summary = open(os.path.join(out, "PORT.txt")).read()
    check("CONFIG_I6300ESB_WDT (Linux 6.12, unchanged)" in summary, "host kernel's driver used unchanged")
    check("CONFIG_VENDOR_EDU_ACCEL from vendor" in summary, "vendor-only driver found through ids in its own header")
    ov = os.path.join(out, "overlay")
    d = [x for x in os.listdir(ov) if x != "Makefile"]
    check(len(d) == 1 and {"edu_accel.c", "edu_regs.h", "Makefile"} <= set(os.listdir(os.path.join(ov, d[0]))),
          "driver and its headers carried into the overlay")
    mk = open(os.path.join(ov, d[0], "Makefile")).read()
    check("obj-y += edu_accel.o" in mk and "-DCONFIG_VENDOR_EDU_ACCEL=1" in mk and f"obj-y += {d[0]}/" in open(os.path.join(ov, "Makefile")).read(),
          "overlay Makefiles build it into the driver host")
    board = open(os.path.join(out, "config-board")).read()
    check("CONFIG_VENDOR_EDU_ACCEL" not in board and "CONFIG_PCI=y" in board and "CONFIG_I6300ESB_WDT=y" in board,
          "board fragment: host drivers and carried drivers' dependencies, not their own options")
    import shutil
    shutil.rmtree(out)
    # an out-of-tree vendor module repository (Kbuild, obj-m, composite)
    r = subprocess.run([sys.executable, os.path.join(ROOT, "tools", "port.py"), "--name", name, "--dtb", os.path.join(F, "board.dts"),
                        "--host-tree", os.path.join(F, "mainline"), "--tree", "android=" + os.path.join(F, "android"),
                        "--tree", "modules=" + os.path.join(F, "vendor-modules")], capture_output=True, text=True)
    summary = open(os.path.join(out, "PORT.txt")).read()
    check(r.returncode == 0 and "CONFIG_SBPORT_MYSTERY_SENSOR from modules" in summary,
          "device only an out-of-tree vendor module drives is found (Kbuild, obj-m)")
    d = [x for x in os.listdir(os.path.join(out, "overlay")) if "mystery" in x][0]
    mk = open(os.path.join(out, "overlay", d, "Makefile")).read()
    check("obj-y += mystery_sensor.o" in mk and "mystery_sensor-y := core.o of.o" in mk,
          "composite vendor module carried in whole")
    shutil.rmtree(out)
print(f"[port-drivers] all {passed} checks passed")
