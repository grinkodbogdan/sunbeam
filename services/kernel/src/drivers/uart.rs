//! UART register-level drivers. Each one only touches the `Regs` window
//! of the device it was given.

use core::cell::Cell;
use oxf::io::Regs;
use oxf::platform::DeviceKind;

pub enum Uart {
    /// NS16550: PCs (port I/O), RISC-V boards (MMIO).
    Ns16550 { regs: Regs, shift: u8 },
    /// ARM PL011: AArch64 boards and phones.
    Pl011 { regs: Regs },
    /// ARM CMSDK APB UART: Cortex-M boards.
    Cmsdk { regs: Regs },
    /// Espressif UART (ESP32-C3/S3), 128-byte FIFOs.
    Esp { regs: Regs },
    /// Espressif USB Serial/JTAG (native USB CDC-ACM port). `stalled` is set
    /// when no host is reading, so output is dropped instead of blocking.
    EspUsb { regs: Regs, stalled: Cell<bool> },
}

// ESP UART registers
const ESP_FIFO: usize = 0x00;
const ESP_INT_ENA: usize = 0x0C;
const ESP_INT_CLR: usize = 0x10;
const ESP_STATUS: usize = 0x1C;
const ESP_CONF1: usize = 0x24;
const ESP_ID: usize = 0x80;
// USB Serial/JTAG registers
const USB_EP1: usize = 0x00;
const USB_EP1_CONF: usize = 0x04;
const USB_INT_ENA: usize = 0x10;
const USB_INT_CLR: usize = 0x14;
const USB_RECV_PKT: u32 = 1 << 2;

const SPIN: u32 = 100_000;

impl Uart {
    pub fn new(kind: DeviceKind, regs: Regs, shift: u8) -> Uart {
        match kind {
            DeviceKind::Uart16550 => Uart::Ns16550 { regs, shift },
            DeviceKind::Pl011 => Uart::Pl011 { regs },
            DeviceKind::CmsdkUart => Uart::Cmsdk { regs },
            DeviceKind::EspUart => Uart::Esp { regs },
            DeviceKind::EspUsbSerialJtag => Uart::EspUsb { regs, stalled: Cell::new(false) },
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Uart::Ns16550 { .. } => "ns16550",
            Uart::Pl011 { .. } => "pl011",
            Uart::Cmsdk { .. } => "cmsdk-uart",
            Uart::Esp { .. } => "esp-uart",
            Uart::EspUsb { .. } => "esp-usb-serial-jtag",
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
            Uart::Esp { regs } => {
                // Baud rate stays as the ROM set it (115200). Interrupt on
                // every received byte: RXFIFO_FULL threshold 1.
                regs.write32(ESP_CONF1, (regs.read32(ESP_CONF1) & !0x1FF) | 1);
                // Sync core-clock registers: clear HIGH_SPEED, set REG_UPDATE.
                regs.write32(ESP_ID, (regs.read32(ESP_ID) & !(1 << 30)) | 1 << 31);
                let mut n = 0;
                while regs.read32(ESP_ID) & (1 << 31) != 0 && n < SPIN {
                    n += 1;
                }
                regs.write32(ESP_INT_CLR, u32::MAX);
                regs.write32(ESP_INT_ENA, 1); // RXFIFO_FULL
            }
            Uart::EspUsb { regs, .. } => {
                regs.write32(USB_INT_CLR, u32::MAX);
                regs.write32(USB_INT_ENA, USB_RECV_PKT);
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
            Uart::Esp { regs } => {
                while (regs.read32(ESP_STATUS) >> 16) & 0x3FF >= 126 && n < SPIN {
                    n += 1;
                }
                regs.write32(ESP_FIFO, b as u32);
            }
            Uart::EspUsb { regs, stalled } => {
                // SERIAL_IN_EP_DATA_FREE: room in the 64-byte IN FIFO.
                let free = || regs.read32(USB_EP1_CONF) & (1 << 1) != 0;
                if !free() {
                    if stalled.get() {
                        return; // no host reading: drop instead of blocking
                    }
                    regs.write32(USB_EP1_CONF, 1); // WR_DONE: flush what we have
                    while !free() && n < SPIN {
                        n += 1;
                    }
                    if !free() {
                        stalled.set(true);
                        return;
                    }
                }
                stalled.set(false);
                regs.write32(USB_EP1, b as u32);
            }
        }
    }

    /// Push buffered output to the host (USB sends in packets).
    pub fn flush(&self) {
        if let Uart::EspUsb { regs, stalled } = self {
            if !stalled.get() {
                regs.write32(USB_EP1_CONF, 1); // WR_DONE
            }
        }
    }

    pub fn get(&self) -> Option<u8> {
        match self {
            Uart::Ns16550 { regs, shift } => (regs.read8(5 << shift) & 1 != 0).then(|| regs.read8(0)),
            Uart::Pl011 { regs } => (regs.read32(0x18) & (1 << 4) == 0).then(|| regs.read32(0x00) as u8),
            Uart::Cmsdk { regs } => (regs.read32(0x04) & 2 != 0).then(|| regs.read32(0x00) as u8),
            Uart::Esp { regs } => (regs.read32(ESP_STATUS) & 0x3FF != 0).then(|| regs.read32(ESP_FIFO) as u8),
            // SERIAL_OUT_EP_DATA_AVAIL: the host sent bytes.
            Uart::EspUsb { regs, .. } => (regs.read32(USB_EP1_CONF) & (1 << 2) != 0).then(|| regs.read32(USB_EP1) as u8),
        }
    }

    /// Acknowledge the receive interrupt after draining.
    pub fn ack(&self) {
        match self {
            Uart::Ns16550 { .. } => {} // cleared by reading the data
            Uart::Pl011 { regs } => regs.write32(0x44, (1 << 4) | (1 << 6)),
            Uart::Cmsdk { regs } => regs.write32(0x0C, 2),
            Uart::Esp { regs } => regs.write32(ESP_INT_CLR, 1),
            Uart::EspUsb { regs, .. } => regs.write32(USB_INT_CLR, USB_RECV_PKT),
        }
    }
}
