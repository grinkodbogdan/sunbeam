//! Kernel shell. Phase-0 stand-in for "first usable userspace" until the
//! Linux personality (phase 1) can run a real one.

use crate::drivers::console;
use alloc::string::String;
use alloc::vec::Vec;
use sbf::mem::{frame, heap};
use sbf::{bootchart, debug, kprint, kprintln, platform, power, task, time};

const BOOT_BUDGET_US: u64 = 500_000;
const PROMPT: &str = "sunbeam> ";

pub fn run() {
    kprintln!();
    kprintln!("{} 0.2 on {} ({}) - type 'help'", platform::profile_name(), platform::arch_name(), platform::board());
    kprint!("{}", PROMPT);
    bootchart::mark("shell ready");
    let mut line = String::new();
    loop {
        let b = console::read_byte();
        match b {
            b'\r' | b'\n' => {
                kprintln!();
                execute(line.trim());
                line.clear();
                kprint!("{}", PROMPT);
            }
            0x7F | 0x08 => {
                if line.pop().is_some() {
                    kprint!("\x08 \x08");
                }
            }
            0x20..=0x7E if line.len() < 120 => {
                line.push(b as char);
                kprint!("{}", b as char);
            }
            _ => {}
        }
    }
}

fn execute(line: &str) {
    let mut words = line.split_whitespace();
    let Some(cmd) = words.next() else { return };
    let args: Vec<&str> = words.collect();
    match cmd {
        "help" => help(),
        "mem" => mem(),
        "ps" => ps(),
        "boot" => boot_chart(),
        "uptime" => uptime(),
        "echo" => kprintln!("{}", args.join(" ")),
        "spawn" => spawn_workers(args.first().and_then(|a| a.parse().ok()).unwrap_or(1)),
        "hog" => hog(args.first().and_then(|a| a.parse().ok()).unwrap_or(1000)),
        "alloc" => alloc_test(args.first().and_then(|a| a.parse().ok()).unwrap_or(256)),
        "int3" => {
            debug::breakpoint();
            kprintln!("back from breakpoint");
        }
        "panic" => panic!("requested from shell"),
        "halt" | "poweroff" => {
            kprintln!("halting");
            power::shutdown()
        }
        "reboot" => power::reboot(),
        "about" => about(),
        _ => kprintln!("unknown command '{}' - try 'help'", cmd),
    }
}

fn help() {
    kprintln!("  mem          memory map and how the RAM is used");
    kprintln!("  ps           kernel tasks");
    kprintln!("  boot         boot chart (BOOT-5)");
    kprintln!("  uptime       time since kernel entry");
    kprintln!("  spawn [n]    start n demo tasks (sleep/wake/exit)");
    kprintln!("  hog [ms]     busy task that never yields (preemption test)");
    kprintln!("  alloc [KiB]  allocate and free a heap buffer");
    kprintln!("  int3         raise and handle a breakpoint exception");
    kprintln!("  echo ...     print arguments");
    kprintln!("  about        build and platform info");
    kprintln!("  panic        trigger a kernel panic");
    kprintln!("  halt|reboot  power off / restart");
}

fn kib(frames: usize) -> usize {
    frames * frame::FRAME_SIZE / 1024
}

fn mem() {
    kprintln!("Firmware memory map:");
    platform::with_memory_map(|regions| {
        for r in regions {
            kprintln!(
                "  {:#012x}-{:#012x}  {:<12} {:>8} KiB",
                r.base,
                r.base + r.len - 1,
                r.kind.as_str(),
                r.len / 1024
            );
        }
    });
    let f = frame::stats();
    let h = heap::stats();
    let (ks, ke) = sbf::mem::kernel_image();
    let used = f.managed - f.free - f.firmware;
    kprintln!("RAM managed by SBF: {} KiB", kib(f.managed));
    kprintln!("  kernel image  {:>6} KiB  ({:#x}-{:#x}, incl. boot stacks)", kib(f.kernel_image), ks, ke);
    kprintln!("  frame bitmap  {:>6} KiB", kib(f.metadata));
    kprintln!("  firmware      {:>6} KiB  (reserved by boot firmware)", kib(f.firmware));
    kprintln!("  kernel heap   {:>6} KiB  ({} B used, peak {} B, {} region(s))", kib(f.heap), h.used, h.peak, h.regions);
    kprintln!("  task stacks   {:>6} KiB", kib(f.stacks));
    kprintln!("  other         {:>6} KiB", kib(f.other));
    kprintln!("  free          {:>6} KiB", kib(f.free));
    kprintln!("Kernel uses {} KiB of {} KiB ({}%)", kib(used), kib(f.managed), used * 100 / f.managed.max(1));
}

