//! Each grant's month for unusual behaviour (crate::unusual): its requests that ran, counted per
//! UTC day, product, action and upstream tool. The audit writer adds a batch's counts after writing
//! its rows, off every request's path; an exchanged child's count is its root's, so a family is one
//! pattern. The same write keeps each grant's own requests per hour by decision
//! (`grant_activity`): the token list's `activity`, read without touching the audit log. What a person let through for the day is a pass beside the flow guard's
//! (`flow_passes`), and what was told today is kept so every node tells it once.

use super::*;
use super::list::HOUR_MS;
use crate::unusual::{DAY_MS, Pattern, WINDOW_DAYS, What, day_of};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS grant_usage (grant_id TEXT NOT NULL, day INTEGER NOT NULL, product TEXT NOT NULL, action TEXT NOT NULL, tool TEXT NOT NULL, n INTEGER NOT NULL, PRIMARY KEY (grant_id, day, product, action, tool));
CREATE TABLE IF NOT EXISTS grant_activity (grant_id TEXT NOT NULL, hour INTEGER NOT NULL, allowed INTEGER NOT NULL, denied INTEGER NOT NULL, asked INTEGER NOT NULL, PRIMARY KEY (grant_id, hour));
CREATE TABLE IF NOT EXISTS unusual_told (grant_id TEXT NOT NULL, what TEXT NOT NULL, day INTEGER NOT NULL, PRIMARY KEY (grant_id, what, day));
";

/// When roll started counting (a setting, written once): a grant's learning window starts no
/// earlier, so an upgrade finds nothing new.
const SINCE: &str = "unusual_since";
/// Whether `grant_activity` was filled from the audit log's last day (a setting, written once).
const ACTIVITY_SINCE: &str = "activity_since";

/// An audit row's decision as the activity counters keep it: `(allowed, denied, asked)`.
fn decided(e: &AuditEvent) -> Option<(i64, i64, i64)> {
    // The token's own requests: a change to it (`access`) or roll's act on it (`leak`,
    // `workload`) is about it, not something it did.
    if !matches!(e.source.as_str(), "api" | "mcp") {
        return None;
    }
    match e.decision.as_str() {
        "allow" => Some((1, 0, 0)),
        "deny" => Some((0, 1, 0)),
        "ask" | crate::flow::ASKED | crate::unusual::ASKED => Some((0, 0, 1)),
        _ => None,
    }
}

/// A grant's family root, from inside a write or read: its grandparent, else its parent, else
/// itself (exchanges go [`MAX_EXCHANGE_DEPTH`] deep).
const ROOT: &str = "COALESCE((SELECT p.parent FROM grants g JOIN grants p ON p.id = g.parent WHERE g.id = ?1), (SELECT parent FROM grants WHERE id = ?1), ?1)";
/// [`Store::unusual_passes`]: the keys passed, and the first one's approval and end.
pub type Passes = (Vec<String>, Option<(String, i64)>);

const _: () = assert!(MAX_EXCHANGE_DEPTH == 2, "ROOT walks two levels up");

/// Whether an audit row is a grant's own request that ran: allowed, or run on a person's approval
/// (a pending one is the gate's 403). A session's (a person's) and roll's rows about a grant aren't.
fn ran(e: &AuditEvent) -> bool {
    let asked = matches!(e.decision.as_str(), "ask" | crate::flow::ASKED | crate::unusual::ASKED) && e.approval.is_some() && e.status != 403;
    matches!(e.source.as_str(), "api" | "mcp") && (e.decision == "allow" || asked)
}

