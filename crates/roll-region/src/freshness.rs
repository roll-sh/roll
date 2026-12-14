//! What a read-region node may serve now (docs/secrets/multi-region.md, 4.2), on its own
//! monotonic clock: no clock is compared between machines.

use crate::{FRESH_FOR, MAX_STALE};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The home `seq`s this node remembers past its replica's: one a second while the replica is
/// stuck. Only the oldest decides staleness, so past this many the newer ones aren't kept.
const SEEN_MAX: usize = 4096;

/// Why a node doesn't serve from its replica now. Each is a 503, so clients ask elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `region_isolated`: no confirmation of the home's `seq` within [`FRESH_FOR`].
    Isolated,
    /// `region_behind`: the replica hasn't reached a `seq` the home showed over [`MAX_STALE`] ago
    /// (or hasn't been read yet).
    Behind,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::Isolated => "region_isolated",
            Refusal::Behind => "region_behind",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Refusal::Isolated => "this region can't confirm it's current with the home region: ask another region",
            Refusal::Behind => "this region's copy is too far behind the home region: ask another region",
        }
    }
}

/// Where a fresh node's replica is: what a local answer says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// The beacon `seq` the replica had reached.
    pub seq: u64,
    /// Since this node first saw the oldest home `seq` the replica hasn't reached (zero when it
    /// has every one it saw).
    pub stale: Duration,
}

/// A node's view of the home and of its replica.
#[derive(Debug, Default)]
pub struct Freshness {
    /// When the newest confirmation of the home's `seq` was asked.
    confirmed: Option<Instant>,
    /// Home `seq`s past the replica's, ascending, each with when it was first asked about.
    seen: VecDeque<(u64, Instant)>,
    replica: Option<u64>,
}

impl Freshness {
    /// The home answered `seq` to an ask sent at `asked`. The ask's time, not the answer's: a slow
    /// answer never stretches the window.
    pub fn confirm(&mut self, seq: u64, asked: Instant) {
        self.confirmed = Some(self.confirmed.map_or(asked, |c| c.max(asked)));
        let newer = self.seen.back().map_or(self.replica.is_none_or(|r| seq > r), |(s, _)| seq > *s);
        if newer && self.seen.len() < SEEN_MAX {
            self.seen.push_back((seq, asked));
        }
    }

    /// The replica's own beacon row reads `seq`.
    pub fn replica(&mut self, seq: u64) {
        self.replica = Some(self.replica.map_or(seq, |r| r.max(seq)));
        while self.seen.front().is_some_and(|(s, _)| *s <= seq) {
            self.seen.pop_front();
        }
    }

    /// Whether this node serves from its replica at `now`.
    pub fn check(&self, now: Instant) -> Result<Position, Refusal> {
        let confirmed = self.confirmed.ok_or(Refusal::Isolated)?;
        if now.saturating_duration_since(confirmed) >= FRESH_FOR {
            return Err(Refusal::Isolated);
        }
        let seq = self.replica.ok_or(Refusal::Behind)?;
        let stale = self.seen.front().map_or(Duration::ZERO, |(_, at)| now.saturating_duration_since(*at));
        if stale > MAX_STALE {
            return Err(Refusal::Behind);
        }
        Ok(Position { seq, stale })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_while_the_home_was_confirmed_within_the_window_and_the_replica_keeps_up() {
        let t0 = Instant::now();
        let s = |secs: u64| t0 + Duration::from_secs(secs);
        let mut f = Freshness::default();
        assert_eq!(f.check(t0), Err(Refusal::Isolated), "never confirmed");
        f.confirm(5, t0);
        assert_eq!(f.check(t0), Err(Refusal::Behind), "the replica never read");
        f.replica(5);
        assert_eq!(f.check(s(9)), Ok(Position { seq: 5, stale: Duration::ZERO }));
        assert_eq!(f.check(s(10)), Err(Refusal::Isolated), "10 s after the ask, not the answer");
        // The home moves on and the replica doesn't: stale from when 6 was first seen.
        f.confirm(6, s(10));
        f.confirm(7, s(11));
        assert_eq!(f.check(s(15)), Ok(Position { seq: 5, stale: Duration::from_secs(5) }));
        for t in 12..=70 {
            f.confirm(t, s(t));
        }
        assert_eq!(f.check(s(70)), Ok(Position { seq: 5, stale: Duration::from_secs(60) }));
        assert_eq!(f.check(s(71) - Duration::from_millis(500)), Err(Refusal::Behind));
        // Caught up to 69: only 70 is outstanding.
        f.replica(69);
        assert_eq!(f.check(s(70)), Ok(Position { seq: 69, stale: Duration::ZERO }));
        // An older ask answered late doesn't move the window back.
        f.confirm(70, s(1));
        assert_eq!(f.check(s(79)), Ok(Position { seq: 69, stale: Duration::from_secs(9) }));
    }

    #[test]
    fn a_home_that_stops_publishing_leaves_nothing_to_be_behind_but_the_window_still_closes() {
        let t0 = Instant::now();
        let mut f = Freshness::default();
        f.confirm(3, t0);
        f.replica(3);
        // The same seq again (the home's beacon stalled, or asked twice within a second).
        f.confirm(3, t0 + Duration::from_secs(8));
        assert_eq!(f.check(t0 + Duration::from_secs(17)), Ok(Position { seq: 3, stale: Duration::ZERO }));
        assert_eq!(f.check(t0 + Duration::from_secs(18)), Err(Refusal::Isolated));
    }
}
