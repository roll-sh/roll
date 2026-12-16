//! The home's view of every read region's spool after a key rotation (docs/secrets/multi-region.md,
//! 4.9; docs/secrets.md, "In several regions"): the merger records each region's state in
//! `audit_spool_regions` ([`roll_region::drain::State`]), and health's `"resealed": "all"` waits
//! until every region's spool is drained under the current key, so `ROLL_SECRET_KEY_PREVIOUS` goes
//! only once no batch MACed under it waits. A region gone for good is retired by the operator
//! (`POST /v1/secrets/regions/{region}/retire`): what it hadn't merged is reported as a gap, and it
//! stops holding the reseal back. With no read region nothing is written, and health reads one
//! empty table.

use crate::{Caller, Error, Result, Secrets};
use code_sql::{OptionalExtension, params};
use roll_region::drain::{self, Retired, State};
use roll_region::spool::Merged;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS audit_spool_regions (
    region TEXT PRIMARY KEY,
    state TEXT,
    retired TEXT
);
";

/// What else a retirement retires (roll-access's spool, in rolld): the region and who retired it.
pub type RetireHook = Arc<dyn Fn(&str, &str) -> std::result::Result<Value, String> + Send + Sync>;

/// The home's side of read regions' spools on this node.
pub(crate) struct SpoolHome {
    /// Each region's last merge here, for health.
    pub(crate) rounds: std::sync::Mutex<BTreeMap<String, Value>>,
    /// Each region's state after the last merge here, and what of it is in the database.
    states: std::sync::Mutex<BTreeMap<String, (State, Option<State>)>>,
    /// The read regions with a spool (`ROLL_REGION_SPOOL`), set by rolld at the home.
    regions: std::sync::OnceLock<Vec<String>>,
    on_retire: std::sync::OnceLock<RetireHook>,
    /// [`drain::WINDOW_MS`] (tests shorten it).
    window_ms: std::sync::atomic::AtomicI64,
}

impl Default for SpoolHome {
    fn default() -> SpoolHome {
        SpoolHome { rounds: Default::default(), states: Default::default(), regions: Default::default(), on_retire: Default::default(), window_ms: drain::WINDOW_MS.into() }
    }
}

/// One region as health sees it.
pub(crate) struct RegionDrain {
    pub(crate) state: Option<State>,
    pub(crate) retired: Option<Retired>,
    /// Why it isn't drained under the current key (`None`: it is).
    pub(crate) pending: Option<String>,
}

type Row = (Option<String>, Option<String>);

fn parse<T: serde::de::DeserializeOwned>(s: Option<String>) -> Option<T> {
    s.and_then(|s| serde_json::from_str(&s).ok())
}

impl Secrets {
    /// The home: the read regions whose spools it merges (rolld, from `ROLL_REGION_SPOOL`). Each
    /// holds the reseal's "all" back until it's drained.
    pub fn set_spool_regions(&self, regions: Vec<String>) {
        let _ = self.spool_home.regions.set(regions);
    }

    /// The home: what else retiring a region retires (roll-access's spool).
    pub fn on_region_retire(&self, hook: RetireHook) {
        let _ = self.spool_home.on_retire.set(hook);
    }

