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
print(f"[port-drivers] all {passed} checks passed")
