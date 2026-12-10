//! UART register-level drivers. Each one only touches the `Regs` window
//! of the device it was given.

use oxf::io::Regs;
use oxf::platform::DeviceKind;

pub enum Uart {
    /// NS16550: PCs (port I/O), RISC-V boards (MMIO).
    Ns16550 { regs: Regs, shift: u8 },
    /// ARM PL011: AArch64 boards and phones.
    Pl011 { regs: Regs },
    /// ARM CMSDK APB UART: Cortex-M boards.
    Cmsdk { regs: Regs },
}

const SPIN: u32 = 100_000;

impl Uart {
    pub fn new(kind: DeviceKind, regs: Regs, shift: u8) -> Uart {
        match kind {
            DeviceKind::Uart16550 => Uart::Ns16550 { regs, shift },
            DeviceKind::Pl011 => Uart::Pl011 { regs },
            DeviceKind::CmsdkUart => Uart::Cmsdk { regs },
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Uart::Ns16550 { .. } => "ns16550",
            Uart::Pl011 { .. } => "pl011",
            Uart::Cmsdk { .. } => "cmsdk-uart",
        }
    }

    pub fn init(&self) {
        match self {
            Uart::Ns16550 { regs, shift } => {
                let w = |r: usize, v| regs.write8(r << shift, v);
                w(1, 0x00); // IER off
                w(3, 0x80); // DLAB
                w(0, 0x01); // divisor 1 (115200 at 1.8432 MHz)
                w(1, 0x00);
                w(3, 0x03); // 8N1
                w(2, 0xC7); // FIFO on, cleared
                w(4, 0x0B); // DTR | RTS | OUT2 (OUT2 gates the IRQ on PCs)
                w(1, 0x01); // interrupt on received data
            }
            Uart::Pl011 { regs } => {
                regs.write32(0x30, 0); // CR: disable while configuring
                regs.write32(0x44, 0x7FF); // ICR: clear all
                regs.write32(0x2C, 0x70); // LCR_H: 8N1, FIFOs
                regs.write32(0x38, (1 << 4) | (1 << 6)); // IMSC: RX + RX timeout
                regs.write32(0x30, 0x301); // CR: UARTEN | TXE | RXE
            }
            Uart::Cmsdk { regs } => {
                regs.write32(0x10, 16); // BAUDDIV (minimum)
                regs.write32(0x08, 0b1011); // CTRL: TX en, RX en, RX irq en
            }
        }
    }

    pub fn put(&self, b: u8) {
        let mut n = 0;
        match self {
            Uart::Ns16550 { regs, shift } => {
                while regs.read8(5 << shift) & 0x20 == 0 && n < SPIN {
                    n += 1;
                }
                regs.write8(0, b);
            }
            Uart::Pl011 { regs } => {
                while regs.read32(0x18) & (1 << 5) != 0 && n < SPIN {
                    n += 1;
                }
                regs.write32(0x00, b as u32);
            }
            Uart::Cmsdk { regs } => {
                while regs.read32(0x04) & 1 != 0 && n < SPIN {
                    n += 1;
                }
                regs.write32(0x00, b as u32);
            }
        }
    }

    pub fn get(&self) -> Option<u8> {
        match self {
            Uart::Ns16550 { regs, shift } => (regs.read8(5 << shift) & 1 != 0).then(|| regs.read8(0)),
            Uart::Pl011 { regs } => (regs.read32(0x18) & (1 << 4) == 0).then(|| regs.read32(0x00) as u8),
            Uart::Cmsdk { regs } => (regs.read32(0x04) & 2 != 0).then(|| regs.read32(0x00) as u8),
        }
    }

    /// Acknowledge the receive interrupt after draining.
    pub fn ack(&self) {
        match self {
            Uart::Ns16550 { .. } => {} // cleared by reading the data
            Uart::Pl011 { regs } => regs.write32(0x44, (1 << 4) | (1 << 6)),
            Uart::Cmsdk { regs } => regs.write32(0x0C, 2),
        }
    }
}
