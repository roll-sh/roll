//! Who gets roll's next machine when there isn't one for everybody (docs/code/ci-hosted.md, "When
//! roll's machines are full"). Plans don't limit how much runs at once, so this is what keeps one
//! busy account from holding up the others: checks ([`super::hosted`]) and GitHub jobs
//! ([`super::actions`]) ask here before they make or wake a machine.
//!
//! - **Full** is what the machines service says: it packs by what machines really use, so nothing
//!   here guesses how many fit. After it refused one for want of room, roll counts as full for
//!   [`FULL_FOR`]; with room, nobody waits and nothing is written here.
//! - **While it's full**, the next machine is for the account that waits with the fewest vCPUs
//!   running; among equals, for the one that got one longest ago. As long as there turns out to be room,
//!   twice as many go at once each time: a hundred that end together are taken again at once.
//! - **A large one holds nobody up**: refused, it steps aside for smaller ones that may still fit.
//!   Once it waited [`PATIENCE`] they wait for it for a while, so its room comes together.
//! - **A job that runs is never stopped for this.** GitHub's jobs give their machine back as they
//!   end. A repo's machine takes job after job, so the account with the most running stops filling some
//!   of its machines ([`owed`]), and they go back once empty.

use code_sql::{Conn, Db, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const SCHEMA: &str = r#"
-- Whose jobs wait for one of roll's machines while there's no room. Nothing is here otherwise.
CREATE TABLE IF NOT EXISTS ci_waiting (
    -- A repo's id for its checks; 'gh:<installation>:<label>' for GitHub's jobs.
    who TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    -- vCPUs they still need, within the plan.
    vcpus INTEGER NOT NULL,
    -- Of the machine it asks for.
    size INTEGER NOT NULL,
    -- When it last got a machine, or began to wait.
    since INTEGER NOT NULL,
    -- When it last asked; 0 once it was given one.
    seen INTEGER NOT NULL,
    -- When the servers last had no room for it.
    refused INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS ci_waiting_seen ON ci_waiting (seen);
CREATE TABLE IF NOT EXISTS ci_room (
    id INTEGER PRIMARY KEY,
    full_until INTEGER NOT NULL,
    -- How many accounts may go at once: 1 after a refusal, more with every machine there was room for.
    width INTEGER NOT NULL
);
"#;

const FULL_FOR: i64 = 5_000;
/// One that hasn't asked for this long doesn't wait any more.
const SEEN: i64 = 8_000;
/// How soon one asks again when it isn't its turn.
const NOT_YET: Duration = Duration::from_secs(1);
/// Asking again sooner than this writes nothing.
const SAID: i64 = 2_000;
const WIDEST: i64 = 64;
/// How soon one the servers refused tries again.
const RETRY: i64 = 1_000;
/// How long one that was refused lets smaller ones go first.
const ASIDE: i64 = 2_500;
/// After waiting this long, and until this long, they wait for it even so.
const PATIENCE: std::ops::Range<i64> = 60_000..240_000;
/// Machines tried at once while it's full: the service takes so many calls.
const TRIES: i64 = 16;
/// The smallest of a repo's machines: less isn't worth giving back.
const LEAST: i64 = 4;

/// A machine asked for.
pub struct Asks<'a> {
    pub who: &'a str,
    pub account: &'a str,
    /// This machine's.
    pub vcpus: u32,
    /// All that's needed, this one with it.
    pub needs: u32,
    /// vCPUs the account may have running, when something limits it.
    pub limit: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Yes,
    /// Its plan's limit is reached.
    Plan,
    /// roll's machines are full, and it isn't its turn: ask again after this.
    Wait(Duration),
}

/// Why jobs wait, for whoever reads about one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Plan,
    Room,
}

impl Held {
    pub fn says(self) -> &'static str {
        match self {
            Held::Plan => "the plan's vCPUs are all in use: it starts when another check ends",
            Held::Room => "roll's machines are all busy: it starts when it's this account's turn",
        }
    }
}

