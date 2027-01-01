//! Standalone server defaults. Shared caches use a quarter of the available memory;
//! explicit operator settings override individual fields. Sessions and databases stay warm.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// The standalone server's resource configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// The block cache every database reads through.
    pub cache_bytes: usize,
    /// Parse trees, statement templates and PL/pgSQL compiles.
    pub plan_cache_bytes: usize,
    /// The size models laid out ahead of their first use as databases open.
    pub models_bytes: usize,
    /// Close a database this long after its last session ends (`Duration::MAX`: never).
    pub idle_close: Duration,
    /// Poll for the client's next message while cores are free, then sleep.
    pub wait_spin: Duration,
    /// Each database's memtable: written to an L0 file once full, four of which a compaction
    /// merges into L1 (the WAL a crash replays into it is as long). Updates spread over a big
    /// table reach most of its L1 blocks between two compactions, so one memtable four times
    /// as big writes about a quarter as much again: TPC-B-like at scale 32, the flush thread's
    /// 136k user instructions a transaction 64k (HANDOFF "Short write transactions, round 20").
    pub memtable_bytes: usize,
}

impl Profile {
    /// Defaults for a server that may use `memory` bytes (`server_memory`).
    pub fn new(memory: u64) -> Profile {
        // A quarter for shared caches, 3 : 1 between blocks and plans. Keep the existing
        // minimum capacities and cap plans at 1 GiB; capacity is not resident memory.
        let budget = (memory / 4).min(usize::MAX as u64) as usize;
        Profile {
            cache_bytes: (budget - budget / 4).max(64 << 20),
            plan_cache_bytes: (budget / 4).clamp(crate::lru::PLAN_CACHE_BYTES, 1 << 30),
            models_bytes: (memory / 8).min(usize::MAX as u64) as usize,
            idle_close: Duration::MAX,
            wait_spin: Duration::from_micros(50),
            // (1/256 of the memory, 8 MB to 32 MB: 32 MB from 8 GiB on.)
            memtable_bytes: (memory / 256).clamp(8 << 20, 32 << 20) as usize,
        }
    }
}

/// The memory whoever started this process gives it (`set_given_memory`; 0: nobody said).
static GIVEN: AtomicU64 = AtomicU64::new(0);

/// What the starter gives this process, from its environment and `--memory-budget-mb`; before anything asks `server_memory`.
///
/// roll's servers run many engines in one cgroup, each a process of its own. They look at each one's own pages and end it over its
/// size, which they say in `ROLL_ENGINE_MEMORY_MB`. Those that don't say it yet (they set `ROLL_ENGINE_REMOTE`) give an eighth of it
/// as the budget. For anybody else the budget is the caches' alone.
pub fn set_given_memory(budget_mb: Option<usize>) {
    let said = std::env::var("ROLL_ENGINE_MEMORY_MB").ok();
    let remote = std::env::var_os("ROLL_ENGINE_REMOTE").is_some_and(|v| !v.is_empty());
    GIVEN.store(given_memory(said.as_deref(), remote, budget_mb).unwrap_or(0), Relaxed);
}

fn given_memory(said: Option<&str>, remote: bool, budget_mb: Option<usize>) -> Option<u64> {
    let mb = match said.and_then(|m| m.trim().parse::<u64>().ok()).filter(|m| *m > 0) {
        Some(m) => m,
        None => budget_mb.filter(|_| remote)? as u64 * 8,
    };
    mb.checked_mul(1 << 20)
}

/// The memory this server may use, whatever divides it: what its starter gives it, its cgroup's limit (the tightest of its own and its
/// ancestors', cgroup v2) or the machine's, the least of them. THE place to ask: the cgroup and the machine alone are a whole node's
/// on roll's servers. (A cgroup's limit may change while the server runs.)
pub fn server_memory() -> u64 {
    // (Read anew after a second: many a statement asks.)
    static LAST: parking_lot::Mutex<Option<(std::time::Instant, u64, u64)>> = parking_lot::Mutex::new(None);
    let given = GIVEN.load(Relaxed);
    let mut last = LAST.lock();
    match *last {
        Some((at, of, m)) if of == given && at.elapsed().as_secs() < 1 => m,
        _ => {
            let m = least(given, node_memory().0).0;
            *last = Some((std::time::Instant::now(), given, m));
            m
        }
    }
}

/// The least of what is given (0: nothing) and what the node has, and whether it is what is given.
fn least(given: u64, node: u64) -> (u64, bool) {
    if given > 0 && given < node { (given, true) } else { (node, false) }
}

/// The tightest cgroup limit, and the cgroup whose it is, or the machine's memory.
pub fn node_memory() -> (u64, Option<std::path::PathBuf>) {
    let total = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            let l = m.lines().find(|l| l.starts_with("MemTotal:"))?;
            l.split_whitespace().nth(1)?.parse::<u64>().ok()
        })
        .map_or(8 << 30, |kb| kb << 10);
    let (mut limit, mut whose) = (total, None);
    if let Ok(cg) = std::fs::read_to_string("/proc/self/cgroup")
        && let Some(path) = cg.lines().find_map(|l| l.strip_prefix("0::"))
    {
        let mut p = std::path::PathBuf::from("/sys/fs/cgroup");
        p.push(path.trim_start_matches('/'));
        loop {
            if let Ok(v) = std::fs::read_to_string(p.join("memory.max"))
                && let Ok(n) = v.trim().parse::<u64>()
                && n < limit
            {
                (limit, whose) = (n, Some(p.clone()));
            }
            if p == std::path::Path::new("/sys/fs/cgroup") || !p.pop() {
                break;
            }
        }
    }
    (limit, whose)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles() {
        let p = Profile::new(8 << 30);
        assert_eq!((p.cache_bytes, p.plan_cache_bytes), (1536 << 20, 512 << 20));
        assert_eq!(p.idle_close, Duration::MAX);
        assert_eq!(p.wait_spin, Duration::from_micros(50));
        assert_eq!(p.memtable_bytes, 32 << 20);
        assert_eq!(Profile::new(2 << 30).memtable_bytes, 8 << 20);
        for memory in [0, 256 << 20] {
            let small = Profile::new(memory);
            assert_eq!(
                (small.cache_bytes, small.plan_cache_bytes),
                (64 << 20, crate::lru::PLAN_CACHE_BYTES)
            );
        }
        assert_eq!(Profile::new(1 << 40).plan_cache_bytes, 1 << 30);
        assert!(server_memory() > 0);
    }

    /// What roll's servers say goes first, then what they give as the budget; an engine anybody else starts goes by its server. Never
    /// more than the server has.
    #[test]
    fn a_computes_memory() {
        assert_eq!(given_memory(Some("1024"), true, Some(64)), Some(1 << 30));
        assert_eq!(given_memory(Some("1024"), false, None), Some(1 << 30));
        for said in [None, Some(""), Some("0"), Some("much")] {
            assert_eq!(given_memory(said, true, Some(256)), Some(2 << 30));
            assert_eq!(given_memory(said, false, Some(256)), None);
            assert_eq!(given_memory(said, true, None), None);
        }
        assert_eq!((least(0, 9), least(5, 9), least(9, 9), least(20, 9)), ((9, false), (5, true), (9, false), (9, false)));
    }
}
