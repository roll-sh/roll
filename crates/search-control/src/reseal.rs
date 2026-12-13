//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation";
//! docs/search/architecture.md, "Key rotation"): every value roll search keeps sealed that opens
//! only with a key other than the current one (the rotation's previous key, or a single node's
//! former key file) is opened and sealed again with the current one (when
//! `ROLL_SECRET_KEY_PREVIOUS` can go is docs/secrets.md's to say). Search keeps sealed values in
//! two places, and each gets the pass that fits it:
//!
//! - **The catalog** (code-sql): clusters' passwords, remotes' credentials, export targets'
//!   headers and alert rules' webhook secrets. The pass is roll-keyring's
//!   ([`roll_keyring::reseal`]: pages of 250, one write each, a cursor per current key in
//!   `search_reseal` as `search:reseal:<key id>`, each value replaced only while it's still the one
//!   read). Every node may take a page. The pass can't yet tell whether a node still on an older
//!   key wrote after it finished, so while rotating the status never says "all" and marks the
//!   catalog `unverified` (docs/search/README.md, "Next": roll-keyring's heartbeats).
//! - **Each cluster's state** in object storage: everything a cluster's own APIs seal (watches,
//!   connector, Fleet and inference secrets, notification channels and secure settings, realms,
//!   browser keys' signing secrets, connectors' configuration, repositories' credentials;
//!   [`search_es::seal::reseal_cluster`]). Those aren't rows: only the cluster's owner (the node
//!   holding its lease, where it's loaded) may write its state, and only through its state
//!   updates, which are fenced. So every load on a rotating node reseals the cluster's state in
//!   one update and records it in `search_reseal_clusters` under the current key
//!   ([`Control::reseal_loaded`]). A sleeping cluster's state can't be rewritten without loading
//!   it (its saved state is written only by its owner), so each node walks the catalog's clusters
//!   no load has recorded, by id ([`Store::reseal_pending`]), and wakes the ones placed on it,
//!   `reseal_wakes_per_minute` a pass, unbilled ([`crate::meter::Meter::exempt_load`]), only when
//!   the node has room for them without unloading another, putting each to sleep again once
//!   resealed unless something used it meanwhile. A cluster loaded or placed elsewhere is that
//!   node's to do; one that fails backs off (a minute, doubling, at most an hour).
//!
//! A record says a cluster's state holds nothing only another key opens, which stops being true
//! once a node that isn't rotating (on the old key, or a next key set) may write it: such a node
//! drops a cluster's records as it loads and unloads it, and a rotating node whose previous run
//! sealed with another key (or ran a version that kept no such mark) drops every record made
//! before it started, by the database's clock. That needs a node name that outlives the process
//! (`ROLL_NODE_ID` on a fleet): without one, a node keeps no mark and forgets nothing at start.
//!
//! Only a node that seals with the rotation's new key reseals (`Sealer::rotating`: an older key
//! opens, no next key is set). A value no key opens is counted as unopened, never an error that
//! stops a pass. Deleted clusters kept for restoring aren't loaded: they stay pending until
//! they're restored (and loaded) or purged.

use crate::control::Control;
use crate::store::Store;
use roll_keyring::Reseal;
use roll_keyring::reseal::{Column, Status, Sweep};
use search_es::Cluster;
use search_es::seal::{Resealed, Sealer};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// How often each node takes its turn: catalog pages, then sleeping clusters.
const EVERY: Duration = Duration::from_secs(60);
/// Catalog pages a pass takes.
const PAGES_PER_PASS: usize = 8;
/// Sleeping clusters a pass wakes on one node, one after the other, by default
/// (`SearchConfig::reseal_wakes_per_minute`).
pub const WAKES_PER_PASS: usize = 6;
/// Clusters a pass reads from the catalog at once.
const CLUSTERS_PER_PAGE: i64 = 250;
/// A failed cluster's first wait before it's tried again, and the longest (ms).
const RETRY_FIRST_MS: i64 = 60_000;
const RETRY_MAX_MS: i64 = 3_600_000;
/// How often a running node refreshes its mark, and the age past which a mark is a replaced node's.
const MARK_TOUCH: Duration = Duration::from_secs(3600);
const MARK_KEPT_MS: i64 = 86_400_000;

