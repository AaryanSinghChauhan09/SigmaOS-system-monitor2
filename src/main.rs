#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-system-monitor — top/free/vmstat-style monitor.

use std::process::ExitCode;
use std::time::Duration;
use system_monitor2 as lib;

fn usage() -> ! {
    eprintln!("usage: sigmaos-system-monitor <cmd> [args]");
    eprintln!("  cpu                  CPU counters");
    eprintln!("  mem                  memory summary");
    eprintln!("  load                 load averages + uptime");
    eprintln!("  top [n] [secs]       top processes by CPU% (default 10, 1s)");
    eprintln!("  net                  interface counters");
    eprintln!("  disk                 disk I/O counters");
    eprintln!("  procs                process count by state");
    std::process::exit(2);
}

fn mib(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    match args[1].as_str() {
        "cpu" => {
            if let Some(c) = lib::cpu_counters() {
                println!(
                    "user={} nice={} system={} idle={} iowait={} irq={} softirq={} steal={}",
                    c.user, c.nice, c.system, c.idle, c.iowait, c.irq, c.softirq, c.steal
                );
                println!("total_jiffies={} busy={}", c.total(), c.busy());
            } else {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        "mem" => match lib::meminfo() {
            Some(m) => {
                println!("total:      {:>10.1} MiB", mib(m.total));
                println!(
                    "used:       {:>10.1} MiB ({:.1}%)",
                    mib(m.used()),
                    m.used_pct()
                );
                println!("free:       {:>10.1} MiB", mib(m.free));
                println!("available:  {:>10.1} MiB", mib(m.available));
                println!("buffers:    {:>10.1} MiB", mib(m.buffers));
                println!("cached:     {:>10.1} MiB", mib(m.cached));
                println!("swap total: {:>10.1} MiB", mib(m.swap_total));
                println!(
                    "swap used:  {:>10.1} MiB ({:.1}%)",
                    mib(m.swap_total - m.swap_free),
                    m.swap_used_pct()
                );
                println!("slab:       {:>10.1} MiB", mib(m.slab));
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        },
        "load" => match (lib::loadavg(), lib::uptime()) {
            (Some(l), Some(u)) => {
                println!(
                    "load: {:.2} {:.2} {:.2}  tasks: {}/{}",
                    l.l1, l.l5, l.l15, l.running, l.total
                );
                println!("uptime: {:.0}s ({:.1}h)", u, u / 3600.0);
                ExitCode::SUCCESS
            }
            _ => ExitCode::FAILURE,
        },
        "top" => {
            let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);
            let secs: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
            let (cpu, procs) = lib::sample(Duration::from_secs(secs));
            println!("cpu: {:.1}%  ({} processes)", cpu, procs.len());
            println!(
                "{:>7} {:>6} {:>8} {:<12} COMM",
                "PID", "CPU%", "RSS_MB", "STATE"
            );
            for (p, pct) in procs.iter().take(n) {
                println!(
                    "{:>7} {:>6.1} {:>8.1} {:<12} {}",
                    p.pid,
                    pct,
                    p.rss_pages as f64 * 4.0 / 1024.0,
                    lib::state_name(p.state),
                    p.comm
                );
            }
            ExitCode::SUCCESS
        }
        "net" => {
            let m = lib::net_dev();
            if m.is_empty() {
                return ExitCode::FAILURE;
            }
            for (name, d) in &m {
                println!(
                    "{:<12} rx={:>12}B tx={:>12}B rx_err={} tx_err={}",
                    name, d.rx_bytes, d.tx_bytes, d.rx_errs, d.tx_errs
                );
            }
            ExitCode::SUCCESS
        }
        "disk" => {
            let m = lib::diskstats();
            if m.is_empty() {
                return ExitCode::FAILURE;
            }
            for (name, d) in &m {
                println!(
                    "{:<12} read={:>10} sectors write={:>10} in_flight={}",
                    name, d.read_sectors, d.write_sectors, d.ios_in_progress
                );
            }
            ExitCode::SUCCESS
        }
        "procs" => {
            let procs = lib::scan_processes();
            let mut by_state: std::collections::BTreeMap<char, usize> = Default::default();
            for p in &procs {
                *by_state.entry(p.state).or_insert(0) += 1;
            }
            println!("{} processes", procs.len());
            for (s, n) in by_state {
                println!("  {} {:<12} {}", s, lib::state_name(s), n);
            }
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
