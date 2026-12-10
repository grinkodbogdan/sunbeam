//! Console service: picks the first UART in the platform description,
//! claims it (registers + IRQ) and becomes the kernel console.

use super::uart::Uart;
use oxf::console::{self, ConsoleSink};
use oxf::io::ClaimError;
use oxf::irq::IrqLine;
use oxf::platform::{self, DeviceKind};
use oxf::sync::SpinLock;
use oxf::task::WaitQueue;

const RX_CAP: usize = 256;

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

static UART: SpinLock<Option<Uart>> = SpinLock::new(None);
static IRQ: SpinLock<Option<IrqLine>> = SpinLock::new(None);
static RX: SpinLock<RxRing> = SpinLock::new(RxRing { buf: [0; RX_CAP], head: 0, len: 0, dropped: 0 });
static RX_WAIT: WaitQueue = WaitQueue::new();

struct Sink;
impl ConsoleSink for Sink {
    fn write_bytes(&self, bytes: &[u8]) {
        if let Some(u) = UART.lock().as_ref() {
            for &b in bytes {
                if b == b'\n' {
                    u.put(b'\r');
                }
                u.put(b);
            }
        }
    }
}
static SINK: Sink = Sink;

#[derive(Debug)]
pub enum InitError {
    NoUart,
    Claim(ClaimError),
}

pub fn init() -> Result<&'static str, InitError> {
    let uarts = [DeviceKind::Uart16550, DeviceKind::Pl011, DeviceKind::CmsdkUart];
    let info = platform::devices()
        .into_iter()
        .find(|d| uarts.contains(&d.kind) && !d.claimed)
        .ok_or(InitError::NoUart)?;
    let dev = platform::claim(info.index).map_err(InitError::Claim)?;
    let uart = Uart::new(dev.kind, dev.regs, dev.reg_shift);
    uart.init();
    let name = uart.name();
    *UART.lock() = Some(uart);
    if let Some(irq) = dev.irq {
        irq.set_handler(on_irq);
        *IRQ.lock() = Some(irq);
    }
    console::set_sink(&SINK);
    Ok(name)
}

/// Interrupt context: drain the FIFO, wake readers. Never blocks.
fn on_irq() {
    if let Some(u) = UART.lock().as_ref() {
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

/// Blocks the calling task until a byte arrives.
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
