//! The console as a Linux terminal: termios, line discipline, signals.
//!
//! A kernel task reads console bytes as they arrive, so Ctrl-C reaches the
//! foreground process group even when nobody is reading. Canonical mode
//! (line editing with echo) and raw mode (as BusyBox line editing uses)
//! follow the termios flags the program sets.

use crate::process;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::task::{self, WaitQueue};
use sunbeam_kernel::drivers::console;
use sunbeam_kernel::vfs::errno::*;

// termios flags (Linux values)
const ICRNL: u32 = 0o400;
const OPOST: u32 = 1;
const ONLCR: u32 = 4;
const ISIG: u32 = 1;
const ICANON: u32 = 2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;

pub const TERMIOS_SIZE: usize = 36;

struct Tty {
    termios: [u8; TERMIOS_SIZE],
    input: VecDeque<u8>,
    line: Vec<u8>,
    eof: bool,
    fg_pgrp: u32,
}

fn default_termios() -> [u8; TERMIOS_SIZE] {
    let mut t = [0u8; TERMIOS_SIZE];
    t[0..4].copy_from_slice(&(ICRNL | 0o2000).to_le_bytes()); // ICRNL | IXON
    t[4..8].copy_from_slice(&(OPOST | ONLCR).to_le_bytes());
    t[8..12].copy_from_slice(&(0o17u32 | 0o60 | 0o200).to_le_bytes()); // B38400 CS8 CREAD
    t[12..16].copy_from_slice(&(ISIG | ICANON | ECHO | ECHOE | 0o40 | 0o1000 | 0o4000 | 0o100000).to_le_bytes());
    let cc = &mut t[17..36];
    cc[VINTR] = 3;
    cc[VQUIT] = 0x1C;
    cc[VERASE] = 0x7F;
    cc[VKILL] = 0x15;
    cc[VEOF] = 4;
    cc[6] = 1; // VMIN
    cc[8] = 0x11; // VSTART
    cc[9] = 0x13; // VSTOP
    cc[10] = 0x1A; // VSUSP
    cc[14] = 0x17; // VWERASE
    t
}

static TTY: SpinLock<Option<Tty>> = SpinLock::new(None);
static READY: WaitQueue = WaitQueue::new();
/// Bytes received so far.
static ARRIVED: SpinLock<u32> = SpinLock::new(0);

fn with<R>(f: impl FnOnce(&mut Tty) -> R) -> R {
    let mut g = TTY.lock();
    let t = g.get_or_insert_with(|| Tty {
        termios: default_termios(),
        input: VecDeque::new(),
        line: Vec::new(),
        eof: false,
        fg_pgrp: 0,
    });
    f(t)
}

fn flag(t: &Tty, off: usize) -> u32 {
    u32::from_le_bytes(t.termios[off..off + 4].try_into().unwrap_or([0; 4]))
}

pub fn start() {
    with(|_| ());
    let _ = task::spawn("tty", || loop {
        input(console::read_byte());
    });
}

pub fn wake() {
    READY.wake_all();
}

fn echo(bytes: &[u8]) {
    sbf::console::write_bytes(bytes);
}

/// Line discipline for one received byte.
fn input(mut b: u8) {
    let mut signal_to = None;
    let mut out: Vec<u8> = Vec::new();
    with(|t| {
        let (iflag, lflag) = (flag(t, 0), flag(t, 12));
        let cc = |i: usize| t.termios[17 + i];
        if iflag & ICRNL != 0 && b == b'\r' {
            b = b'\n';
        }
        if lflag & ISIG != 0 && (b == cc(VINTR) || b == cc(VQUIT)) {
            signal_to = Some((t.fg_pgrp, if b == cc(VINTR) { process::SIGINT } else { process::SIGQUIT }));
            t.line.clear();
            out.extend_from_slice(b"^C\n");
            return;
        }
        let echo_on = lflag & ECHO != 0;
        if lflag & ICANON == 0 {
            t.input.push_back(b);
            if echo_on {
                out.push(b);
            }
            return;
        }
        if b == cc(VERASE) || b == 0x08 {
            if t.line.pop().is_some() && echo_on {
                out.extend_from_slice(b"\x08 \x08");
            }
        } else if b == cc(VKILL) {
            for _ in 0..t.line.len() {
                if echo_on {
                    out.extend_from_slice(b"\x08 \x08");
                }
            }
            t.line.clear();
        } else if b == cc(VEOF) {
            if t.line.is_empty() {
                t.eof = true;
            } else {
                let l: Vec<u8> = t.line.drain(..).collect();
                t.input.extend(l);
            }
        } else if b == b'\n' {
            t.line.push(b'\n');
            let l: Vec<u8> = t.line.drain(..).collect();
            t.input.extend(l);
            if echo_on {
                out.push(b'\n');
            }
        } else {
            t.line.push(b);
            if echo_on {
                out.push(b);
            }
        }
    });
    if !out.is_empty() {
        echo(&out);
    }
    if let Some((pg, sig)) = signal_to {
        process::signal_group(pg, sig);
    }
    {
        let mut n = ARRIVED.lock();
        *n = n.wrapping_add(1);
    }
    READY.wake_all();
    process::EVENTS.wake_all(); // poll, select, epoll
}

#[cfg(target_pointer_width = "64")]
pub fn arrivals() -> u32 {
    *ARRIVED.lock()
}

pub fn readable() -> bool {
    with(|t| !t.input.is_empty() || t.eof)
}

pub fn read(buf: &mut [u8], nonblock: bool, interrupted: &dyn Fn() -> bool) -> Result<usize, Errno> {
    loop {
        let got = with(|t| {
            if !t.input.is_empty() {
                let canon = flag(t, 12) & ICANON != 0;
                let mut n = 0;
                while n < buf.len() {
                    let Some(c) = t.input.pop_front() else { break };
                    buf[n] = c;
                    n += 1;
                    if canon && c == b'\n' {
                        break;
                    }
                }
                Some(n)
            } else if t.eof {
                t.eof = false;
                Some(0)
            } else {
                None
            }
        });
        if let Some(n) = got {
            return Ok(n);
        }
        if nonblock {
            return Err(EAGAIN);
        }
        if interrupted() {
            return Err(EINTR);
        }
        READY.wait_until(|| readable() || interrupted());
    }
}

pub fn write(data: &[u8]) -> usize {
    echo(data);
    data.len()
}

pub fn get_termios() -> [u8; TERMIOS_SIZE] {
    with(|t| t.termios)
}

pub fn set_termios(v: &[u8]) {
    with(|t| {
        let n = v.len().min(TERMIOS_SIZE);
        t.termios[..n].copy_from_slice(&v[..n]);
    })
}

pub fn foreground() -> u32 {
    with(|t| t.fg_pgrp)
}

pub fn set_foreground(pgrp: u32) {
    with(|t| t.fg_pgrp = pgrp)
}