/// How a catalog column's value is sealed.
#[derive(Clone, Copy)]
pub(crate) enum Which {
    /// The whole value, for the column's associated data.
    Value,
    /// An alert rule's targets (JSON): each webhook's `secret`, for the rule and its place. The
    /// first pass over them reseals what opens; the second counts what didn't (a rule can hold
    /// both, and a value is one outcome).
    AlertTargets { count_unopened: bool },
}

const COLUMNS: &[Column<Which>] = &[
    Column::new("search_clusters", &["id"], "password", Which::Value, |v| crate::store::password_kind(&v[0])),
    Column::new("search_remotes", &["cluster_id", "alias"], "credentials", Which::Value, |v| crate::remotes::kind(&v[0], &v[1], &v[2])).more(&["target_id"]),
    Column::new("search_export_targets", &["cluster_id", "name"], "headers", Which::Value, |v| crate::exports::sealed_kind(&v[0], &v[1])),
    Column::new("search_alert_rules", &["id"], "targets", Which::AlertTargets { count_unopened: false }, |v| v[0].clone()),
    Column::new("search_alert_rules", &["id"], "targets", Which::AlertTargets { count_unopened: true }, |v| v[0].clone()),
];

/// The catalog's keys as the sweep sees them: the store's, and the former one, which only opens.
pub(crate) struct Keys<'a> {
    sealer: &'a Sealer,
    former: Option<&'a Sealer>,
}

impl<'a> Keys<'a> {
    fn of(store: &'a Store) -> Keys<'a> {
        let (sealer, former) = store.sealers();
        Keys { sealer, former }
    }

    fn sweep(&self) -> Sweep<'_, Keys<'a>> {
        Sweep { sealer: self, columns: COLUMNS, table: "search_reseal", prefix: "search:reseal" }
    }

    /// What one sealed value becomes; one in the clear is the store's to seal as it's read.
    fn value(&self, kind: &str, stored: &str) -> Reseal {
        match self.sealer.reseal_text(kind, stored) {
            Reseal::Unopened => match self.former.and_then(|f| f.open_text(kind, stored)).map(zeroize::Zeroizing::new) {
                Some(plain) => Reseal::New(self.sealer.seal_text(kind, &plain)),
                None => Reseal::Unopened,
            },
            r => r,
        }
    }
}

impl roll_keyring::Resealer for Keys<'_> {
    type Which = Which;

    fn key_id(&self) -> String {
        self.sealer.key_id()
    }

    fn opening_ids(&self) -> Vec<String> {
        let mut ids = self.sealer.opening_ids();
        ids.extend(self.former.map(Sealer::key_id));
        ids
    }

    fn rotating(&self) -> bool {
        self.sealer.rotating() || self.former.is_some()
    }

    fn reseal(&self, which: Which, aad: &str, sealed: &str) -> Reseal {
        match which {
            Which::Value => self.value(aad, sealed),
            Which::AlertTargets { count_unopened } => {
                let Ok(Value::Array(mut targets)) = serde_json::from_str::<Value>(sealed) else { return Reseal::Current };
                let (mut changed, mut unopened) = (false, false);
                for (i, t) in targets.iter_mut().enumerate() {
                    let Some(secret) = t.get("secret").and_then(Value::as_str) else { continue };
                    match self.value(&crate::alerts::sealed_kind(aad, i), secret) {
                        Reseal::Current => {}
                        Reseal::Unopened => unopened = true,
                        Reseal::New(v) => {
                            t["secret"] = Value::String(v);
                            changed = true;
                        }
                    }
                }
                match (changed, unopened && count_unopened) {
                    (true, _) => Reseal::New(Value::Array(targets).to_string()),
                    (false, true) => Reseal::Unopened,
                    (false, false) => Reseal::Current,
                }
            }
        }
    }
}