    /// Tests: the drain's window, in place of five minutes.
    #[doc(hidden)]
    pub fn set_spool_window_ms(&self, ms: i64) {
        self.spool_home.window_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    fn spool_window_ms(&self) -> i64 {
        self.spool_home.window_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// After a merge of `region`'s spool: its state, written when it says something new.
    pub(crate) fn note_drain(&self, region: &str, merged: &Merged) -> Result<()> {
        let key = self.keys()?.current_id().to_string();
        let now = self.db.now_ms()?;
        let mut states = self.spool_home.states.lock().unwrap_or_else(|e| e.into_inner());
        let (latest, written) = match states.remove(region) {
            Some(s) => s,
            // The first merge on this node (the singleton moved here): go on from what's kept.
            None => {
                let kept: Option<State> = parse(self.db.read(|c| c.query_row("SELECT state FROM audit_spool_regions WHERE region = ?", [region], |r| r.get::<_, Option<String>>(0)).optional())?.flatten());
                (kept.clone().unwrap_or_default(), kept)
            }
        };
        let next = State::after(Some(&latest), &key, merged, now);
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

    /// Every region that holds the reseal back or did: those configured, and those with a row.
    pub(crate) fn spool_drains(&self) -> Result<BTreeMap<String, RegionDrain>> {
        let rows: Vec<(String, Option<String>, Option<String>)> = self.db.read(|c| c.query("SELECT region, state, retired FROM audit_spool_regions", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let configured = self.spool_home.regions.get().cloned().unwrap_or_default();
        if rows.is_empty() && configured.is_empty() {
            return Ok(BTreeMap::new());
        }
        let key = self.keys.as_ref().map(|k| k.current_id().to_string()).unwrap_or_default();
        let (now, window) = (self.db.now_ms()?, self.spool_window_ms());
        let mut by: BTreeMap<String, Row> = rows.into_iter().map(|(r, s, t)| (r, (s, t))).collect();
        for r in configured {
            by.entry(r).or_default();
        }
        Ok(by
            .into_iter()
            .map(|(region, (state, retired))| {
                let (state, retired): (Option<State>, Option<Retired>) = (parse(state), parse(retired));
                let pending = drain::pending(state.as_ref(), retired.as_ref(), &key, now, window);
                (region, RegionDrain { state, retired, pending })
            })
            .collect())
    }

    /// `POST /v1/secrets/regions/{region}/retire` (the operator's): a read region gone for good
    /// stops holding the reseal back. Refused while its spool still merges (it drains on its own).
    /// What its nodes hadn't merged is reported as a gap: a `retired` break per node (health's
    /// `spool_broken`, and an `audit.spool_gap` row where the node's batches went), and an
    /// `audit.spool_retire` row in every project's log. Merging goes on: a batch that turns up
    /// later is merged then. roll-access's spool is retired with it unless its own merges are
    /// recent (the answer's `access` says so: `"retired": false` and why).
    pub fn retire_region(&self, region: &str, caller: &Caller) -> Result<Value> {
        if !caller.grants.everything() || caller.principal != "operator" {
            return Err(Error::Forbidden("retiring a region's spool is the operator's".into()));
        }
        let keys = self.keys()?;
        let mut drains = self.spool_drains()?;
        let Some(d) = drains.remove(region) else { return Err(Error::NotFound(format!("no read region {region} spools to this deployment"))) };
        let now = self.db.now_ms()?;
        drain::may_retire(d.state.as_ref(), now, self.spool_window_ms()).map_err(|why| Error::Conflict("conflict", format!("{region} isn't retired: {why}")))?;
        if let Some(r) = d.retired.as_ref().filter(|r| d.state.as_ref().and_then(|s| s.ok_at).is_none_or(|ok| ok <= r.at)) {
            return Ok(json!({ "region": region, "retired_at": r.at, "gap": r.gap, "already": true }));
        }
        let sink = crate::audit::SpoolSink(self);
        let cursors = roll_region::spool::Sink::cursors(&sink, region).map_err(Error::Internal)?;
        let breaks = drain::retire_gap(region, &cursors, d.state.as_ref());
        for b in &breaks {
            roll_region::spool::Sink::broken(&sink, b).map_err(Error::Internal)?;
        }
        let gap: Vec<drain::Gap> = breaks.iter().map(|b| drain::Gap { node: b.node.clone(), batch: b.batch, through: b.through }).collect();
        let retired = Retired { at: now, by: caller.principal.clone(), gap: gap.clone() };
        let what = if gap.is_empty() { "no batch was known to wait".to_string() } else { gap.iter().map(|g| if g.through > g.batch { format!("node {} batches {}–{}", g.node, g.batch, g.through) } else { format!("node {} batch {}", g.node, g.batch) }).collect::<Vec<_>>().join(", ") };
        let summary = format!("the operator retired {region}'s spool, gone for good: what its nodes hadn't merged is a gap ({what}, and anything written after them), unless it turns up and is merged later");
        let stored = serde_json::to_string(&retired).expect("JSON");
        self.db.write(|c| -> Result<()> {
            c.execute("INSERT INTO audit_spool_regions (region, retired) VALUES (?, ?) ON CONFLICT (region) DO UPDATE SET retired = excluded.retired", params![region, stored])?;
            for project in c.query("SELECT project_id FROM projects WHERE closed_at IS NULL", (), |r| r.get::<_, String>(0))? {
                crate::audit::record(c, keys, &project, caller, "audit.spool_retire", None, None, &[], &summary, now)?;
            }
            Ok(())
        })?;
        tracing::warn!(region, "{summary}");
        let access = match self.spool_home.on_retire.get() {
            Some(hook) => match hook(region, &caller.principal) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(region, "retiring roll-access's spool: {e}");
                    json!({ "error": e })
                }
            },
            None => Value::Null,
        };
        Ok(json!({ "region": region, "retired_at": now, "gap": gap, "access": access }))
    }

    /// Health's `region.spool.regions` entries and `drained_since`, from [`Secrets::spool_drains`].
    pub(crate) fn drain_health(&self, drains: &BTreeMap<String, RegionDrain>) -> Result<(serde_json::Map<String, Value>, bool)> {
        let rounds = self.spool_home.rounds.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let cursors: Vec<(String, String, i64, i64)> = self.db.read(|c| c.query("SELECT region, node, batch, merged_at FROM audit_spool_cursors ORDER BY region, node", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
        let now = self.db.now_ms()?;
        let window = self.spool_window_ms();
        let mut all = true;
        let regions = drains
            .iter()
            .map(|(region, d)| {
                all &= d.pending.is_none();
                // Nodes merged lately (every run ever merged would grow without end).
                let nodes: Vec<Value> = cursors.iter().filter(|c| &c.0 == region && c.3 > now - 7 * 86_400_000).map(|(_, node, batch, at)| json!({ "node": node, "batch": batch, "merged_at": at })).collect();
                let s = d.state.as_ref();
                let waiting = s.and_then(|s| s.waiting.as_ref()).map(|w| json!({ "batches": w.batches, "oldest_at": w.oldest_at, "not_current": w.not_current, "unread": w.unread }));
                let v = json!({
                    "nodes": nodes,
                    "last_merge": rounds.get(region),
                    "merged_at": s.and_then(|s| s.ok_at),
                    "error": s.and_then(|s| s.error.as_ref()),
                    "waiting": waiting,
                    "old_key_nodes": s.map(|s| s.old_key_runs(now, window)).unwrap_or_default(),
                    "drained": d.pending.is_none(),
                    "waiting_on": d.pending,
                    "retired": d.retired,
                });
                (region.clone(), v)
            })
            .collect();
        Ok((regions, all))
    }
}
