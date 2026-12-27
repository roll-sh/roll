//! roll-access in a read region (docs/secrets/multi-region.md, 4.4): the gate's audit rows and a
//! grant's last uses, which a replica can't write, go to the region's spool
//! (`access/spool/<region>/<node>/<batch>`), and the home merges them into its `audit_head` chain
//! and `grants`, as roll secrets merges its own (roll-secrets' audit.rs). A batch that's missing
//! or doesn't check out is never appended: it's kept in `audit_spool_breaks` and leaves a row in
//! the chain (`decision: "spool_gap"`). After a key rotation the reseal's "all" waits until every
//! read region's spool is drained under the current key, as roll secrets' does
//! ([`roll_region::drain`], `audit_spool_regions`); a region the operator retires through roll
//! secrets is retired here too ([`crate::Access::retire_spool_region`]).

use crate::store::{AuditEvent, Store};
use code_sql::{OptionalExtension, params};
use roll_region::drain::{self, Retired, State};
use std::collections::BTreeMap;
use std::sync::Arc;

/// roll-access's product name in the spool's keys.
pub const SPOOL_PRODUCT: &str = "access";

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS audit_spool_cursors (
    region TEXT NOT NULL,
    node TEXT NOT NULL,
    batch INTEGER NOT NULL,
    hash TEXT NOT NULL,
    merged_at INTEGER NOT NULL,
    PRIMARY KEY (region, node)
);
CREATE TABLE IF NOT EXISTS audit_spool_breaks (
    region TEXT NOT NULL,
    node TEXT NOT NULL,
    batch INTEGER NOT NULL,
    through INTEGER NOT NULL,
    why TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (region, node, batch, why)
);
CREATE TABLE IF NOT EXISTS audit_spool_regions (
    region TEXT PRIMARY KEY,
    state TEXT,
    retired TEXT
);
CREATE TABLE IF NOT EXISTS audit_spool_marks (
    region TEXT NOT NULL,
    node TEXT NOT NULL,
    batch INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (region, node)
);
";

/// The home's side of read regions' spools on this node: each region's state after the last merge
/// here and what of it is in the database, and the regions configured.
#[derive(Default)]
pub(crate) struct Home {
    states: std::sync::Mutex<BTreeMap<String, (State, Option<State>)>>,
    regions: std::sync::OnceLock<Vec<String>>,
}

fn parse<T: serde::de::DeserializeOwned>(s: Option<String>) -> Option<T> {
    s.and_then(|s| serde_json::from_str(&s).ok())
}

/// The log's row for a retirement: which region, and what was reported as the gap.
fn retire_event(region: &str, by: &str, gap: &[drain::Gap], now: i64) -> AuditEvent {
    AuditEvent { route: "audit.spool_retire".into(), decision: "spool_retired".into(), args: Some(serde_json::json!({ "region": region, "by": by, "gap": gap })), ..gap_event(&roll_region::spool::Break { region: region.into(), node: String::new(), batch: 0, through: 0, why: roll_region::spool::Why::Retired }, now) }
}

/// The chain's row for a break: which batches of which region's node, and why none was appended.
fn gap_event(b: &roll_region::spool::Break, now: i64) -> AuditEvent {
    AuditEvent {
        id: crate::new_id("aud"),
        at: now,
        grant_id: None,
        grant_name: None,
        source: "region".into(),
        tool: None,
        method: "-".into(),
        route: "audit.spool_gap".into(),
        product: Some("access".into()),
        action: None,
        resource: None,
        decision: "spool_gap".into(),
        approval: None,
        status: 0,
        args: Some(serde_json::json!({ "region": b.region, "node": b.node, "batch": b.batch, "through": b.through, "why": b.why.as_str(), "detail": b.why.detail() })),
        ip: None,
        duration_ms: 0,
        client: None,
        user: None,
        connection: None,
        rule: None,
        outcome: None,
    }
}

impl Store {
    /// A read region: this node's spool for the gate's rows and grants' uses (rolld sets it once).
    pub fn set_spool(&self, writer: Arc<roll_region::spool::Writer>) {
        let _ = self.spool.set(writer);
    }

    /// Whether this node is a read region's with no spool: the gate sends every request home,
    /// since it couldn't keep the request's audit row ([`crate::evaluate`]).
    pub(crate) fn unspooled(&self) -> bool {
        self.db.is_read_only() && self.spool.get().is_none()
    }

