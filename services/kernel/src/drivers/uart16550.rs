//! 16550 UART console driver, written against OXF capabilities only:
//! an `IoPortRange` for the registers and an `IrqLine` for receive.

use oxf::console::{self, ConsoleSink};
use oxf::io::{ClaimError, IoPortRange};
use oxf::irq::IrqLine;
use oxf::sync::SpinLock;
use oxf::task::WaitQueue;

const DATA: u16 = 0;
const IER: u16 = 1;
const FCR: u16 = 2;
const LCR: u16 = 3;
const MCR: u16 = 4;
const LSR: u16 = 5;

const RX_CAP: usize = 256;

struct Uart {
    ports: IoPortRange,
}

impl Uart {
    fn put(&self, b: u8) {
        let mut spins = 0;
        while self.ports.read8(LSR) & 0x20 == 0 && spins < 100_000 {
            spins += 1;
        }
        self.ports.write8(DATA, b);
    }
}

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
    Ports(ClaimError),
    IrqBusy,
}

pub fn init() -> Result<(), InitError> {
    let ports = IoPortRange::claim(0x3F8, 8).map_err(InitError::Ports)?;
    ports.write8(IER, 0x00);
    ports.write8(LCR, 0x80); // DLAB
    ports.write8(DATA, 0x01); // divisor 1 = 115200 baud
    ports.write8(IER, 0x00);
    ports.write8(LCR, 0x03); // 8N1
    ports.write8(FCR, 0xC7); // FIFO on, cleared, 14-byte trigger
    ports.write8(MCR, 0x0B); // DTR | RTS | OUT2 (OUT2 gates the IRQ)
    ports.write8(IER, 0x01); // interrupt on received data
    *UART.lock() = Some(Uart { ports });

    let irq = IrqLine::claim(4).ok_or(InitError::IrqBusy)?;
    irq.set_handler(on_irq);
    *IRQ.lock() = Some(irq);

    console::set_sink(&SINK);
    Ok(())
}

/// Interrupt context: drain the FIFO, wake readers. Never blocks.
fn on_irq() {
    if let Some(u) = UART.lock().as_ref() {
        let mut rx = RX.lock();
        while u.ports.read8(LSR) & 0x01 != 0 {
            rx.push(u.ports.read8(DATA));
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
