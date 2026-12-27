//! What the machine is using: CPU, memory and disk, every few seconds while the relay asks for it
//! (docs/code/agents.md, "Usage"). In a container with limits of its own (cgroup v2) it's the
//! container's, of its limits; else the machine's. On Linux it's read from `/proc` and
//! `/sys/fs/cgroup`; `sysinfo` says it elsewhere. A sandbox's says what listens on it too
//! ([`crate::ports`]).

use agent_proto::{DiskFreed, Gauge, MachineUsage};
use std::time::Duration;
use tokio::sync::mpsc;

/// What this process last cleared by itself ([`crate::orchestrator`]'s `disk.rs`).
pub(crate) static CLEARED: std::sync::Mutex<Option<DiskFreed>> = std::sync::Mutex::new(None);

/// The machine's usage every `secs` seconds, for as long as the receiver is kept. `None`: nothing.
pub(crate) fn every(secs: Option<u32>) -> mpsc::Receiver<MachineUsage> {
    let (tx, rx) = mpsc::channel(1);
    let Some(secs) = secs else { return rx };
    tokio::spawn(async move {
        let mut meter = Meter::default();
        let mut ports = crate::ports::Watch::default();
        // CPU is what was used between two looks: the first one is soon, and only the start.
        let mut wait = Duration::ZERO;
        loop {
            tokio::select! {
                _ = tx.closed() => return,
                _ = tokio::time::sleep(wait) => {}
            }
            // Off the runtime's threads: a disk that hangs holds nothing else up.
            let Ok((back, watch, usage)) = tokio::task::spawn_blocking(move || {
                let usage = meter.read().map(|u| MachineUsage { ports: ports.look(), runs: crate::runs::RUNNING.load(std::sync::atomic::Ordering::Relaxed), ..u });
                (meter, ports, usage)
            })
            .await
            else {
                return;
            };
            (meter, ports) = (back, watch);
            wait = match usage {
                Some(u) => {
                    if tx.send(u).await.is_err() {
                        return;
                    }
                    Duration::from_secs(u64::from(secs.max(1)))
                }
                None => Duration::from_secs(1),
            };
        }
    });
    rx
}

/// The disk `path` is on, as `df` counts it (what's kept for root isn't there to use).
#[cfg(unix)]
fn disk(path: &std::path::Path) -> Option<Gauge> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a NUL-terminated path, and a struct that's read only once the call filled it.
    let s = unsafe {
        if libc::statvfs(path.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    // The fields' types differ by platform.
    #[allow(clippy::unnecessary_cast)]
    let (block, blocks, free, avail) = (s.f_frsize as u64, s.f_blocks as u64, s.f_bfree as u64, s.f_bavail as u64);
    let used = blocks.saturating_sub(free).saturating_mul(block);
    Some(Gauge { used, total: used.saturating_add(avail.saturating_mul(block)) }).filter(|g| g.total > 0)
}

#[cfg(not(unix))]
fn disk(_: &std::path::Path) -> Option<Gauge> {
    None
}

pub(crate) fn home_disk() -> Option<Gauge> {
    disk(std::path::Path::new(&std::env::var_os("HOME")?))
}

fn percent(busy: f64, of: f64) -> u8 {
    if of <= 0.0 { 0 } else { (busy / of * 100.0).round().clamp(0.0, 100.0) as u8 }
}

#[cfg(target_os = "linux")]
use linux::Meter;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    pub(super) struct Meter {
        root: PathBuf,
        last: Option<Cpu>,
    }

    impl Default for Meter {
        fn default() -> Self {
            Meter { root: "/".into(), last: None }
        }
    }

    /// CPU time so far.
    #[derive(Clone, Copy)]
    enum Cpu {
        /// The container's, with how many CPUs it may use.
        Own { used_us: u64, cpus: f64, at: Instant },
        /// The machine's, in ticks.
        Machine { busy: u64, total: u64 },
    }

    impl Meter {
        #[cfg(test)]
        pub(super) fn at(root: &Path) -> Self {
            Meter { root: root.into(), last: None }
        }

        /// What's used now; `None` the first time (there's nothing to measure CPU from yet).
        pub(super) fn read(&mut self) -> Option<MachineUsage> {
            let now = own_cpu(&self.root).or_else(|| machine_cpu(&self.root))?;
            let cpu = match (self.last.replace(now)?, now) {
                (Cpu::Own { used_us: a, at: from, .. }, Cpu::Own { used_us: b, cpus, at }) => percent(b.saturating_sub(a) as f64, (at - from).as_micros() as f64 * cpus),
                (Cpu::Machine { busy: a, total: from }, Cpu::Machine { busy: b, total }) => percent(b.saturating_sub(a) as f64, total.saturating_sub(from) as f64),
                // Its limits came or went: the next look measures.
                _ => return None,
            };
            Some(MachineUsage { cpu, memory: own_memory(&self.root).or_else(|| machine_memory(&self.root)), disk: home_disk(), cleared: *CLEARED.lock().unwrap(), ports: Vec::new(), runs: 0 })
        }
    }

    fn text(root: &Path, path: &str) -> Option<String> {
        std::fs::read_to_string(root.join(path)).ok()
    }

    /// The number after `key` in a file of `key value` lines.
    fn field(text: &str, key: &str) -> Option<u64> {
        text.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse().ok())
    }

    /// `cpu.max` is `<quota> <period>`, or `max <period>` with no limit; a machine's own (root)
    /// cgroup has none.
    fn own_cpu(root: &Path) -> Option<Cpu> {
        let max = text(root, "sys/fs/cgroup/cpu.max")?;
        let mut max = max.split_whitespace();
        let quota: f64 = max.next()?.parse().ok()?;
        let period: f64 = max.next()?.parse().ok()?;
        let used_us = field(&text(root, "sys/fs/cgroup/cpu.stat")?, "usage_usec ")?;
        (quota > 0.0 && period > 0.0).then(|| Cpu::Own { used_us, cpus: quota / period, at: Instant::now() })
    }

    /// `/proc/stat`'s first line: user nice system idle iowait irq softirq steal (guest time is
    /// in user's already). Waiting for a disk is idle.
    fn machine_cpu(root: &Path) -> Option<Cpu> {
        let stat = text(root, "proc/stat")?;
        let t: Vec<u64> = stat.lines().next()?.strip_prefix("cpu ")?.split_whitespace().take(8).map_while(|n| n.parse().ok()).collect();
        let idle = t.get(3)? + t.get(4).unwrap_or(&0);
        let total: u64 = t.iter().sum();
        Some(Cpu::Machine { busy: total - idle, total })
    }

    /// Without the page cache the kernel would drop first, as `docker stats` counts it.
    fn own_memory(root: &Path) -> Option<Gauge> {
        let total: u64 = text(root, "sys/fs/cgroup/memory.max")?.trim().parse().ok()?;
        let used: u64 = text(root, "sys/fs/cgroup/memory.current")?.trim().parse().ok()?;
        let cache = field(&text(root, "sys/fs/cgroup/memory.stat")?, "inactive_file ").unwrap_or(0);
        Some(Gauge { used: used.saturating_sub(cache), total })
    }

    fn machine_memory(root: &Path) -> Option<Gauge> {
        let info = text(root, "proc/meminfo")?;
        let kb = |key| field(&info, key).map(|n| n.saturating_mul(1024));
        let total = kb("MemTotal:")?;
        Some(Gauge { used: total.saturating_sub(kb("MemAvailable:")?), total })
    }
}