    /// The home: a read region's node stored `batch` of its run `node` (its beacon ask said so):
    /// kept as the run's high-water mark, which only rises. Every number at or below it that
    /// isn't in the spool is a gap ([`roll_region::spool::Sink::high_water`]).
    pub fn note_spool_mark(&self, region: &str, node: &str, batch: u64) -> crate::Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.execute(
                "INSERT INTO audit_spool_marks (region, node, batch, at) VALUES (?, ?, ?, ?) ON CONFLICT (region, node) DO UPDATE SET batch = excluded.batch, at = excluded.at WHERE audit_spool_marks.batch < excluded.batch",
                params![region, node, batch as i64, now],
            )
            .map(drop)
        })?;
        Ok(())
    }

    /// The home: how far `region`'s run `node` is merged (0: none of it yet).
    pub fn spool_merged(&self, region: &str, node: &str) -> crate::Result<u64> {
        let b: Option<i64> = self.db.read(|c| c.query_row("SELECT batch FROM audit_spool_cursors WHERE region = ? AND node = ?", params![region, node], |r| r.get(0)).optional())?;
        Ok(b.unwrap_or(0).max(0) as u64)
    }

    /// A read region: an audit row to the spool. Without one it isn't kept: the gate sent the
    /// request home instead ([`Store::unspooled`]); a row only roll writes (a decoy's, from a
    /// request the home answers anyway) is warned of once.
    pub(crate) fn spool_audit(&self, e: &AuditEvent) {
        match self.spool.get() {
            Some(w) => {
                if let Err(why) = w.submit(serde_json::json!({ "kind": "audit", "event": e })) {
                    tracing::error!(id = %e.id, "spooling an audit row failed: {why}");
                }
            }
            None => {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| tracing::warn!("a read region with no spool (ROLL_REGION_SPOOL): requests go to the home, and an audit row written here isn't kept"));
            }
        }
    }

    /// A read region: a grant's use to the spool, for the home to write as its last.
    pub(crate) fn spool_use(&self, id: &str, ip: Option<&str>) {
        if let Some(w) = self.spool.get()
            && let Err(why) = w.submit(serde_json::json!({ "kind": "use", "grant": id, "ip": ip, "at": code_sql::now_ms() }))
        {
            tracing::warn!(grant = id, "spooling a token's use failed: {why}");
        }
    }

    /// The home: merge one read region's spooled rows (rolld's `access:spool-merge:<region>`,
    /// through [`crate::Access::merge_spool`]), noting what's left under `key` (the sealer's id).
    /// A merge that stops early is an error, after its state is noted.
    pub fn merge_spool(&self, reader: &roll_region::spool::Reader, key: &str) -> crate::Result<roll_region::spool::Merged> {
        let keep = code_sql::now_ms() - roll_region::spool::KEEP_MERGED.as_millis() as i64;
        let m = roll_region::spool::merge(reader, &Sink(self), Some(keep));
        for b in &m.breaks {
            tracing::error!(region = %b.region, node = %b.node, batch = b.batch, why = b.why.as_str(), "an access spool batch wasn't appended: {}", b.why.detail());
        }
        self.note_drain(&reader.region, key, &m)?;
        match &m.error {
            Some(e) => Err(crate::Error::Internal(e.clone())),
            None => Ok(m),
        }
    }

    /// The region's spool retired, when roll secrets retires the region: a `retired` break per
    /// node with batches known to wait or merged lately, a `spool_retired` row, and the retirement
    /// kept. Its own merges decide too ([`drain::may_retire`] on this spool's state): one that
    /// merged within the window is left alone (`"retired": false`, and why), as secrets' is.
    pub fn retire_spool_region(&self, region: &str, by: &str) -> crate::Result<serde_json::Value> {
        let sink = Sink(self);
        let state: Option<State> = parse(self.db.read(|c| c.query_row("SELECT state FROM audit_spool_regions WHERE region = ?", [region], |r| r.get::<_, Option<String>>(0)).optional())?.flatten());
        if let Err(why) = drain::may_retire(state.as_ref(), self.db.now_ms()?, drain::WINDOW_MS) {
            tracing::warn!(region, "roll-access's spool isn't retired: {why}");
            return Ok(serde_json::json!({ "retired": false, "why": format!("roll-access's spool isn't retired: {why}") }));
        }
        let cursors = roll_region::spool::Sink::cursors(&sink, region).map_err(crate::Error::Internal)?;
        let breaks = drain::retire_gap(region, &cursors, state.as_ref());
        for b in &breaks {
            roll_region::spool::Sink::broken(&sink, b).map_err(crate::Error::Internal)?;
        }
        let gap: Vec<drain::Gap> = breaks.iter().map(|b| drain::Gap { node: b.node.clone(), batch: b.batch, through: b.through }).collect();
        let now = self.db.now_ms()?;
        let retired = serde_json::to_string(&Retired { at: now, by: by.to_string(), gap: gap.clone() }).expect("JSON");
        self.db.write(|c| {
            c.execute("INSERT INTO audit_spool_regions (region, retired) VALUES (?, ?) ON CONFLICT (region) DO UPDATE SET retired = excluded.retired", params![region, retired])?;
            insert(c, self, &[retire_event(region, by, &gap, now)])
        })?;
        Ok(serde_json::json!({ "retired": true, "retired_at": now, "gap": gap }))
    }

    /// The home: the read regions whose spools it merges (rolld): each holds the reseal back until
    /// it's drained.
    pub fn set_spool_regions(&self, regions: Vec<String>) {
        let _ = self.spool_home.regions.set(regions);
    }

    /// After a merge of `region`'s spool by a node sealing with `key`: its state, written when it
    /// says something new.
    fn note_drain(&self, region: &str, key: &str, merged: &roll_region::spool::Merged) -> crate::Result<()> {
        let now = self.db.now_ms()?;
        let mut states = self.spool_home.states.lock().unwrap_or_else(|e| e.into_inner());
        let (latest, written) = match states.remove(region) {
            Some(s) => s,
            None => {
                let kept: Option<State> = parse(self.db.read(|c| c.query_row("SELECT state FROM audit_spool_regions WHERE region = ?", [region], |r| r.get::<_, Option<String>>(0)).optional())?.flatten());
                (kept.clone().unwrap_or_default(), kept)
            }
        };
        let next = State::after(Some(&latest), key, merged, now);
        let written = if next.changed_from(written.as_ref()) {
            let state = serde_json::to_string(&next).expect("JSON");
            self.db.write(|c| c.execute("INSERT INTO audit_spool_regions (region, state) VALUES (?, ?) ON CONFLICT (region) DO UPDATE SET state = excluded.state", params![region, state]).map(drop))?;
            Some(next.clone())
        } else {
            written
        };
        states.insert(region.to_string(), (next, written));
        Ok(())
    }

    /// Each read region that holds the reseal back or did (configured, or with a row), and why it
    /// isn't drained under `key` (`None`: it is). Empty with one region.
    pub fn spool_pending(&self, key: &str) -> crate::Result<BTreeMap<String, Option<String>>> {
        let rows: Vec<(String, Option<String>, Option<String>)> = self.db.read(|c| c.query("SELECT region, state, retired FROM audit_spool_regions", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let configured = self.spool_home.regions.get().cloned().unwrap_or_default();
        if rows.is_empty() && configured.is_empty() {
            return Ok(BTreeMap::new());
        }
        let now = self.db.now_ms()?;
        let mut by: BTreeMap<String, (Option<String>, Option<String>)> = rows.into_iter().map(|(r, s, t)| (r, (s, t))).collect();
        for r in configured {
            by.entry(r).or_default();
        }
        Ok(by
            .into_iter()
            .map(|(region, (state, retired))| {
                let (state, retired): (Option<State>, Option<Retired>) = (parse(state), parse(retired));
                (region, drain::pending(state.as_ref(), retired.as_ref(), key, now, drain::WINDOW_MS))
            })
            .collect())
    }

    /// The breaks found in read regions' spools, newest first (health).
    pub fn spool_breaks(&self) -> crate::Result<Vec<serde_json::Value>> {
        Ok(self.db.read(|c| {
            c.query("SELECT region, node, batch, through, why, at FROM audit_spool_breaks ORDER BY at DESC LIMIT 50", (), |r| {
                Ok(serde_json::json!({ "region": r.get::<_, String>(0)?, "node": r.get::<_, String>(1)?, "batch": r.get::<_, i64>(2)?, "through": r.get::<_, i64>(3)?, "why": r.get::<_, String>(4)?, "at": r.get::<_, i64>(5)? }))
            })
        })?)
    }
}

struct Sink<'a>(&'a Store);

