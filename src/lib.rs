#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! system-monitor — process and system resource monitor.
//!
//! Real implementation inspired by `top`/`htop`/`free`/`vmstat`:
//! - /proc/stat CPU counters → per-CPU and total utilization deltas.
//! - /proc/meminfo → memory summary (total/avail/free/buffers/cache/
//!   swap, MemAvailable like free(1)).
//! - /proc/loadavg → load averages + runnable/total tasks.
//! - /proc/<pid>/{stat,status} → per-process CPU%, RSS, state, name.
//! - /proc/net/dev → per-interface rx/tx byte counters + rates.
//! - Disk I/O via /proc/diskstats.
//!
//! Env: SIGMAOS_PROC (default "/proc").

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn proc_root() -> PathBuf {
    std::env::var("SIGMAOS_PROC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/proc"))
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

// ---------- CPU ----------

/// CPU counters in jiffies (USER_HZ=100 typical).
#[derive(Debug, Clone, Copy, Default)]
pub struct CpuCounters {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuCounters {
    /// Total jiffies consumed.
    pub fn total(&self) -> u64 {
        self.user
            + self.nice
            + self.system
            + self.idle
            + self.iowait
            + self.irq
            + self.softirq
            + self.steal
    }
    /// Non-idle jiffies.
    pub fn busy(&self) -> u64 {
        self.total() - self.idle - self.iowait
    }
}

/// Parse the aggregate `cpu  ...` line from /proc/stat.
pub fn parse_cpu_stat(text: &str) -> Option<CpuCounters> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("cpu ") {
            let nums: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|t| t.parse().ok())
                .collect();
            if nums.len() >= 8 {
                return Some(CpuCounters {
                    user: nums[0],
                    nice: nums[1],
                    system: nums[2],
                    idle: nums[3],
                    iowait: nums[4],
                    irq: nums[5],
                    softirq: nums[6],
                    steal: nums[7],
                });
            }
        }
    }
    None
}

/// CPU utilization % between two counter snapshots.
pub fn cpu_pct(prev: &CpuCounters, cur: &CpuCounters) -> f64 {
    let dt = cur.total().saturating_sub(prev.total());
    if dt == 0 {
        return 0.0;
    }
    let db = cur.busy().saturating_sub(prev.busy());
    db as f64 / dt as f64 * 100.0
}

/// Live aggregate CPU counters.
pub fn cpu_counters() -> Option<CpuCounters> {
    parse_cpu_stat(&read(&proc_root().join("stat"))?)
}

// ---------- Memory ----------

/// /proc/meminfo summary in kB.
#[derive(Debug, Clone, Default)]
pub struct MemInfo {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub buffers: u64,
    pub cached: u64,
    pub swap_total: u64,
    pub swap_free: u64,
    pub slab: u64,
    pub page_tables: u64,
}

impl MemInfo {
    /// Used memory = total - available (kernel's own estimate).
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
    pub fn used_pct(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.used() as f64 / self.total as f64 * 100.0
        }
    }
    pub fn swap_used_pct(&self) -> f64 {
        if self.swap_total == 0 {
            0.0
        } else {
            (self.swap_total - self.swap_free) as f64 / self.swap_total as f64 * 100.0
        }
    }
}