/// The node's own mark of the key it seals with, in `search_reseal`.
fn node_mark(node: &str) -> String {
    format!("search:node-key:{node}")
}

/// Under the current key: clusters to do, and what the loads that did found.
pub(crate) struct Counts {
    pending: i64,
    deleted_pending: i64,
    failing: i64,
    resealed: i64,
    unopened: i64,
}

impl Store {
    /// The catalog's reseal under the current key.
    pub fn catalog_resealed(&self) -> anyhow::Result<Status> {
        let keys = Keys::of(self);
        Ok(self.db().read(|c| keys.sweep().status(c))?)
    }

    /// One page of the catalog's reseal: `false` once a pass under the current key is finished
    /// (or none is needed). Every node may call it; each page is one write that leaves nothing of
    /// the values it replaced in the file (`Db::write_erasing`).
    pub fn reseal_page(&self) -> anyhow::Result<bool> {
        use roll_keyring::Resealer as _;
        let keys = Keys::of(self);
        if !keys.rotating() {
            return Ok(false);
        }
        let now = self.db().now_ms()?;
        Ok(self.db().write_erasing(|c| keys.sweep().page(c, now))?)
    }

    /// Records that cluster `cluster_id`'s state was resealed under key `key` (`r`: what that load
    /// did), by the database's clock; a failure it had is forgotten.
    pub(crate) fn note_resealed(&self, cluster_id: &str, key: &str, r: &Resealed) -> anyhow::Result<()> {
        let (resealed, unopened, at) = (r.resealed as i64, r.unopened as i64, self.db().now_ms()?);
        self.db().write(|x| {
            x.execute(
                "INSERT INTO search_reseal_clusters (cluster_id, key, resealed, unopened, at) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (cluster_id, key) DO UPDATE SET resealed = search_reseal_clusters.resealed + excluded.resealed, unopened = excluded.unopened, at = excluded.at",
                code_sql::params![cluster_id, key, resealed, unopened, at],
            )?;
            x.execute("DELETE FROM search_reseal_failures WHERE cluster_id = ?1 AND key = ?2", code_sql::params![cluster_id, key])
        })?;
        Ok(())
    }

    /// Records that resealing cluster `cluster_id` under key `key` failed: it's tried again after a
    /// minute, doubling each time, at most an hour.
    pub(crate) fn note_reseal_failed(&self, cluster_id: &str, key: &str) -> anyhow::Result<()> {
        let now = self.db().now_ms()?;
        self.db().write(|x| {
            let attempts: i64 = x
                .query("SELECT attempts FROM search_reseal_failures WHERE cluster_id = ?1 AND key = ?2", code_sql::params![cluster_id, key], |r| r.get(0))?
                .first()
                .copied()
                .unwrap_or(0)
                + 1;
            let wait = RETRY_FIRST_MS.saturating_mul(1 << (attempts - 1).clamp(0, 6)).min(RETRY_MAX_MS);
            x.execute(
                "INSERT INTO search_reseal_failures (cluster_id, key, attempts, retry_at) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (cluster_id, key) DO UPDATE SET attempts = excluded.attempts, retry_at = excluded.retry_at",
                code_sql::params![cluster_id, key, attempts, now + wait],
            )
        })?;
        Ok(())
    }

    /// Whether cluster `cluster_id` has a record under key `key`.
    fn has_reseal(&self, cluster_id: &str, key: &str) -> anyhow::Result<bool> {
        let n: i64 = self.db().read(|x| x.query_row("SELECT COUNT(*) FROM search_reseal_clusters WHERE cluster_id = ?1 AND key = ?2", code_sql::params![cluster_id, key], |r| r.get(0)))?;
        Ok(n > 0)
    }