/// Count what a batch of audit rows used, per grant family, day, product, action and tool, and
/// each grant's own requests per hour by decision, in one write. A failure is logged: the rows are
/// written already, and a count that's short only makes something look new or quieter.
pub(crate) fn count(db: &Db, events: &[AuditEvent]) {
    let mut n: std::collections::HashMap<(&str, i64, &str, &str, String), i64> = std::collections::HashMap::new();
    for e in events.iter().filter(|e| ran(e)) {
        let (Some(g), Some(p), Some(a)) = (e.grant_id.as_deref(), e.product.as_deref(), e.action.as_deref()) else { continue };
        let tool = crate::unusual::tool_of(&e.route, e.resource.as_deref()).unwrap_or_default();
        *n.entry((g, day_of(e.at), p, a, tool)).or_default() += 1;
    }
    let mut hours: std::collections::HashMap<(&str, i64), (i64, i64, i64)> = std::collections::HashMap::new();
    for e in events {
        let (Some(g), Some((allowed, denied, asked))) = (e.grant_id.as_deref(), decided(e)) else { continue };
        let h = hours.entry((g, e.at.div_euclid(HOUR_MS))).or_default();
        *h = (h.0 + allowed, h.1 + denied, h.2 + asked);
    }
    if n.is_empty() && hours.is_empty() {
        return;
    }
    let r = db.write_unsynced(|c| {
        for ((g, day, p, a, tool), k) in &n {
            c.execute(
                &format!("INSERT INTO grant_usage (grant_id, day, product, action, tool, n) VALUES ({ROOT}, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (grant_id, day, product, action, tool) DO UPDATE SET n = grant_usage.n + excluded.n"),
                params![g, day, p, a, tool, k],
            )?;
        }
        for ((g, hour), (allowed, denied, asked)) in &hours {
            c.execute(
                "INSERT INTO grant_activity (grant_id, hour, allowed, denied, asked) VALUES (?, ?, ?, ?, ?) ON CONFLICT (grant_id, hour) DO UPDATE SET \
                 allowed = grant_activity.allowed + excluded.allowed, denied = grant_activity.denied + excluded.denied, asked = grant_activity.asked + excluded.asked",
                params![g, hour, allowed, denied, asked],
            )?;
        }
        Ok::<_, code_sql::Error>(())
    });
    if let Err(e) = r {
        tracing::warn!(error = %e, "counting grants' use for unusual behaviour");
    }
}

