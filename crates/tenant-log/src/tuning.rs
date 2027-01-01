//! Sizes nobody has to choose, in one place because tests make them small enough to be reached.

use std::collections::hash_map::DefaultHasher;
use std::hash::BuildHasherDefault;
use std::sync::OnceLock;
use std::time::Duration;

/// These have the same order in every process, so that a test's seed says all that happens. Their keys are
/// ids and object keys, which roll makes up: nobody outside can choose ones that collide.
pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<DefaultHasher>>;
pub type HashSet<K> = std::collections::HashSet<K, BuildHasherDefault<DefaultHasher>>;

#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    /// Unix ms.
    pub clock: fn() -> i64,
    /// For names and marks that nobody else may come up with.
    pub random: fn() -> u64,
    /// Uploads at a time. A slow one doesn't hold up the start of the next, only its acknowledgement.
    pub window: usize,
    /// Uploads a node may be ahead of one every `min_gap`, and the most of those for one tenant.
    pub burst: (f64, f64),
    /// A segment not stored after this long (and 50 ms a MB) is sent a second time.
    pub patience: Duration,
    /// The first commits of a tenant that was opened go into its manifest, so many of them.
    pub swaps: u32,
    /// A request that gets no answer for this long (and a second a MB) is given up, and sent again with
    /// more patience.
    pub answer: Duration,
    /// A tenant whose last frame is older than this leaves the log when its manifest is written anew. One that commits more often goes on
    /// there.
    pub quiet: Duration,
    /// Segment numbers one index object covers. Part of the format: every node needs the same.
    pub block: u64,
    /// Frames up to this size (packed) are kept in the manifest itself.
    pub inline: usize,
    /// An object of a tenant's own frames holds about this much of them, unpacked.
    pub object: usize,
    /// A state up to this size stays in the manifest when it becomes history.
    pub inline_state: usize,
    /// A state stays in the history once at least this many bytes of frames lie between it and the one before, and a 64th of a long
    /// history, and they take half as much as the state ...
    pub base_gap: u64,
    /// ... or are this many: about the most a restore replays, unless the product says less ([`crate::Tenant::replays_at_most`]).
    pub replay: u64,
    /// A manifest that names the log from more than so many indexes back is written anew: the most that
    /// taking the tenant over has to read of it. (Of many tenants a 25th, if that's more, so that
    /// this stays a tenth of what the log itself writes.)
    pub reach: u64,
    /// Garbage collection takes no more notes once the keys it remembers have this many bytes.
    pub book: usize,
    /// So many pieces of one level are folded into one of the next, the older half of them.
    pub fold: usize,
}

/// A moment to measure from what the quarantine depends on. The steady clock may stand still while a
/// machine is suspended, and the wall clock may be set back: the longer of the two counts.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    steady: tokio::time::Instant,
    wall: i64,
}

impl Moment {
    pub fn now() -> Self {
        Self { steady: tokio::time::Instant::now(), wall: (tuning().clock)() }
    }

    pub fn until(self, later: Self) -> Duration {
        later.steady.duration_since(self.steady).max(Duration::from_millis((later.wall - self.wall).max(0) as u64))
    }

    pub fn elapsed(self) -> Duration {
        self.until(Self::now())
    }
}

impl Tuning {
    pub const DEFAULT: Self = Self {
        clock: || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64),
        random: rand::random,
        window: 4,
        burst: (500.0, 250.0),
        patience: Duration::from_millis(100),
        answer: Duration::from_secs(5),
        swaps: 2,
        quiet: Duration::from_secs(1),
        block: 256,
        inline: 32 << 10,
        object: 4 << 20,
        inline_state: 2 << 10,
        base_gap: 32 << 20,
        replay: 512 << 20,
        reach: 16,
        book: 256 << 20,
        fold: 256,
    };

    /// For the whole process, before its first log. Tests only.
    pub fn set(self) {
        let _ = TUNING.set(self);
    }
}

static TUNING: OnceLock<Tuning> = OnceLock::new();

pub fn tuning() -> &'static Tuning {
    TUNING.get_or_init(|| Tuning::DEFAULT)
}