/// Machines running, or on their way up: checks' and GitHub jobs'.
const CHECKS: &str = "ci_machines WHERE state IN ('making', 'up', 'waking')";
const JOBS: &str = "gh_runners WHERE state IN ('making', 'busy')";

/// vCPUs `account` has running, or on their way up.
pub fn running(c: &Conn<'_>, account: &str) -> code_sql::Result<i64> {
    let sum = |of: &str| c.query_row(&format!("SELECT COALESCE(SUM(vcpus), 0) FROM {of} AND account = ?"), [account], |r| r.get::<_, i64>(0));
    Ok(sum(CHECKS)? + sum(JOBS)?)
}

/// What every account has running.
fn everyone(c: &Conn<'_>) -> code_sql::Result<HashMap<String, i64>> {
    let mut all = HashMap::new();
    for of in [CHECKS, JOBS] {
        for (account, n) in c.query(&format!("SELECT account, COALESCE(SUM(vcpus), 0) FROM {of} GROUP BY account"), (), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            *all.entry(account).or_insert(0) += n;
        }
    }
    Ok(all)
}

struct Waiting {
    account: String,
    vcpus: i64,
    size: i64,
    since: i64,
    refused: i64,
}

fn waiting(c: &Conn<'_>, now: i64) -> code_sql::Result<Vec<Waiting>> {
    c.query("SELECT account, vcpus, size, since, refused FROM ci_waiting WHERE seen > ?", [now - SEEN], |r| Ok(Waiting { account: r.get(0)?, vcpus: r.get(1)?, size: r.get(2)?, since: r.get(3)?, refused: r.get(4)? }))
}

/// How many accounts may go at once, while it's full.
fn width_at(c: &Conn<'_>, now: i64) -> code_sql::Result<Option<i64>> {
    let room = c.query_row("SELECT full_until, width FROM ci_room WHERE id = 1", (), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).optional()?;
    Ok(room.filter(|(until, _)| *until > now).map(|(_, width)| width))
}

/// Whether the servers had no room a moment ago.
pub fn full(db: &Db) -> code_sql::Result<bool> {
    Ok(db.read(|c| width_at(c, code_sql::now_ms()))?.is_some())
}

/// Whether `a` may have its machine now, in the write that makes its row: counted there, two
/// nodes asking at once never pass a limit, or a turn.
pub(crate) fn take(c: &Conn<'_>, a: &Asks<'_>) -> code_sql::Result<Turn> {
    let now = code_sql::now_ms();
    let mut needs = i64::from(a.needs.max(a.vcpus));
    if let Some(limit) = a.limit {
        let left = i64::from(limit) - running(c, a.account)?;
        if i64::from(a.vcpus) > left {
            return Ok(Turn::Plan);
        }
        needs = needs.min(left);
    }
    let Some(width) = width_at(c, now)? else { return Ok(Turn::Yes) };
    let known: Option<(i64, i64, i64)> = c.query_row("SELECT size, seen, refused FROM ci_waiting WHERE who = ?", [a.who], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    if known.is_none_or(|(size, seen, _)| size != i64::from(a.vcpus) || now - seen > SAID) {
        c.execute(
            "INSERT INTO ci_waiting (who, account, vcpus, size, since, seen) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (who) DO UPDATE SET account = excluded.account, vcpus = excluded.vcpus, size = excluded.size, seen = excluded.seen",
            params![a.who, a.account, needs, i64::from(a.vcpus), now, now],
        )?;
    }
    let refused = known.map_or(0, |(.., refused)| refused);
    if now - refused < RETRY {
        return Ok(Turn::Wait(Duration::from_millis((RETRY - (now - refused)).clamp(50, RETRY) as u64)));
    }
    // Only ones made just now: a node that went away between a row and its answer blocks nobody.
    let tries = |of: &str| c.query_row(&format!("SELECT COUNT(*) FROM {of} WHERE state = 'making' AND backend_id IS NULL AND created_at > ?"), [now - 30_000], |r| r.get::<_, i64>(0));
    if tries("ci_machines")? + tries("gh_runners")? >= TRIES {
        return Ok(Turn::Wait(Duration::from_millis(300)));
    }
    let (all, used) = (waiting(c, now)?, everyone(c)?);
    Ok(match ahead(&all, &used, a.account, i64::from(a.vcpus), now) < width as usize {
        true => Turn::Yes,
        false => Turn::Wait(NOT_YET),
    })
}

/// How many accounts go before `account`, which asks for a machine of `size`.
fn ahead(all: &[Waiting], used: &HashMap<String, i64>, account: &str, size: i64, now: i64) -> usize {
    let has = |a: &str| used.get(a).copied().unwrap_or(0);
    let since = all.iter().filter(|w| w.account == account).map(|w| w.since).min().unwrap_or(now);
    let mine = (has(account), since, account);
    let before = |w: &&Waiting| {
        let aside = size < w.size && now - w.refused < ASIDE && !PATIENCE.contains(&(now - w.since));
        w.account != account && !aside && (has(&w.account), w.since, w.account.as_str()) < mine
    };
    all.iter().filter(before).map(|w| w.account.as_str()).collect::<HashSet<_>>().len()
}

/// The servers had no room for `who`'s machine.
pub fn refused(db: &Db, who: &str) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    db.write(|c| {
        c.execute("INSERT INTO ci_room (id, full_until, width) VALUES (1, ?, 1) ON CONFLICT (id) DO UPDATE SET full_until = excluded.full_until, width = 1", [now + FULL_FOR])?;
        c.execute("UPDATE ci_waiting SET refused = ? WHERE who = ?", params![now, who])?;
        Ok(())
    })
}