    /// Drops cluster `cluster_id`'s records under every key (a node that isn't rotating may write
    /// its state with an older key), reading first so a cluster without any costs no write.
    pub(crate) fn forget_cluster_reseals(&self, cluster_id: &str) -> anyhow::Result<()> {
        let n: i64 = self.db().read(|x| x.query_row("SELECT COUNT(*) FROM search_reseal_clusters WHERE cluster_id = ?1", code_sql::params![cluster_id], |r| r.get(0)))?;
        if n > 0 {
            self.db().write(|x| x.execute("DELETE FROM search_reseal_clusters WHERE cluster_id = ?1", code_sql::params![cluster_id]))?;
        }
        Ok(())
    }

    /// Forgets the records under key `key` made before `before` (the database's clock).
    pub(crate) fn forget_reseals_before(&self, key: &str, before: i64) -> anyhow::Result<usize> {
        Ok(self.db().write(|x| x.execute("DELETE FROM search_reseal_clusters WHERE key = ?1 AND at < ?2", code_sql::params![key, before]))?)
    }

    /// The key node `node` sealed with when it last started, and marks `key` (`<key>@<ms>`, the
    /// database's clock `now`) as this run's. A running node refreshes its mark hourly
    /// ([`Store::touch_node_key`]), so other marks over a day old, whatever key they name, are
    /// those of nodes replaced since (a new instance has a new name): they go.
    pub(crate) fn swap_node_key(&self, node: &str, key: &str, now: i64) -> anyhow::Result<Option<String>> {
        let at = node_mark(node);
        let prefix = node_mark("");
        Ok(self.db().write(|x| {
            let was: Option<String> = x.query("SELECT value FROM search_reseal WHERE key = ?1", code_sql::params![at], |r| r.get(0))?.into_iter().next();
            let mark = format!("{key}@{now}");
            x.execute("INSERT INTO search_reseal (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value", code_sql::params![at, mark])?;
            let marks: Vec<(String, String)> = x.query("SELECT key, value FROM search_reseal WHERE key LIKE ?1", code_sql::params![format!("{prefix}%")], |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (k, v) in marks {
                let old = v.split_once('@').is_some_and(|(_, ms)| ms.parse::<i64>().is_ok_and(|ms| ms < now - MARK_KEPT_MS));
                if k != at && old {
                    x.execute("DELETE FROM search_reseal WHERE key = ?1", code_sql::params![k])?;
                }
            }
            Ok::<_, code_sql::Error>(was.map(|v| v.split_once('@').map_or(v.clone(), |(k, _)| k.to_string())))
        })?)
    }

    /// Refreshes node `node`'s mark of key `key` to `now` (the database's clock): it's running.
    pub(crate) fn touch_node_key(&self, node: &str, key: &str, now: i64) -> anyhow::Result<()> {
        self.db().write(|x| x.execute("UPDATE search_reseal SET value = ?2 WHERE key = ?1", code_sql::params![node_mark(node), format!("{key}@{now}")]))?;
        Ok(())
    }

    /// Under key `key`: live clusters no load has resealed, deleted ones kept for restoring that
    /// none had, live ones backing off after a failure, and what the loads that did resealed and
    /// couldn't open.
    pub(crate) fn reseal_counts(&self, key: &str) -> anyhow::Result<Counts> {
        let none = "NOT EXISTS (SELECT 1 FROM search_reseal_clusters r WHERE r.cluster_id = c.id AND r.key = ?1)";
        let sql = format!(
            "SELECT (SELECT COUNT(*) FROM search_clusters c WHERE deleting = 0 AND deleted_at IS NULL AND {none}), \
             (SELECT COUNT(*) FROM search_clusters c WHERE deleting = 0 AND deleted_at IS NOT NULL AND {none}), \
             (SELECT COUNT(*) FROM search_clusters c JOIN search_reseal_failures f ON f.cluster_id = c.id AND f.key = ?1 WHERE deleting = 0 AND deleted_at IS NULL AND {none}), \
             (SELECT COALESCE(SUM(r.resealed), 0) FROM search_reseal_clusters r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.key = ?1), \
             (SELECT COALESCE(SUM(r.unopened), 0) FROM search_reseal_clusters r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.key = ?1)"
        );
        Ok(self.db().read(|x| {
            x.query_row(&sql, code_sql::params![key], |r| Ok(Counts { pending: r.get(0)?, deleted_pending: r.get(1)?, failing: r.get(2)?, resealed: r.get(3)?, unopened: r.get(4)? }))
        })?)
    }
}

impl Control {
    /// The reseal under the current deployment key, as `GET /v1/search` shows the operator:
    /// `{key, resealed: "all" | count, unopened, finished_at, catalog, clusters: {pending,
    /// deleted_pending, failing}}`. While this node is rotating, `resealed` is a count and `catalog`
    /// is `"unverified"`: the catalog's pass can't yet see a node still on an older key writing
    /// after it finished. `"all"` only when nothing is to be resealed. Whether the previous key can
    /// go is docs/secrets.md's ("Key rotation"), not this answer's.
    pub fn resealed(&self) -> anyhow::Result<Value> {
        let catalog = self.store.catalog_resealed()?;
        let rotating = self.cfg.sealer.as_ref().is_some_and(|s| s.rotating());
        let mut n = match &self.cfg.sealer {
            Some(s) => self.store.reseal_counts(&s.key_id())?,
            None => Counts { pending: 0, deleted_pending: 0, failing: 0, resealed: 0, unopened: 0 },
        };
        if !rotating {
            (n.pending, n.deleted_pending, n.failing) = (0, 0, 0);
        }
        let all = !rotating && catalog.all && n.unopened == 0;
        let count = if all { json!("all") } else { json!(catalog.resealed as i64 + n.resealed) };
        let mut out = json!({
            "key": catalog.key,
            "resealed": count,
            "unopened": catalog.unopened as i64 + n.unopened,
            "finished_at": catalog.finished_at,
            "clusters": { "pending": n.pending, "deleted_pending": n.deleted_pending, "failing": n.failing },
        });
        if rotating {
            out["catalog"] = json!("unverified");
        }
        Ok(out)
    }