impl roll_region::spool::Sink for Sink<'_> {
    fn cursors(&self, region: &str) -> Result<std::collections::BTreeMap<String, roll_region::spool::Cursor>, String> {
        let rows: Vec<(String, i64, String)> = self.0.db.read(|c| c.query("SELECT node, batch, hash FROM audit_spool_cursors WHERE region = ?", [region], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))).map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(node, batch, hash)| (node, roll_region::spool::Cursor { batch: batch.max(0) as u64, hash })).collect())
    }

    fn high_water(&self, region: &str) -> Result<BTreeMap<String, u64>, String> {
        let rows: Vec<(String, i64)> = self.0.db.read(|c| c.query("SELECT node, batch FROM audit_spool_marks WHERE region = ?", [region], |r| Ok((r.get(0)?, r.get(1)?)))).map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(|(node, batch)| (node, batch.max(0) as u64)).collect())
    }

    fn append(&self, region: &str, from: Option<&roll_region::spool::Cursor>, batch: &roll_region::spool::Batch) -> Result<(), String> {
        let store = self.0;
        let mut events: Vec<AuditEvent> = Vec::new();
        let mut uses: Vec<(String, Option<String>, i64)> = Vec::new();
        for row in &batch.rows {
            match row["kind"].as_str() {
                Some("audit") => match serde_json::from_value::<AuditEvent>(row["event"].clone()) {
                    Ok(e) => events.push(e),
                    Err(e) => tracing::warn!(region, "a spooled access row didn't read: {e}"),
                },
                Some("use") => {
                    if let Some(id) = row["grant"].as_str() {
                        uses.push((id.to_string(), row["ip"].as_str().map(str::to_string), row["at"].as_i64().unwrap_or(0)));
                    }
                }
                _ => tracing::warn!(region, "a spooled access row of a kind this roll doesn't know: skipped"),
            }
        }
        let (node, n, hash) = (batch.node.as_str(), batch.batch as i64, batch.hash.as_str());
        let res = store.db.write_with(code_sql::Isolation::ReadCommitted, |c| {
            let now = code_sql::now_ms();
            let moved = match from {
                None => c.execute("INSERT INTO audit_spool_cursors (region, node, batch, hash, merged_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (region, node) DO NOTHING", params![region, node, n, hash, now])?,
                Some(f) => c.execute("UPDATE audit_spool_cursors SET batch = ?, hash = ?, merged_at = ? WHERE region = ? AND node = ? AND batch = ? AND hash = ?", params![n, hash, now, region, node, f.batch as i64, f.hash])?,
            };
            if moved != 1 {
                return Err(crate::Error::Conflict(format!("another merge moved {region}'s node {node} past batch {n}")));
            }
            if !events.is_empty() {
                insert(c, store, &events)?;
            }
            for (id, ip, at) in &uses {
                c.execute("UPDATE grants SET last_used_at = ?, last_used_ip = ? WHERE id = ? AND (last_used_at IS NULL OR last_used_at < ?)", params![at, ip, id, at])?;
                if let Some(net) = ip.as_deref().and_then(crate::store::network_of) {
                    c.execute(
                        "INSERT INTO grant_networks (grant_id, network, first_at, last_at) VALUES (?, ?, ?, ?) ON CONFLICT (grant_id, network) DO UPDATE SET last_at = CASE WHEN grant_networks.last_at < excluded.last_at THEN excluded.last_at ELSE grant_networks.last_at END",
                        params![id, net, at, at],
                    )?;
                }
            }
            Ok(())
        });
        res.map_err(|e| e.to_string())
    }

    fn broken(&self, b: &roll_region::spool::Break) -> Result<bool, String> {
        let store = self.0;
        let res = store.db.write_with(code_sql::Isolation::ReadCommitted, |c| {
            let now = code_sql::now_ms();
            let new = c.execute(
                "INSERT INTO audit_spool_breaks (region, node, batch, through, why, at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (region, node, batch, why) DO NOTHING",
                params![b.region, b.node, b.batch as i64, b.through as i64, b.why.as_str(), now],
            )? > 0;
            if new {
                insert(c, store, &[gap_event(b, now)])?;
            }
            Ok(new)
        });
        res.map_err(|e: crate::Error| e.to_string())
    }
}

/// Rows into the log in the caller's transaction: onto the chain when it's kept.
fn insert(c: &code_sql::Conn<'_>, store: &Store, events: &[AuditEvent]) -> crate::Result<()> {
    if let Some(key) = store.audit_key.as_ref() {
        let rows: Vec<(&AuditEvent, Option<&str>)> = events.iter().map(|e| (e, None)).collect();
        crate::audit_chain::append(c, key, &rows, None)?;
        return Ok(());
    }
    for e in events {
        let marks = vec!["?"; 22].join(", ");
        c.execute(&format!("INSERT INTO audit ({}) VALUES ({marks})", crate::store::AUDIT_FIELDS), crate::store::audit_values(e).as_slice())?;
    }
    c.wake("roll_access_sinks");
    Ok(())
}