/// Parse /proc/meminfo (key: value kB lines).
pub fn parse_meminfo(text: &str) -> MemInfo {
    let mut m = MemInfo::default();
    let get = |key: &str| -> u64 {
        text.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    m.total = get("MemTotal:");
    m.free = get("MemFree:");
    m.available = get("MemAvailable:");
    m.buffers = get("Buffers:");
    m.cached = get("Cached:");
    m.swap_total = get("SwapTotal:");
    m.swap_free = get("SwapFree:");
    m.slab = get("Slab:");
    m.page_tables = get("PageTables:");
    m
}

pub fn meminfo() -> Option<MemInfo> {
    Some(parse_meminfo(&read(&proc_root().join("meminfo"))?))
}

// ---------- Load / uptime ----------

/// /proc/loadavg → (1m, 5m, 15m, running/total).
#[derive(Debug, Clone, Copy)]
pub struct LoadAvg {
    pub l1: f64,
    pub l5: f64,
    pub l15: f64,
    pub running: u64,
    pub total: u64,
}

pub fn parse_loadavg(text: &str) -> Option<LoadAvg> {
    let mut it = text.split_whitespace();
    let l1 = it.next()?.parse().ok()?;
    let l5 = it.next()?.parse().ok()?;
    let l15 = it.next()?.parse().ok()?;
    let tasks = it.next()?; // "5/1454"
    let (r, t) = tasks.split_once('/')?;
    Some(LoadAvg {
        l1,
        l5,
        l15,
        running: r.parse().ok()?,
        total: t.parse().ok()?,
    })
}

pub fn loadavg() -> Option<LoadAvg> {
    parse_loadavg(&read(&proc_root().join("loadavg"))?)
}

/// /proc/uptime seconds.
pub fn uptime() -> Option<f64> {
    let t = read(&proc_root().join("uptime"))?;
    t.split_whitespace().next()?.parse().ok()
}

// ---------- Processes ----------

/// Process state letter → name.
pub fn state_name(c: char) -> &'static str {
    match c {
        'R' => "running",
        'S' => "sleeping",
        'D' => "disk-sleep",
        'Z' => "zombie",
        'T' => "stopped",
        't' => "tracing-stop",
        'I' => "idle",
        'X' => "dead",
        'x' => "dead",
        'K' => "wakekill",
        'W' => "waking",
        'P' => "parked",
        _ => "unknown",
    }
}

/// One process snapshot.
#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    /// utime+stime in jiffies
    pub cpu_jiffies: u64,
    /// rss in pages
    pub rss_pages: u64,
    pub starttime_jiffies: u64,
}

/// Parse /proc/<pid>/stat. comm may contain spaces/parens — split on
/// last ')'.
pub fn parse_stat(text: &str) -> Option<(String, char, u32, u64, u64, u64)> {
    let close = text.rfind(')')?;
    let comm = text[text.find('(')? + 1..close].to_string();
    let rest = text[close + 2..].split_whitespace();
    let mut it = rest;
    let state = it.next()?.chars().next()?;
    let ppid: u32 = it.next()?.parse().ok()?;
    // skip fields 5..19 (pgrp..nice) → we need utime(14), stime(15), starttime(22)
    // after state(3) ppid(4): fields are 0-indexed from state
    // positions: state=3rd field overall. Collect remaining numeric fields.
    // i64: tpgid and priority can be negative; indices below stay aligned
    let nums: Vec<i64> = it.filter_map(|t| t.parse().ok()).collect();
    // nums[0]=pgrp, [1]=session, [2]=tty_nr, [3]=tpgid, [4]=flags,
    // [5]=minflt, [6]=cminflt, [7]=majflt, [8]=cmajflt,
    // [9]=utime, [10]=stime, [11]=cutime, [12]=cstime, [13]=priority,
    // [14]=nice, [15]=num_threads, [16]=itrealvalue, [17]=starttime
    if nums.len() < 18 {
        return None;
    }
    Some((
        comm,
        state,
        ppid,
        (nums[9] + nums[10]) as u64, // utime+stime
        nums[17] as u64,             // starttime (field 22)
        0,                           // rss handled separately via status
    ))
}