    /// Reseals loaded cluster `cluster`'s state under the current key and records it, on a node
    /// that's rotating; on any other, drops the cluster's records, since it may write the state with
    /// an older key. Run by every load and unload (the node holding its lease).
    pub(crate) async fn reseal_loaded(&self, cluster: &Arc<Cluster>) {
        let id = crate::meter::id_of(cluster);
        let Some(key) = cluster.config.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id()) else {
            if let Err(e) = self.store.forget_cluster_reseals(id) {
                tracing::warn!(cluster = cluster.name, error = %e, "forgetting a search cluster's reseal failed");
            }
            return;
        };
        if self.wakes.is_deleting(&cluster.name) {
            return;
        }
        match Box::pin(search_es::seal::reseal_cluster(cluster)).await {
            Ok(r) => {
                if r.resealed > 0 || r.unopened > 0 {
                    tracing::info!(cluster = cluster.name, resealed = r.resealed, unopened = r.unopened, "resealed the cluster's secrets under the current deployment key");
                }
                // A load that found nothing to do and a record already there writes nothing.
                let kept = r == Resealed::default() && self.store.has_reseal(id, &key).unwrap_or(false);
                if !kept && let Err(e) = self.store.note_resealed(id, &key, &r) {
                    tracing::warn!(cluster = cluster.name, error = %e, "recording a search cluster's reseal failed");
                }
            }
            Err(e) => {
                tracing::warn!(cluster = cluster.name, error = %e.reason(), "resealing a search cluster's secrets failed: tried again later");
                if let Err(e) = self.store.note_reseal_failed(id, &key) {
                    tracing::warn!(cluster = cluster.name, error = %e, "recording a search cluster's failed reseal failed");
                }
            }
        }
    }