fn ps() {
    kprintln!("  ID  STATE     SWITCHES  STACK  NAME");
    for t in task::snapshot() {
        kprintln!(
            "  {:>2}  {:<8}  {:>8}  {:>4}K  {}",
            t.id.as_u32(),
            t.state.as_str(),
            t.switches,
            t.stack_bytes / 1024,
            t.name
        );
    }
    kprintln!("policy: {}", task::policy_name());
}

fn fmt_ms(us: u64) -> (u64, u64) {
    (us / 1000, us % 1000)
}

fn boot_chart() {
    kprintln!("Boot chart, from kernel entry (counter {} MHz):", time::cycle_hz() / 1_000_000);
    let mut prev = 0;
    let mut last = 0;
    bootchart::for_each(|stage, us| {
        let (a, b) = fmt_ms(us);
        let (da, db) = fmt_ms(us - prev);
        kprintln!("  {:<20} at {:>4}.{:03} ms  (+{}.{:03})", stage, a, b, da, db);
        prev = us;
        last = us;
    });
    let (a, b) = fmt_ms(last);
    let verdict = if last <= BOOT_BUDGET_US { "within" } else { "OVER" };
    kprintln!("Kernel entry to shell: {}.{:03} ms ({} the 500 ms budget)", a, b, verdict);
}

fn uptime() {
    let (a, b) = fmt_ms(time::uptime_us());
    kprintln!("up {}.{:03} ms, {} ticks", a, b, time::ticks());
}

fn spawn_workers(n: usize) {
    for i in 0..n.min(8) {
        let r = task::spawn("worker", move || {
            for round in 1..=3 {
                kprintln!("[worker {}] round {} (task {})", i, round, task::current().as_u32());
                task::sleep_ms(100);
            }
            kprintln!("[worker {}] done", i);
        });
        if let Err(e) = r {
            kprintln!("spawn failed: {:?}", e);
        }
    }
}

fn hog(ms: u64) {
    let r = task::spawn("hog", move || {
        let start = time::Instant::now();
        let mut spins: u64 = 0;
        while start.elapsed_us() < ms * 1000 {
            spins = spins.wrapping_add(1);
            core::hint::spin_loop();
        }
        kprintln!("[hog] done after {} ms ({} spins, never yielded)", ms, spins);
    });
    match r {
        Ok(id) => kprintln!("hog started as task {}", id.as_u32()),
        Err(e) => kprintln!("spawn failed: {:?}", e),
    }
}

fn alloc_test(kib_req: usize) {
    let before = heap::stats();
    let mut v: Vec<u8> = Vec::new();
    if v.try_reserve_exact(kib_req * 1024).is_err() {
        kprintln!("allocation of {} KiB failed (out of memory) - kernel still fine", kib_req);
        return;
    }
    v.resize(kib_req * 1024, 0xA5);
    let ok = v.iter().all(|&b| b == 0xA5);
    let during = heap::stats();
    drop(v);
    let after = heap::stats();
    kprintln!(
        "allocated {} KiB: pattern {}, heap {} -> {} KiB, used after free {} B (was {} B)",
        kib_req,
        if ok { "ok" } else { "CORRUPT" },
        before.total / 1024,
        during.total / 1024,
        after.used,
        before.used
    );
}

fn about() {
    kprintln!("{} - framekernel, SBF + safe-Rust services", platform::profile_name());
    kprintln!("  arch {}, board {}, cpu {}, loader {}", platform::arch_name(), platform::board(), platform::cpu_name(), platform::loader());
    for d in platform::devices() {
        kprintln!("  device {}: {} irq {:?}{}", d.index, d.kind.as_str(), d.irq, if d.claimed { " (claimed)" } else { "" });
    }
    platform::with_cmdline(|c| kprintln!("  cmdline: {}", c));
    kprintln!("  scheduler: {}, uart rx drops: {}", task::policy_name(), console::dropped_bytes());
}