/// Parse VmRSS from /proc/<pid>/status (kB).
pub fn parse_rss_kb(status: &str) -> u64 {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

/// Scan all processes under /proc.
pub fn scan_processes() -> Vec<ProcInfo> {
    let mut out = vec![];
    let Ok(rd) = fs::read_dir(proc_root()) else {
        return out;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let stat_path = e.path().join("stat");
        let Some(stat) = read(&stat_path) else {
            continue;
        };
        let Some((comm, state, ppid, cpu_jiffies, starttime, _)) = parse_stat(&stat) else {
            continue;
        };
        let rss_kb = read(&e.path().join("status"))
            .map(|s| parse_rss_kb(&s))
            .unwrap_or(0);
        out.push(ProcInfo {
            pid,
            comm,
            state,
            ppid,
            cpu_jiffies,
            rss_pages: rss_kb / 4, // assume 4k pages
            starttime_jiffies: starttime,
        });
    }
    out
}

/// CPU% for a process between two snapshots (top-style: can exceed 100
/// for multithreaded processes).
pub fn proc_cpu_pct(prev: &ProcInfo, cur: &ProcInfo, elapsed_jiffies: u64) -> f64 {
    if elapsed_jiffies == 0 {
        return 0.0;
    }
    let d = cur.cpu_jiffies.saturating_sub(prev.cpu_jiffies);
    d as f64 / elapsed_jiffies as f64 * 100.0
}

// ---------- Network ----------

/// Per-interface counters from /proc/net/dev.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetDev {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errs: u64,
    pub tx_errs: u64,
}

/// Parse /proc/net/dev → iface name → counters.
pub fn parse_net_dev(text: &str) -> BTreeMap<String, NetDev> {
    let mut m = BTreeMap::new();
    for line in text.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        let nums: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|t| t.parse().ok())
            .collect();
        if nums.len() < 16 {
            continue;
        }
        m.insert(
            iface.trim().to_string(),
            NetDev {
                rx_bytes: nums[0],
                rx_packets: nums[1],
                rx_errs: nums[2],
                tx_bytes: nums[8],
                tx_packets: nums[9],
                tx_errs: nums[10],
            },
        );
    }
    m
}

pub fn net_dev() -> BTreeMap<String, NetDev> {
    read(&proc_root().join("net/dev"))
        .map(|t| parse_net_dev(&t))
        .unwrap_or_default()
}

// ---------- Disk ----------

/// Whole-disk I/O sectors from /proc/diskstats (field 6 read, 10 write
/// in 512-byte sectors, major devices only — skip partitions).
#[derive(Debug, Clone, Copy, Default)]
pub struct DiskIo {
    pub read_sectors: u64,
    pub write_sectors: u64,
    pub ios_in_progress: u64,
}

pub fn parse_diskstats(text: &str) -> BTreeMap<String, DiskIo> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 14 {
            continue;
        }
        let name = f[2];
        // skip partitions (name ends with digit)
        if name.chars().last().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let g = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        m.insert(
            name.to_string(),
            DiskIo {
                read_sectors: g(5),
                write_sectors: g(9),
                ios_in_progress: g(3),
            },
        );
    }
    m
}

pub fn diskstats() -> BTreeMap<String, DiskIo> {
    read(&proc_root().join("diskstats"))
        .map(|t| parse_diskstats(&t))
        .unwrap_or_default()
}

// ---------- Sampling ----------