    /// Drops loaded cluster `cluster`'s records on a node that isn't rotating, as it unloads.
    pub(crate) fn reseal_unloading(&self, cluster: &Cluster) {
        if cluster.config.sealer.as_ref().is_some_and(|s| s.rotating()) {
            return;
        }
        if let Err(e) = self.store.forget_cluster_reseals(crate::meter::id_of(cluster)) {
            tracing::warn!(cluster = cluster.name, error = %e, "forgetting a search cluster's reseal failed");
        }
    }

    /// At the node's start: marks the key it seals with, and when it's rotating onto a key its
    /// previous run didn't seal with (or that run kept no mark), forgets every cluster record made
    /// before now (the database's clock); then the reseal, every [`EVERY`] while it's rotating:
    /// catalog pages, then the clusters no load has resealed that are this node's to.
    pub(crate) fn start_reseal(&self) {
        use roll_keyring::Resealer as _;
        let Some(me) = self.me.get().cloned() else { return };
        let rotating = self.cfg.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id());
        match self.cfg.sealer.as_ref().map(|s| s.key_id()) {
            Some(_) if !self.cfg.stable_node_name => {
                if rotating.is_some() {
                    tracing::info!("this search node's name is new each start (no ROLL_NODE_ID), so it keeps no mark of its key and forgets no cluster's reseal as it starts");
                }
            }
            Some(key) => {
                let forget = |before: i64| match self.store.forget_reseals_before(&key, before) {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(clusters = n, "search clusters resealed before this node switched keys are resealed again"),
                    Err(e) => tracing::warn!(error = %e, "forgetting search clusters' earlier reseals failed"),
                };
                let marked = self.db_now().and_then(|now| Ok((now, self.store.swap_node_key(&self.cfg.node_name, &key, now)?)));
                match marked {
                    Ok((now, was)) if rotating.is_some() && was.as_deref() != Some(key.as_str()) => forget(now),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "marking the key this search node seals with failed"),
                }
            }
            None => {}
        }
        if !Keys::of(&self.store).rotating() && rotating.is_none() {
            return;
        }
        let marked = self.cfg.stable_node_name.then(|| self.cfg.sealer.as_ref().map(|s| s.key_id())).flatten();
        tokio::spawn(async move {
            let (mut after, mut touched) = (String::new(), std::time::Instant::now());
            loop {
                tokio::time::sleep(EVERY).await;
                let Some(c) = me.upgrade() else { return };
                if let Some(key) = marked.as_deref().filter(|_| touched.elapsed() >= MARK_TOUCH) {
                    if let Err(e) = c.db_now().and_then(|now| c.store.touch_node_key(&c.cfg.node_name, key, now)) {
                        tracing::warn!(error = %e, "refreshing the mark of the key this search node seals with failed");
                    }
                    touched = std::time::Instant::now();
                }
                for _ in 0..PAGES_PER_PASS {
                    match c.store.reseal_page() {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => {
                            tracing::warn!(error = %e, "resealing roll search's catalog under the current deployment key");
                            break;
                        }
                    }
                }
                if let Err(e) = c.reseal_sleeping(&mut after).await {
                    tracing::warn!(error = %e, "listing search clusters to reseal failed");
                }
            }
        });
    }

    fn db_now(&self) -> anyhow::Result<i64> {
        Ok(self.store.db().now_ms()?)
    }

    /// One pass over the clusters no load has resealed under the current key, from the one after
    /// `after` (moved on as it goes; back to the start once the catalog has no more). A cluster
    /// whose password no key here opens is recorded with it unopened (its state can't be read).
    pub async fn reseal_sleeping(&self, after: &mut String) -> anyhow::Result<()> {
        let Some(key) = self.cfg.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id()) else { return Ok(()) };
        let page = self.store.reseal_pending(&key, after, CLUSTERS_PER_PAGE, self.db_now()?).await?;
        let full = page.len() as i64 == CLUSTERS_PER_PAGE;
        let (mut woke, mut skipped) = (0, false);
        for c in &page {
            if let Some(l) = self.node.get_loaded(&c.name) {
                self.reseal_loaded(&l.cluster).await;
            } else if !self.wakes.is_deleting(&c.name) && self.wakes_here(&c.name) {
                // Out of wakes for this pass, or no room without unloading a cluster in use: the
                // loaded ones further on are still done, and the next pass goes on from here.
                if skipped || woke == self.cfg.reseal_wakes_per_minute || !self.node.wake_fits() {
                    skipped = true;
                    continue;
                }
                woke += 1;
                self.reseal_wake(c.clone(), &key).await;
            }
            if !skipped {
                after.clone_from(&c.id);
            }
        }
        if !full && !skipped {
            after.clear();
        }
        Ok(())
    }

    /// Wakes sleeping cluster `c` for its reseal, which its load does ([`Control::reseal_loaded`]).
    /// Unbilled ([`crate::meter::Meter::exempt_load`]; a capped one too, as managing it is) and put
    /// back to sleep, unless something keeps it (a request, a task, a job, a sync, a follower):
    /// then it's billed from now and sleeps when idle. An always-on cluster under no cap stays
    /// loaded, billed as ever. A password no key here opens is a failure, tried again later (the
    /// catalog's pass counts it unopened).
    async fn reseal_wake(&self, mut c: crate::store::SearchCluster, key: &str) {
        if self.store.reveal_one(&mut c).is_err() {
            if let Err(e) = self.store.note_reseal_failed(&c.id, key) {
                tracing::warn!(cluster = c.name, error = %e, "recording a search cluster's failed reseal failed");
            }
            return;
        }
        let always_on = c.idle_timeout_s == 0 && c.spend_capped_at.is_none();
        if !always_on {
            self.meter.exempt_load(&c.id);
        }
        let opened = self.node.open(crate::control::spec_for(&c)).await;
        self.meter.end_exempt(&c.id);
        match opened {
            Ok(_) if always_on => {}
            Ok(l) => {
                if !self.node.unload_if_unused(&l).await {
                    self.meter.bill_from_now(&c.id);
                }
            }
            Err(e) => {
                tracing::info!(cluster = c.name, error = %e, "waking a search cluster to reseal its secrets failed: tried again later");
                if let Err(e) = self.store.note_reseal_failed(&c.id, key) {
                    tracing::warn!(cluster = c.name, error = %e, "recording a search cluster's failed reseal failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    const DAY: i64 = 86_400_000;

    /// A running node's mark outlives a day (refreshed hourly), so its restart on the same key
    /// forgets nothing; a replaced node's mark over a day old goes, whatever key it names.
    #[test]
    fn a_running_node_keeps_its_mark_and_a_replaced_node_s_goes() {
        let s = crate::store::Store::memory().unwrap();
        assert_eq!(s.swap_node_key("a", "K", 1_000).unwrap(), None);
        assert_eq!(s.swap_node_key("b", "K", 1_000).unwrap(), None);
        assert_eq!(s.swap_node_key("gone", "OLD", 1_000).unwrap(), None);
        // b runs on, refreshing its mark; two days later a deploy restarts a, then b.
        s.touch_node_key("b", "K", 1_000 + 2 * DAY - 3_600_000).unwrap();
        assert_eq!(s.swap_node_key("a", "K", 1_000 + 2 * DAY).unwrap().as_deref(), Some("K"));
        assert_eq!(s.swap_node_key("b", "K", 1_000 + 2 * DAY + 60_000).unwrap().as_deref(), Some("K"), "a running node's mark is kept");
        assert_eq!(s.swap_node_key("gone", "K", 1_000 + 2 * DAY + 120_000).unwrap(), None, "a replaced node's mark of an older key went");
    }
}
