//! Daily quotas on rules (docs/permissions.md, "Quotas"): how many requests a rule allowed a grant
//! of each action it limits today. One row per grant, rule, action and UTC day, added to by the
//! gate in one write, before the product runs. Rules are named by a hash of what they say (never
//! their place, which an edit moves), so a rule changed starts again from nothing. Only a decision
//! whose deciding rule has a quota comes here.

use super::*;
use roll_auth::scope::{Action, Outcome, Rule, Target};

pub(crate) const SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS quota_use (grant_id TEXT NOT NULL, rule TEXT NOT NULL, action TEXT NOT NULL, day INTEGER NOT NULL, n INTEGER NOT NULL, PRIMARY KEY (grant_id, rule, action, day));";

const DAY_MS: i64 = 24 * 3600 * 1000;

/// The UTC day `now` (milliseconds since the epoch) is in, as days since the epoch.
pub fn day_of(now: i64) -> i64 {
    now.div_euclid(DAY_MS)
}

/// When the day `now` is in ends, and its counts start again (milliseconds since the epoch).
pub fn resets_at(now: i64) -> i64 {
    (day_of(now) + 1) * DAY_MS
}

/// What a rule's counts are kept under: the first 16 hex digits of the SHA-256 of what it's about
/// (its JSON without its actions and quota), so changing a count or an action keeps the day's use
/// (a read-only secret's narrowed rules count with the token's), and changing what it reaches
/// starts again.
pub fn rule_key(r: &Rule) -> String {
    use roll_crypto::sha2::Digest;
    let r = Rule { quota: None, actions: Default::default(), ..r.clone() };
    let mut h = hex::encode(roll_crypto::sha2::Sha256::digest(serde_json::to_vec(&r).unwrap_or_default()));
    h.truncate(16);
    h
}

/// The quota a request is over: whose (`level` 0 the request's own grant, 1 its parent, 2 its
/// parent's), which of its rules (`index` in the rules it decided by), and the day's count.
#[derive(Clone, Debug)]
pub struct Over {
    pub level: usize,
    pub grant: Grant,
    /// The rules the grant decided by (the request's own: its effective rules), for naming the
    /// rule ([`Grant::decided`]).
    pub scope: Scope,
    pub index: usize,
    pub action: Action,
    pub quota: u32,
    pub used: u64,
}

impl Over {
    /// What an audit row and `POST /v1/access/check` name for it; `temporary` the approvals of the
    /// request's own grant's rules for a while ([`Grant::effective`]).
    pub fn decided(&self, temporary: &[Option<String>]) -> Option<crate::decided::Decided> {
        let rule = self.grant.decided(&self.scope, if self.level == 0 { temporary } else { &[] }, self.index)?;
        Some(crate::decided::Decided::OverQuota { action: self.action, quota: self.quota, used: self.used, grant: (self.level > 0).then(|| self.grant.id.clone()), rule: Box::new(rule) })
    }

    /// The quota, for an answer: `{action, quota, used, resets_at, grant?}`.
    pub fn json(&self, now: i64) -> Value {
        let mut v = json!({ "action": self.action, "quota": self.quota, "used": self.used, "resets_at": resets_at(now) });
        if self.level > 0 {
            v["grant"] = json!(self.grant.id);
        }
        v
    }

    /// "over its quota of 50 write requests today (50 used)".
    pub fn words(&self) -> String {
        let whose = if self.level == 0 { "its" } else { "its parent token's" };
        format!("over {whose} quota of {} {} requests today ({} used; it resets at 00:00 UTC)", self.quota, self.action, self.used)
    }
}

/// A decision with quotas counted: the request's own rules with the quotas it found spent marked
/// ([`Rule::spend`]: decide again with them), and the quota it's over, if any.
pub struct Settled {
    pub scope: Scope,
    pub over: Option<Over>,
}

/// One grant a request is decided by: the request's own, then its exchange ancestors (a child's
/// rules are within its parent's, so a parent's quota holds its children too).
#[derive(Clone)]
struct Level {
    grant: Grant,
    scope: Scope,
}

/// The counters `actions` on `target` add one to, level by level, and the quota it's over if any.
/// A level whose deciding rule has no quota ends it: a rule within another limits at least as much
/// as it does ([`Rule::covers`]), so an unlimited rule's ancestors reach it unlimited too. A spent
/// quota's rule asks, and the level's other rules decide again.
/// A counter: a grant, a rule's key ([`rule_key`]) and an action.
type Counter = (String, String, Action);

