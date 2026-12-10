#!/usr/bin/env python3
"""Minimal ESP32-C3 model for testing Sunbeam-M without hardware.

Runs the real kernel ELF on the Unicorn RISC-V CPU emulator with
behavioural models of the peripherals Sunbeam touches: UART0, USB
Serial/JTAG, SYSTIMER (16 MHz), the interrupt matrix and the watchdogs.
Interrupts are delivered as the C3 does: matrix source -> CPU line,
level, priority >= threshold, mstatus.MIE, vectored mtvec.

It is NOT a substitute for real hardware: it does not model the ROM, the
2nd-stage bootloader, flash cache/MMU or clock trees. It checks that the
kernel's boot, trap, scheduling and driver logic work against the
documented register interface.

    esp32c3_sim.py build/esp32c3/sunbeam            # interactive-ish: prints output
    import esp32c3_sim; sim = esp32c3_sim.Sim(path); sim.run_until("sunbeam> ")
"""
import struct
import sys
import time

from unicorn import Uc, UC_ARCH_RISCV, UC_MODE_RISCV32, UC_HOOK_BLOCK, UcError
from unicorn import riscv_const as R

UART0, USB, SYSTIMER, INTC, RTC, TIMG0, TIMG1 = (0x60000000, 0x60043000, 0x60023000, 0x600C2000,
                                                 0x60008000, 0x6001F000, 0x60020000)
SRC_UART0, SRC_USB, SRC_SYSTIMER0 = 21, 26, 37


def load_segments(path):
    data = open(path, "rb").read()
    assert data[:4] == b"\x7fELF" and data[4] == 1, "need ELF32"
    entry, phoff = struct.unpack_from("<II", data, 24)[0], struct.unpack_from("<I", data, 28)[0]
    phentsize, phnum = struct.unpack_from("<HH", data, 42)
    segs = []
    for i in range(phnum):
        p_type, off, vaddr, _, filesz, memsz, _, _ = struct.unpack_from("<8I", data, phoff + i * phentsize)
        if p_type == 1 and memsz:
            segs.append((vaddr, data[off:off + filesz], memsz))
    return entry, segs