/// `who` got a machine: it's at the back of its equals, and waits again when it asks again. There
/// was room, so more may try.
pub fn got(db: &Db, who: &str) -> code_sql::Result<()> {
    let now = code_sql::now_ms();
    db.write(|c| {
        c.execute("UPDATE ci_waiting SET since = ?, seen = 0, refused = 0 WHERE who = ?", params![now, who])?;
        if let Some(width) = width_at(c, now)? {
            c.execute("UPDATE ci_room SET width = ? WHERE id = 1", [(width * 2).min(WIDEST)])?;
        }
        Ok(())
    })
}

/// `who` has nothing waiting any more.
pub fn done(db: &Db, who: &str) -> code_sql::Result<()> {
    db.execute("DELETE FROM ci_waiting WHERE who = ?", [who])?;
    Ok(())
}

/// What stopped asking long ago (its node went away, its repo too).
pub fn tidy(db: &Db) -> code_sql::Result<()> {
    db.execute("DELETE FROM ci_waiting WHERE seen < ? AND since < ?", [code_sql::now_ms() - 3_600_000; 2])?;
    Ok(())
}

/// Whether GitHub jobs of `account` wait for room.
pub fn jobs_wait(db: &Db, account: &str) -> code_sql::Result<bool> {
    db.read(|c| {
        let now = code_sql::now_ms();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM ci_waiting WHERE account = ? AND who LIKE 'gh:%' AND seen > ?", params![account, now - SEEN], |r| r.get(0))?;
        Ok(n > 0 && width_at(c, now)?.is_some())
    })
}

/// vCPUs of `account`'s machines to stop filling, `of` which are one repo's: its part of what
/// those who wait with less should have. 0 while there's room.
pub fn owed(db: &Db, account: &str, of: i64) -> code_sql::Result<i64> {
    db.read(|c| {
        let now = code_sql::now_ms();
        if width_at(c, now)?.is_none() {
            return Ok(0);
        }
        let (all, used) = (waiting(c, now)?, everyone(c)?);
        let (give, has) = (share(&all, &used, account), used.get(account).copied().unwrap_or(0));
        // Each repo of the account gives by its size, rounded up.
        Ok(if give == 0 || has == 0 { 0 } else { (give * of.min(has) + has - 1) / has })
    })
}

