//! /proc: generated views of the process table and the system, enough for
//! BusyBox `ps`, `free`, `uptime`, `top`-style tools.

use crate::process::{self, ProcInfo};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use sunbeam_kernel::vfs::{self, Inode};

fn file(f: impl Fn() -> String + Send + Sync + 'static) -> Arc<Inode> {
    Inode::new_generated(Arc::new(move || f().into_bytes()))
}

fn meminfo() -> String {
    let f = sbf::mem::frame::stats();
    let kb = |frames: usize| frames * sbf::mem::frame::FRAME_SIZE / 1024;
    let heap = sbf::mem::heap::stats();
    format!(
        "MemTotal:       {:8} kB\nMemFree:        {:8} kB\nMemAvailable:   {:8} kB\nBuffers:               0 kB\nCached:                0 kB\nSwapCached:            0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\nShmem:                 0 kB\nSlab:           {:8} kB\nSReclaimable:          0 kB\n",
        kb(f.managed),
        kb(f.free),
        kb(f.free),
        heap.total / 1024
    )
}

fn uptime() -> String {
    let us = sbf::time::uptime_us();
    format!("{}.{:02} 0.00\n", us / 1_000_000, (us / 10_000) % 100)
}

fn state(p: &ProcInfo) -> char {
    if p.status.lock().is_some() {
        'Z'
    } else if process::current_pid() == Some(p.pid) {
        'R'
    } else {
        'S'
    }
}

fn pid_stat(p: &ProcInfo) -> String {
    let (vsz, rss) = *p.mem_kb.lock();
    format!(
        "{} ({}) {} {} {} {} {} {} 0 0 0 0 0 0 0 0 0 20 0 1 0 0 {} {} 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n",
        p.pid,
        p.name.lock(),
        state(p),
        p.ppid.lock(),
        p.pgid.lock(),
        p.sid.lock(),
        (5 << 8) | 1,
        crate::tty::foreground(),
        vsz * 1024,
        rss / 4
    )
}

fn pid_status(p: &ProcInfo) -> String {
    let (vsz, rss) = *p.mem_kb.lock();
    let st = match state(p) {
        'R' => "R (running)",
        'Z' => "Z (zombie)",
        _ => "S (sleeping)",
    };
    format!(
        "Name:\t{}\nState:\t{}\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t1\n",
        p.name.lock(),
        st,
        p.pid,
        p.pid,
        p.ppid.lock(),
        vsz,
        rss
    )
}

fn pid_dir(p: Arc<ProcInfo>) -> Arc<Inode> {
    Inode::new_generated_dir(Arc::new(move || {
        let (a, b, c, d, e) = (p.clone(), p.clone(), p.clone(), p.clone(), p.clone());
        alloc::vec![
            ("stat".to_string(), file(move || pid_stat(&a))),
            ("status".to_string(), file(move || pid_status(&b))),
            ("cmdline".to_string(), Inode::new_generated(Arc::new(move || c.cmdline.lock().clone().into_bytes()))),
            ("comm".to_string(), file(move || format!("{}\n", d.name.lock()))),
            ("exe".to_string(), Inode::new_generated_link(Arc::new(move || e.exe.lock().clone().into_bytes()))),
        ]
    }))
}

fn root_entries() -> Vec<(String, Arc<Inode>)> {
    #[allow(unused_mut)]
    let mut v: Vec<(String, Arc<Inode>)> = alloc::vec![
        ("meminfo".to_string(), file(meminfo)),
        ("uptime".to_string(), file(uptime)),
        ("cmdline".to_string(), file(|| sbf::platform::with_cmdline(|c| alloc::format!("{}\n", c)))),
        ("version".to_string(), file(|| "Linux version 6.8.0-sunbeam (Sunbeam framekernel, Linux personality) #1\n".to_string())),
        ("loadavg".to_string(), file(|| format!("0.00 0.00 0.00 1/{} 0\n", process::all().len()))),
        ("cpuinfo".to_string(), file(|| format!("processor\t: 0\nmodel name\t: {}\ncpu MHz\t\t: {}\n\n", sbf::platform::cpu_name(), sbf::time::cycle_hz() / 1_000_000))),
        ("mounts".to_string(), file(|| "rootfs / ramfs rw 0 0\nproc /proc proc rw 0 0\nsysfs /sys sysfs rw 0 0\n".to_string())),
        (
            "bus".to_string(),
            Inode::new_generated_dir(Arc::new(|| {
                alloc::vec![(
                    "pci".to_string(),
                    Inode::new_generated_dir(Arc::new(|| alloc::vec![("devices".to_string(), file(crate::sysfs::proc_pci_devices))])),
                )]
            })),
        ),
        ("self".to_string(), Inode::new_generated_link(Arc::new(|| process::current_pid().unwrap_or(0).to_string().into_bytes()))),
    ];
    // the kernel log kept in RAM (phones): this boot's and the last one's
    #[cfg(target_arch = "aarch64")]
    {
        v.push(("sbflog".to_string(), Inode::new_generated(Arc::new(sbf::console::boot_log))));
        v.push(("last_kmsg".to_string(), Inode::new_generated(Arc::new(|| sbf::console::last_boot_log().to_vec()))));
    }
    for p in process::all() {
        v.push((p.pid.to_string(), pid_dir(p)));
    }
    v
}

pub fn mount() {
    let root = vfs::root();
    let _ = root.unlink("proc", true);
    let _ = root.link("proc", Inode::new_generated_dir(Arc::new(root_entries)));
}