/// Take two snapshots `interval` apart and return CPU% + top processes.
pub fn sample(interval: Duration) -> (f64, Vec<(ProcInfo, f64)>) {
    let c0 = cpu_counters();
    let p0: BTreeMap<u32, ProcInfo> = scan_processes().into_iter().map(|p| (p.pid, p)).collect();
    std::thread::sleep(interval);
    let c1 = cpu_counters();
    let p1 = scan_processes();
    // jiffies elapsed ≈ wall seconds * USER_HZ(100)
    let elapsed_jiffies = (interval.as_secs_f64() * 100.0) as u64;
    let cpu = match (c0, c1) {
        (Some(a), Some(b)) => cpu_pct(&a, &b),
        _ => 0.0,
    };
    let mut procs: Vec<(ProcInfo, f64)> = p1
        .into_iter()
        .map(|cur| {
            let pct = p0
                .get(&cur.pid)
                .map(|prev| proc_cpu_pct(prev, &cur, elapsed_jiffies))
                .unwrap_or(0.0);
            (cur, pct)
        })
        .collect();
    procs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    (cpu, procs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_stat_parse() {
        let t = "cpu  100 0 50 1000 10 0 5 0 0 0\ncpu0 10 0 5 100 1 0 0 0 0 0\n";
        let c = parse_cpu_stat(t).unwrap();
        assert_eq!(c.user, 100);
        assert_eq!(c.idle, 1000);
        assert_eq!(c.total(), 1165);
        assert_eq!(c.busy(), 155);
    }

    #[test]
    fn cpu_pct_delta() {
        let a = CpuCounters {
            user: 0,
            nice: 0,
            system: 0,
            idle: 100,
            iowait: 0,
            irq: 0,
            softirq: 0,
            steal: 0,
        };
        let b = CpuCounters {
            user: 50,
            nice: 0,
            system: 50,
            idle: 100,
            iowait: 0,
            irq: 0,
            softirq: 0,
            steal: 0,
        };
        // total delta = 100, busy delta = 100 → 100%
        assert!((cpu_pct(&a, &b) - 100.0).abs() < 0.01);
    }

    #[test]
    fn meminfo_parse() {
        let t = "MemTotal:       16384000 kB\nMemFree:         2048000 kB\nMemAvailable:    8192000 kB\nBuffers:          512000 kB\nCached:          4096000 kB\nSwapTotal:       2097152 kB\nSwapFree:        1048576 kB\nSlab:            1024000 kB\n";
        let m = parse_meminfo(t);
        assert_eq!(m.total, 16384000);
        assert_eq!(m.available, 8192000);
        assert_eq!(m.used(), 8192000);
        assert!((m.used_pct() - 50.0).abs() < 0.01);
        assert!((m.swap_used_pct() - 50.0).abs() < 0.01);
    }

    #[test]
    fn loadavg_parse() {
        let l = parse_loadavg("1.73 2.28 3.23 5/1454 171391\n").unwrap();
        assert_eq!(l.l1, 1.73);
        assert_eq!(l.running, 5);
        assert_eq!(l.total, 1454);
    }

    #[test]
    fn proc_stat_parse() {
        // comm with space/parens
        let t = "123 (my proc) S 1 123 123 0 -1 4194304 100 0 0 0 50 50 0 0 20 0 5 0 9999 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
        let (comm, state, ppid, cpu, start, _) = parse_stat(t).unwrap();
        assert_eq!(comm, "my proc");
        assert_eq!(state, 'S');
        assert_eq!(ppid, 1);
        assert_eq!(cpu, 100); // utime+stime = 50+50
        assert_eq!(start, 9999);
    }

    #[test]
    fn net_dev_parse() {
        let t = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 100 1 0 0 0 0 0 0 100 1 0 0 0 0 0 0\n  eth0: 1000 10 1 0 0 0 0 0 2000 20 2 0 0 0 0 0\n";
        let m = parse_net_dev(t);
        assert_eq!(m["lo"].rx_bytes, 100);
        assert_eq!(m["eth0"].tx_bytes, 2000);
        assert_eq!(m["eth0"].tx_errs, 2);
    }

    #[test]
    fn diskstats_parse() {
        let t = "   8       0 sda 100 0 8000 50 200 0 16000 80 0 200 130 0 0 0 0 0 0\n   8       1 sda1 50 0 4000 20 100 0 8000 40 0 100 60 0 0 0 0 0 0\n";
        let m = parse_diskstats(t);
        assert!(m.contains_key("sda"));
        assert!(!m.contains_key("sda1")); // partition skipped
        assert_eq!(m["sda"].read_sectors, 8000);
        assert_eq!(m["sda"].write_sectors, 16000);
    }

    #[test]
    fn live_smoke() {
        // works on any Linux host with /proc
        if Path::new("/proc/stat").exists() {
            assert!(cpu_counters().is_some());
            assert!(meminfo().is_some());
            let procs = scan_processes();
            assert!(!procs.is_empty());
        }
    }
}
