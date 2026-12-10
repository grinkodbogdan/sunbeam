//! Console service: claims every console-capable device in the platform
//! description (UARTs and USB serial ports), mirrors output to all of
//! them and merges their input. So a board with only native USB (XIAO
//! ESP32C3/S3) and a dev board with a USB-UART bridge both just work.

use super::uart::Uart;
use alloc::vec::Vec;
use sbf::console::{self, ConsoleSink};
use sbf::io::ClaimError;
use sbf::irq::IrqLine;
use sbf::platform::{self, DeviceKind};
use sbf::sync::SpinLock;
use sbf::task::WaitQueue;

const RX_CAP: usize = 256;
const CONSOLE_KINDS: [DeviceKind; 5] = [
    DeviceKind::Uart16550,
    DeviceKind::Pl011,
    DeviceKind::CmsdkUart,
    DeviceKind::EspUart,
    DeviceKind::EspUsbSerialJtag,
];

struct RxRing {
    buf: [u8; RX_CAP],
    head: usize,
    len: usize,
    dropped: u64,
}

impl RxRing {
    fn push(&mut self, b: u8) {
        if self.len == RX_CAP {
            self.dropped += 1;
            return;
        }
        self.buf[(self.head + self.len) % RX_CAP] = b;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let b = self.buf[self.head];
        self.head = (self.head + 1) % RX_CAP;
        self.len -= 1;
        Some(b)
    }
}

static PORTS: SpinLock<Vec<Uart>> = SpinLock::new(Vec::new());
static IRQS: SpinLock<Vec<IrqLine>> = SpinLock::new(Vec::new());
static RX: SpinLock<RxRing> = SpinLock::new(RxRing { buf: [0; RX_CAP], head: 0, len: 0, dropped: 0 });
static RX_WAIT: WaitQueue = WaitQueue::new();

struct Sink;
impl ConsoleSink for Sink {
    fn write_bytes(&self, bytes: &[u8]) {
        for u in PORTS.lock().iter() {
            for &b in bytes {
                if b == b'\n' {
                    u.put(b'\r');
                }
                u.put(b);
            }
            u.flush();
        }
    }
}
static SINK: Sink = Sink;

#[derive(Debug)]
pub enum InitError {
    NoConsole,
    Claim(ClaimError),
}

/// Returns the driver names in use, e.g. "esp-uart + esp-usb-serial-jtag".
pub fn init() -> Result<alloc::string::String, InitError> {
    let mut names = alloc::string::String::new();
    let mut last_err = None;
    for info in platform::devices().into_iter().filter(|d| CONSOLE_KINDS.contains(&d.kind) && !d.claimed) {
        let dev = match platform::claim(info.index) {
            Ok(d) => d,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let uart = Uart::new(dev.kind, dev.regs, dev.reg_shift);
        uart.init();
        if !names.is_empty() {
            names.push_str(" + ");
        }
        names.push_str(uart.name());
        PORTS.lock().push(uart);
        if let Some(irq) = dev.irq {
            irq.set_handler(on_irq);
            IRQS.lock().push(irq);
        }
    }
    if names.is_empty() {
        return Err(last_err.map(InitError::Claim).unwrap_or(InitError::NoConsole));
    }
    console::set_sink(&SINK);
    Ok(names)
}

/// Interrupt context: drain every port, wake readers. Never blocks.
fn on_irq() {
    for u in PORTS.lock().iter() {
        // Acknowledge first, then drain: a byte arriving after the drain
        // raises a fresh interrupt instead of being acknowledged unseen.
        u.ack();
        let mut rx = RX.lock();
        while let Some(b) = u.get() {
            rx.push(b);
        }
    }
    RX_WAIT.wake_all();
}

/// Blocks the calling task until a byte arrives on any console port.
pub fn read_byte() -> u8 {
    let mut got = None;
    RX_WAIT.wait_until(|| {
        got = RX.lock().pop();
        got.is_some()
    });
    got.unwrap_or(0)
}

pub fn dropped_bytes() -> u64 {
    RX.lock().dropped
}