impl Store {
    /// Start counting (once: the first open's time stays).
    pub(crate) fn start_usage(&self) -> Result<()> {
        self.db.ensure_schema(SCHEMA)?;
        if !self.db.has_column("approvals", "unusual")? {
            self.db.add_column("approvals", "unusual", "TEXT")?;
        }
        let now = code_sql::now_ms();
        self.db.write(|c| {
            c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO NOTHING", params![SINCE, now.to_string()])?;
            // An upgrade fills the token list's last day from the audit log, once (the claim and the
            // fill are one write, so one node does it); an hour the writer counted already keeps
            // the writer's count.
            if c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO NOTHING", params![ACTIVITY_SINCE, now.to_string()])? == 1 {
                c.execute(
                    "INSERT INTO grant_activity (grant_id, hour, allowed, denied, asked) \
                     SELECT grant_id, at / 3600000, SUM(CASE WHEN decision = 'allow' THEN 1 ELSE 0 END), SUM(CASE WHEN decision = 'deny' THEN 1 ELSE 0 END), \
                     SUM(CASE WHEN decision IN ('ask', ?, ?) THEN 1 ELSE 0 END) FROM audit \
                     WHERE at >= ? AND grant_id IS NOT NULL AND source IN ('api', 'mcp') GROUP BY grant_id, at / 3600000 \
                     ON CONFLICT (grant_id, hour) DO NOTHING",
                    params![crate::flow::ASKED, crate::unusual::ASKED, (now.div_euclid(HOUR_MS) - 23) * HOUR_MS],
                )?;
            }
            Ok::<_, Error>(())
        })
    }

    /// A grant's month: its family root's counts since [`WINDOW_DAYS`] before `at`, learning from
    /// the root's creation or when roll started counting.
    pub fn pattern(&self, grant: &str, at: i64) -> Result<Pattern> {
        Ok(self.db.read(|c| {
            let root: String = c.query_row(&format!("SELECT {ROOT}"), params![grant], |r| r.get(0))?;
            let created: i64 = c.query_row("SELECT created_at FROM grants WHERE id = ?", [root.as_str()], |r| r.get(0)).optional()?.unwrap_or(0);
            let since: i64 = c.query_row("SELECT value FROM settings WHERE key = ?", [SINCE], |r| r.get::<_, String>(0)).optional()?.and_then(|v| v.parse().ok()).unwrap_or(at);
            let mut p = Pattern { since: created.max(since), ..Default::default() };
            let rows = c.query("SELECT day, product, action, tool, n FROM grant_usage WHERE grant_id = ? AND day >= ?", params![root, day_of(at) - WINDOW_DAYS], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))
            })?;
            for (day, product, action, tool, n) in rows {
                p.add(day, &product, &action, Some(&tool), n.max(0) as u64);
            }
            Ok::<_, code_sql::Error>(p)
        })?)
    }

    /// The passes a person gave `grant` today among `keys` ([`crate::unusual::Finding::pass`]),
    /// with the approval of the first and until when.
    pub fn unusual_passes(&self, grant: &str, keys: &[String]) -> Result<Passes> {
        let mut found = Vec::new();
        let mut first = None;
        for k in keys {
            if let Some(p) = self.flow_pass(grant, k)? {
                first.get_or_insert(p);
                found.push(k.clone());
            }
        }
        Ok((found, first))
    }

    /// Whether each of `whats` about `grant` was told on `day`.
    pub fn all_told(&self, grant: &str, whats: &[What], day: i64) -> Result<bool> {
        for what in whats {
            let told = self.db.read(|c| c.query_row("SELECT 1 FROM unusual_told WHERE grant_id = ? AND what = ? AND day = ?", params![grant, what.as_str(), day], |_| Ok(())).optional())?;
            if told.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Claim telling `what` about `grant` on `day`: true for one caller on any node.
    pub fn tell_unusual(&self, grant: &str, what: What, day: i64) -> Result<bool> {
        self.db.write(|c| Ok::<_, Error>(c.execute("INSERT INTO unusual_told (grant_id, what, day) VALUES (?, ?, ?) ON CONFLICT (grant_id, what, day) DO NOTHING", params![grant, what.as_str(), day])? == 1))
    }

    /// Days past every window: counts older than the window, and what was told before yesterday.
    pub(crate) fn prune_usage(&self, now: i64) -> Result<()> {
        self.db.write(|c| {
            c.execute("DELETE FROM grant_usage WHERE day < ?", [day_of(now) - WINDOW_DAYS - 1])?;
            c.execute("DELETE FROM unusual_told WHERE day < ?", [day_of(now) - 1])?;
            c.execute("DELETE FROM grant_activity WHERE hour < ?", [now.div_euclid(HOUR_MS) - 48])?;
            Ok::<_, Error>(())
        })
    }

    /// Move a grant and roll's counting `days` into the past, and add `n` uses `days_ago` days
    /// back (tests: a month without waiting one).
    #[doc(hidden)]
    pub fn age_for_tests(&self, grant: &str, days: i64, uses: &[(i64, &str, &str, i64)]) -> Result<()> {
        let back = days * DAY_MS;
        let today = day_of(code_sql::now_ms());
        self.db.write(|c| {
            c.execute("UPDATE grants SET created_at = created_at - ? WHERE id = ?", params![back, grant])?;
            c.execute("UPDATE settings SET value = CAST(? AS TEXT) WHERE key = ?", params![(code_sql::now_ms() - back).to_string(), SINCE])?;
            for (ago, p, a, n) in uses {
                c.execute(
                    "INSERT INTO grant_usage (grant_id, day, product, action, tool, n) VALUES (?, ?, ?, ?, '', ?) ON CONFLICT (grant_id, day, product, action, tool) DO UPDATE SET n = grant_usage.n + excluded.n",
                    params![grant, today - ago, p, a, n],
                )?;
            }
            Ok::<_, Error>(())
        })
    }
}