/// What `account` gives back: those with the most go first, each half its lead over the one
/// with the least, until those who wait are covered.
fn share(all: &[Waiting], used: &HashMap<String, i64>, account: &str) -> i64 {
    let mut wants: HashMap<&str, i64> = HashMap::new();
    for w in all {
        *wants.entry(w.account.as_str()).or_insert(0) += w.vcpus;
    }
    let has = |a: &str| used.get(a).copied().unwrap_or(0);
    let Some(least) = wants.keys().map(|a| has(a)).min() else { return 0 };
    let mut holders: Vec<(&str, i64)> = used.iter().map(|(a, n)| (a.as_str(), *n)).filter(|(_, n)| n - least >= LEAST).collect();
    holders.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    // One that has more than most and still waits is no reason for the others to give.
    let mut left: i64 = wants.iter().filter(|(a, _)| holders.first().is_some_and(|h| has(a) + LEAST <= h.1)).map(|(_, n)| *n).sum();
    for (a, n) in holders {
        if left <= 0 {
            return 0;
        }
        let give = (((n - least) / 2 + LEAST - 1) / LEAST * LEAST).min(left);
        if a == account {
            return give;
        }
        left -= give;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(account: &str, vcpus: i64, waited: i64, refused_ago: i64) -> Waiting {
        Waiting { account: account.into(), vcpus, size: vcpus.min(16), since: 1_000_000 - waited, refused: 1_000_000 - refused_ago }
    }

    fn used(all: &[(&str, i64)]) -> HashMap<String, i64> {
        all.iter().map(|(a, n)| (a.to_string(), *n)).collect()
    }

    #[test]
    fn the_next_machine_is_for_whoever_has_the_least_running() {
        let now = 1_000_000;
        let all = [w("big", 500, 90_000, 900_000), w("small", 2, 100, 900_000), w("other", 2, 5_000, 900_000)];
        let has = used(&[("big", 60)]);
        let next = |all: &[Waiting]| ["big", "small", "other"].into_iter().filter(|a| ahead(all, &has, a, all.iter().find(|w| w.account == *a).unwrap().size, now) == 0).collect::<Vec<_>>();
        assert_eq!(next(&all), ["other"], "equals: the one that waited longest");
        assert_eq!(ahead(&all, &has, "big", 16, now), 2);
        let same = [w("big", 500, 90_000, 900_000), w("small", 2, 100, 900_000), w("other", 2, 5_000, 200)];
        assert_eq!(next(&same), ["other"], "refused, it's still the first for a machine of that size");
        // A large one the servers just had no room for lets smaller ones try…
        let refused = [w("big", 500, 90_000, 900_000), w("small", 2, 100, 900_000), w("other", 16, 5_000, 1_200)];
        assert_eq!(next(&refused), ["small", "other"]);
        // …but not for ever.
        let long = [w("big", 500, 90_000, 900_000), w("small", 2, 100, 900_000), w("other", 16, 61_000, 1_200)];
        assert_eq!(next(&long), ["other"]);
    }

    #[test]
    fn the_largest_gives_back_what_those_with_less_wait_for() {
        let all = [w("big", 500, 1, 0), w("small", 8, 1, 0)];
        let has = used(&[("big", 64), ("mid", 16)]);
        assert_eq!(share(&all, &has, "big"), 8, "no more than they need");
        assert_eq!((share(&all, &has, "mid"), share(&all, &has, "small")), (0, 0));
        assert_eq!(share(&[w("small", 100, 1, 0)], &has, "big"), 32, "half its lead");
        assert_eq!(share(&[w("small", 100, 1, 0)], &has, "mid"), 8);
        // Many with one machine each: as many give theirs as are waited for, not all of them.
        let even = used(&[("a", 4), ("b", 4), ("c", 4)]);
        let one = [w("z", 4, 1, 0)];
        assert_eq!(["a", "b", "c"].map(|a| share(&one, &even, a)), [4, 0, 0]);
        assert_eq!(share(&[w("a", 40, 1, 0)], &even, "b"), 0, "one that has as much waits for its own");
        assert_eq!(share(&[], &even, "a"), 0);
    }
}
