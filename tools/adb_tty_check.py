#!/usr/bin/env python3
"""`adb shell` in a real terminal (raw mode: Enter is CR, keys one by one):
typed input is echoed, backspace edits the line, Enter runs it.
    adb_tty_check.py SERIAL   (exit status 0 when it works)"""
import os, pty, select, sys, time

pid, fd = pty.fork()
if pid == 0:
    os.execvp("adb", ["adb", "-s", sys.argv[1], "shell"])
out = b""


def rd(t):
    global out
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                out += os.read(fd, 4096)
            except OSError:
                return


rd(1.5)
for c in b"echo ab$((1+1))X\x7fcd\r":
    os.write(fd, bytes([c]))
    time.sleep(0.01)
rd(1.5)
os.write(fd, b"exit\r")
rd(1)
ok = b"ab2cd\r\n" in out and b"echo ab$((1+1))X\x08 \x08cd" in out
if not ok:
    print(repr(out[-400:]))
sys.exit(0 if ok else 1)
