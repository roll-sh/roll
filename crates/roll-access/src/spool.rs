//! roll-access in a read region (docs/secrets/multi-region.md, 4.4): the gate's audit rows and a
//! grant's last uses, which a replica can't write, go to the region's spool
//! (`access/spool/<region>/<node>/<batch>`), and the home merges them into its `audit_head` chain
//! and `grants`, as roll secrets merges its own (roll-secrets' audit.rs). A batch that's missing
//! or doesn't check out is never appended: it's kept in `audit_spool_breaks` and leaves a row in
//! the chain (`decision: "spool_gap"`).

use crate::store::{AuditEvent, Store};
use code_sql::params;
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
";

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
    }
}

impl Store {
    /// A read region: this node's spool for the gate's rows and grants' uses (rolld sets it once).
    pub fn set_spool(&self, writer: Arc<roll_region::spool::Writer>) {
        let _ = self.spool.set(writer);
    }

    /// A read region: an audit row to the spool. Without one it's dropped (warned once): the
    /// replica can't hold it, and waiting would hold the request.
    pub(crate) fn spool_audit(&self, e: &AuditEvent) {
        match self.spool.get() {
            Some(w) => {
                if let Err(why) = w.submit(serde_json::json!({ "kind": "audit", "event": e })) {
                    tracing::error!(id = %e.id, "spooling an audit row failed: {why}");
                }
            }
            None => {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| tracing::warn!("a read region with no spool (ROLL_REGION_SPOOL): the gate's audit rows here aren't kept"));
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

    /// The home: merge one read region's spooled rows (rolld's `access:spool-merge:<region>`).
    pub fn merge_spool(&self, reader: &roll_region::spool::Reader) -> crate::Result<roll_region::spool::Merged> {
        let keep = code_sql::now_ms() - roll_region::spool::KEEP_MERGED.as_millis() as i64;
        let m = roll_region::spool::merge(reader, &Sink(self), Some(keep)).map_err(crate::Error::Internal)?;
        for b in &m.breaks {
            tracing::error!(region = %b.region, node = %b.node, batch = b.batch, why = b.why.as_str(), "an access spool batch wasn't appended: {}", b.why.detail());
        }
        Ok(m)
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

    fn broken(&self, b: &roll_region::spool::Break) -> Result<(), String> {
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
            Ok(())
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
        let marks = vec!["?"; 21].join(", ");
        c.execute(&format!("INSERT INTO audit ({}) VALUES ({marks})", crate::store::AUDIT_FIELDS), crate::store::audit_values(e).as_slice())?;
    }
    c.wake("roll_access_sinks");
    Ok(())
}