fn settle(levels: &mut [Level], target: &Target, actions: &[Action], used: &mut dyn FnMut(&str, &str, Action) -> Result<u64>) -> Result<(Vec<Counter>, Option<Over>)> {
    let mut counters = Vec::new();
    for &action in actions {
        'levels: for (li, level) in levels.iter_mut().enumerate() {
            let mut over: Option<Over> = None;
            loop {
                let (o, i) = level.scope.decide(target, action);
                let Some(i) = i.filter(|_| o == Outcome::Allow) else {
                    // Every rule that allowed is spent: it asks. (A level that allowed nothing to
                    // start with isn't the quota's to decide: lookups hold a child to its parent.)
                    match over {
                        Some(over) => return Ok((counters, Some(over))),
                        None => break 'levels,
                    }
                };
                let Some(quota) = level.scope.0[i].quota_for(action) else { break 'levels };
                let key = rule_key(&level.scope.0[i]);
                let n = used(&level.grant.id, &key, action)?;
                if n < u64::from(quota) {
                    counters.push((level.grant.id.clone(), key, action));
                    continue 'levels;
                }
                over = Some(Over { level: li, grant: level.grant.clone(), scope: level.scope.clone(), index: i, action, quota, used: n });
                level.scope.0[i].spend(action);
            }
        }
    }
    Ok((counters, None))
}

fn used_on(c: &code_sql::Conn<'_>, grant: &str, rule: &str, action: Action, day: i64) -> Result<u64> {
    let n = c.query_row("SELECT n FROM quota_use WHERE grant_id = ? AND rule = ? AND action = ? AND day = ?", params![grant, rule, action.as_str(), day], |r| r.get::<_, i64>(0)).optional()?;
    Ok(n.unwrap_or(0).max(0) as u64)
}

impl Store {
    /// The grants `grant`'s requests are decided by: itself (by `scope`), then its exchange
    /// ancestors by their own rules at `now`.
    fn quota_levels(&self, grant: &Grant, scope: &Scope, now: i64) -> Result<Vec<Level>> {
        let mut levels = vec![Level { grant: grant.clone(), scope: scope.clone() }];
        let mut at = parent_of(grant).map(str::to_string);
        for _ in 0..MAX_EXCHANGE_DEPTH {
            let Some(p) = at else { break };
            let parent = self.get(&p)?;
            at = parent_of(&parent).map(str::to_string);
            let scope = parent.rules.at(now);
            levels.push(Level { grant: parent, scope });
        }
        Ok(levels)
    }

    /// Counts a request (`actions` on `target`, decided by `grant`'s effective rules `scope`) against
    /// the quotas of the rules that allow it, at `now`, in one write: each counter goes up by one,
    /// or, when one is spent and no other rule allows, none does and [`Settled::over`] says which.
    /// `count: false` only reads (`POST /v1/access/check`).
    pub fn charge(&self, grant: &Grant, scope: &Scope, target: &Target, actions: &[Action], now: i64, count: bool) -> Result<Settled> {
        let levels = if parent_of(grant).is_some() { self.quota_levels(grant, scope, now)? } else { vec![Level { grant: grant.clone(), scope: scope.clone() }] };
        let day = day_of(now);
        let run = |c: &code_sql::Conn<'_>| {
            // A write may run again: start from the rules as given each time.
            let mut levels = levels.clone();
            let (counters, over) = settle(&mut levels, target, actions, &mut |g, k, a| used_on(c, g, k, a, day))?;
            if count && over.is_none() {
                for (g, k, a) in &counters {
                    c.execute(
                        "INSERT INTO quota_use (grant_id, rule, action, day, n) VALUES (?, ?, ?, ?, 1) ON CONFLICT (grant_id, rule, action, day) DO UPDATE SET n = quota_use.n + 1",
                        params![g, k, a.as_str(), day],
                    )?;
                }
            }
            Ok::<_, Error>(Settled { scope: levels.swap_remove(0).scope, over })
        };
        if count { self.db.write(run) } else { self.db.read(run) }
    }

    /// Today's use of each quota of `grant`'s own rules: `{rule, action, quota, used}` (rule is its
    /// index), and when the counts start again.
    pub fn quota_use(&self, grant: &Grant, now: i64) -> Result<Option<Value>> {
        if grant.rules.0.iter().all(|r| r.quota.is_none()) {
            return Ok(None);
        }
        let day = day_of(now);
        let rows: Vec<(String, String, i64)> =
            self.db.read(|c| c.query("SELECT rule, action, n FROM quota_use WHERE grant_id = ? AND day = ?", params![grant.id, day], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let mut out = Vec::new();
        for (i, r) in grant.rules.0.iter().enumerate() {
            let Some(q) = &r.quota else { continue };
            let key = rule_key(r);
            for (a, n) in &q.per_day {
                let used = rows.iter().find(|(k, act, _)| *k == key && act == a.as_str()).map_or(0, |(_, _, n)| *n);
                out.push(json!({ "rule": i, "action": a, "quota": n, "used": used }));
            }
        }
        Ok(Some(json!({ "today": out, "resets_at": resets_at(now) })))
    }

    /// Days before yesterday: nothing reads them.
    pub(crate) fn prune_quotas(&self, now: i64) -> Result<()> {
        self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM quota_use WHERE day < ?", [day_of(now) - 1])?))?;
        Ok(())
    }
}