#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct Meter {
    sys: sysinfo::System,
    begun: bool,
}

#[cfg(not(target_os = "linux"))]
impl Meter {
    fn read(&mut self) -> Option<MachineUsage> {
        self.sys.refresh_cpu_usage();
        if !std::mem::replace(&mut self.begun, true) {
            return None;
        }
        self.sys.refresh_memory();
        let memory = Gauge { used: self.sys.used_memory(), total: self.sys.total_memory() };
        Some(MachineUsage { cpu: percent(f64::from(self.sys.global_cpu_usage()), 100.0), memory: Some(memory).filter(|m| m.total > 0), disk: home_disk(), cleared: *CLEARED.lock().unwrap(), ports: Vec::new(), runs: 0 })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The machine's own counters where nothing limits it, the container's of its limits where
    /// something does.
    #[test]
    fn a_container_is_measured_against_its_limits_and_a_machine_against_itself() {
        let dir = tempfile::tempdir().unwrap();
        let put = |path: &str, text: &str| {
            let p = dir.path().join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        put("proc/meminfo", "MemTotal: 8000 kB\nMemFree: 1000 kB\nMemAvailable: 6000 kB\n");
        put("proc/stat", "cpu  100 0 100 700 100 0 0 0 50 0\ncpu0 1 1 1 1\n");
        let mut m = Meter::at(dir.path());
        assert_eq!(m.read(), None);
        // 60 of 100 ticks busy; waiting for the disk isn't.
        put("proc/stat", "cpu  140 0 120 730 110 0 0 0 90 0\n");
        let u = m.read().unwrap();
        assert_eq!((u.cpu, u.memory), (60, Some(Gauge { used: 2000 << 10, total: 8000 << 10 })));

        // No limits: still the machine's.
        put("sys/fs/cgroup/cpu.max", "max 100000\n");
        put("sys/fs/cgroup/memory.max", "max\n");
        assert_eq!(m.read().unwrap().memory.unwrap().total, 8000 << 10);

        put("sys/fs/cgroup/cpu.max", "200000 100000\n");
        put("sys/fs/cgroup/cpu.stat", "usage_usec 1000\nuser_usec 1\n");
        put("sys/fs/cgroup/memory.max", "4096\n");
        put("sys/fs/cgroup/memory.current", "3000\n");
        put("sys/fs/cgroup/memory.stat", "anon 1\ninactive_file 1000\n");
        // Measured another way than before: a look to start from.
        assert_eq!(m.read(), None);
        // Far more than two CPUs could: full, never over.
        put("sys/fs/cgroup/cpu.stat", "usage_usec 900000000000\n");
        let u = m.read().unwrap();
        assert_eq!((u.cpu, u.memory), (100, Some(Gauge { used: 2000, total: 4096 })));
    }

    #[tokio::test]
    async fn this_machine_says_what_it_uses_only_when_asked() {
        let u = every(Some(1)).recv().await.unwrap();
        assert!(u.cpu <= 100 && u.memory.unwrap().used > 0 && u.disk.is_none_or(|d| d.used <= d.total), "{u:?}");
        assert!(every(None).recv().await.is_none());
    }
}