class Sim:
    def __init__(self, path):
        self.uc = Uc(UC_ARCH_RISCV, UC_MODE_RISCV32)
        for base, size in [(0x3C000000, 0x400000), (0x42000000, 0x400000), (0x3FC80000, 0x60000)]:
            self.uc.mem_map(base, size)
        entry, segs = load_segments(path)
        for vaddr, blob, _ in segs:
            # WFI -> NOP (allowed by the RISC-V spec): Unicorn has no wake-up
            # path; interrupts are checked at every block boundary instead.
            words = bytearray(blob)
            for i in range(0, len(words) - 3, 2):
                if words[i:i + 4] == b"\x73\x00\x50\x10":
                    words[i:i + 4] = b"\x13\x00\x00\x00"
            self.uc.mem_write(vaddr, bytes(words))
        self.uc.reg_write(R.UC_RISCV_REG_PC, entry)
        self.uc.mmio_map(0x60000000, 0xD0000, self._rd, None, self._wr, None)
        self.out = ""
        self.rx = []
        self.regs = {}
        self.t0 = time.perf_counter()
        self.systimer_latch = 0
        self.target0_next = None
        self.target0_period = 0
        self.systimer_raw = 0
        self.want_irq = False
        self.uc.hook_add(UC_HOOK_BLOCK, self._block)

    def _block(self, uc, addr, size, _):
        if uc.reg_read(R.UC_RISCV_REG_MSTATUS) & (1 << 3) and self.deliverable():
            self.want_irq = True
            uc.emu_stop()

    # ---- peripherals ---------------------------------------------------
    def cycles(self):
        return int((time.perf_counter() - self.t0) * 16_000_000)

    def _rd(self, uc, off, size, _):
        a = 0x60000000 + off
        if a == UART0 + 0x1C:                 # STATUS: rx count, tx empty
            return len(self.rx) & 0x3FF
        if a == UART0 + 0x00:                 # FIFO read
            return self.rx.pop(0) if self.rx else 0
        if a == UART0 + 0x80:                 # ID: REG_UPDATE completes at once
            return self.regs.get(a, 0) & ~(1 << 31)
        if a == USB + 0x04:                   # EP1_CONF: IN free, no OUT data
            return 1 << 1
        if a == SYSTIMER + 0x04:              # UNIT0_OP: value valid
            return 1 << 29
        if a == SYSTIMER + 0x40:
            return (self.systimer_latch >> 32) & 0xFFFFF
        if a == SYSTIMER + 0x44:
            return self.systimer_latch & 0xFFFFFFFF
        if a == SYSTIMER + 0x68 or a == SYSTIMER + 0x70:
            return self.systimer_raw
        return self.regs.get(a, 0)

    def _wr(self, uc, off, size, value, _):
        a = 0x60000000 + off
        self.regs[a] = value
        if a == UART0:
            self.out += chr(value & 0xFF)
        elif a == SYSTIMER + 0x04 and value & (1 << 30):
            self.systimer_latch = self.cycles()
        elif a == SYSTIMER + 0x34:
            self.target0_period = value & 0x3FFFFFF
        elif a == SYSTIMER + 0x50 and value & 1:
            self.target0_next = self.cycles() + self.target0_period
        elif a == SYSTIMER + 0x6C:
            self.systimer_raw &= ~value

    # ---- interrupt delivery ---------------------------------------------
    def pending_sources(self):
        if self.target0_next is not None and self.cycles() >= self.target0_next:
            if self.regs.get(SYSTIMER, 0) & (1 << 24):
                self.systimer_raw |= 1
            self.target0_next += self.target0_period * max(1, (self.cycles() - self.target0_next) // max(1, self.target0_period) + 1)
        srcs = []
        if self.systimer_raw & self.regs.get(SYSTIMER + 0x64, 0) & 1:
            srcs.append(SRC_SYSTIMER0)
        if self.rx and self.regs.get(UART0 + 0x0C, 0) & 1:
            srcs.append(SRC_UART0)
        return srcs

    def deliverable(self):
        enable = self.regs.get(INTC + 0x104, 0)
        thresh = self.regs.get(INTC + 0x194, 0)
        for src in self.pending_sources():
            line = self.regs.get(INTC + 4 * src, 0)
            if line and enable & (1 << line) and self.regs.get(INTC + 0x114 + 4 * line, 0) >= thresh:
                return line
        return 0

    def maybe_interrupt(self):
        uc = self.uc
        mstatus = uc.reg_read(R.UC_RISCV_REG_MSTATUS)
        if not mstatus & (1 << 3):
            return False
        line = self.deliverable()
        if line:
            if True:
                pc = uc.reg_read(R.UC_RISCV_REG_PC)
                uc.reg_write(R.UC_RISCV_REG_MEPC, pc)
                uc.reg_write(R.UC_RISCV_REG_MCAUSE, 0x80000000 | line)
                mpie = (mstatus >> 3) & 1
                mstatus = (mstatus & ~((1 << 3) | (1 << 7))) | (mpie << 7) | (3 << 11)
                uc.reg_write(R.UC_RISCV_REG_MSTATUS, mstatus)
                tvec = uc.reg_read(R.UC_RISCV_REG_MTVEC)
                uc.reg_write(R.UC_RISCV_REG_PC, (tvec & ~3) + (4 * line if tvec & 1 else 0))
                return True
        return False

    def trap(self, cause, pc):
        uc = self.uc
        mstatus = uc.reg_read(R.UC_RISCV_REG_MSTATUS)
        uc.reg_write(R.UC_RISCV_REG_MEPC, pc)
        uc.reg_write(R.UC_RISCV_REG_MCAUSE, cause)
        mpie = (mstatus >> 3) & 1
        uc.reg_write(R.UC_RISCV_REG_MSTATUS, (mstatus & ~((1 << 3) | (1 << 7))) | (mpie << 7) | (3 << 11))
        uc.reg_write(R.UC_RISCV_REG_PC, uc.reg_read(R.UC_RISCV_REG_MTVEC) & ~3)

    # ---- driving -------------------------------------------------------
    def step(self, n=20000):
        pc = self.uc.reg_read(R.UC_RISCV_REG_PC)
        try:
            self.uc.emu_start(pc, 0xFFFFFFFF, count=n)
        except UcError as e:
            pc = self.uc.reg_read(R.UC_RISCV_REG_PC)
            insn = bytes(self.uc.mem_read(pc, 4))
            if insn[:2] == b"\x02\x90" or insn == b"\x73\x00\x10\x00":  # c.ebreak / ebreak
                self.trap(3, pc)  # Unicorn stops on EBREAK; take the exception like the CPU
                return
            raise RuntimeError(f"CPU fault at pc={self.uc.reg_read(R.UC_RISCV_REG_PC):#x}: {e}\n--- output ---\n{self.out[-1500:]}")
        self.want_irq = False
        self.maybe_interrupt()

    def run_until(self, text, timeout=20.0, start=0):
        deadline = time.time() + timeout
        while text not in self.out[start:]:
            if time.time() > deadline:
                raise TimeoutError(f"waiting for {text!r}; output:\n{self.out[-1500:]}")
            self.step()
        return self.out.index(text, start) + len(text)

    def send(self, s):
        self.rx.extend(s.encode())


if __name__ == "__main__":
    sim = Sim(sys.argv[1] if len(sys.argv) > 1 else "build/esp32c3/sunbeam")
    sim.run_until("sunbeam> ")
    print(sim.out)
