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
//!   read). Every node may take a page.
//! - **Each cluster's state** in object storage: everything a cluster's own APIs seal (watches,
//!   connector, Fleet and inference secrets, notification channels and secure settings, realms,
//!   browser keys' signing secrets, connectors' configuration, repositories' credentials;
//!   [`search_es::seal::reseal_cluster`]). Those aren't rows: only the cluster's owner (the node
//!   holding its lease, where it's loaded) may write its state, and only through its state
//!   updates, which are fenced. So every load on a rotating node reseals the cluster's state in
//!   one update and records it in `search_reseal_clusters` under the current key
//!   ([`Control::reseal_loaded`]): once the instance is published and serves, so the request that
//!   woke it never waits for the walk. Until that update the state's old-key values open with the
//!   previous key as they did, and the cluster has no record: it counts as pending. A request
//!   served meanwhile can carry a value it read before the reseal into an update after it (a
//!   watch put back with its secrets redacted, an inference endpoint's or a realm's kept
//!   secret), so on a rotating node every state update seals again what it changed of the state
//!   it's about to save (`search_es::seal::reseal_changed`, in `Cluster::update`): none saves a
//!   value under the previous key. One reseal of
//!   a cluster runs at a time (the load's and the pass's take turns). A sleeping cluster's state
//!   can't be rewritten without loading
//!   it (its saved state is written only by its owner), so each node walks the catalog's clusters
//!   no load has recorded, by id ([`Store::reseal_pending`]), and wakes the ones placed on it,
//!   `reseal_wakes_per_minute` a pass, unbilled ([`crate::meter::Meter::exempt_load`]), each only
//!   when the node has room for what it last held loaded without unloading another
//!   ([`Control::wake_room`]), putting each to sleep again once
//!   resealed unless something used it meanwhile. One at its spend cap is woken with its job
//!   scheduler held (`search_server::Node`: a capped cluster's never runs), so it runs nothing of
//!   its own and stays at its cap. A cluster loaded or placed elsewhere is that
//!   node's to do; one that fails backs off (a minute, doubling, at most an hour).
//!
//! **Nodes still on an older key.** During a rolling or blue/green deploy, nodes not yet replaced
//! still seal with the old key. Every node, rotating or not, runs roll-keyring's [`Heartbeat`] for
//! search's cursor table and prefix for as long as it runs ([`start_heartbeat`]), saying which key
//! it seals with. The catalog's pass counts as done only if it began after the newest heartbeat of
//! a node on another key plus [`roll_keyring::reseal::LIVE_MS`] (roll-keyring's rule), and a
//! cluster's record counts only if it was made after that too: while such a node may be live, the
//! sleeping clusters wait, and once none is, the clusters recorded before are resealed again.
//!
//! Only a node that seals with the rotation's new key reseals (`Sealer::rotating`: an older key
//! opens, no next key is set). A value no key opens is counted as unopened, never an error that
//! stops a pass. Deleted clusters kept for restoring aren't loaded: they stay pending until
//! they're restored (and loaded) or purged.

use crate::control::Control;
use crate::store::Store;
use roll_keyring::Reseal;
use roll_keyring::reseal::{Column, Heartbeat, Status, Sweep};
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
/// Search's cursor table and the prefix of its cursors and heartbeats in it.
const TABLE: &str = "search_reseal";
const PREFIX: &str = "search:reseal";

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
        Sweep { sealer: self, columns: COLUMNS, table: TABLE, prefix: PREFIX }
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

/// Under the current key: clusters to do, and what the loads that did found.
pub(crate) struct Counts {
    pending: i64,
    deleted_pending: i64,
    failing: i64,
    resealed: i64,
    unopened: i64,
}

/// This node's reseal heartbeat (roll-keyring's "Nodes still on the old key"): started where the
/// store's sealer is, on every node, rotating or not, and held for the node's life.
pub(crate) fn start_heartbeat(store: &Store) -> Heartbeat {
    Heartbeat::start(store.db().clone(), TABLE, PREFIX, &Keys::of(store))
}

/// Drops the cluster records under `key` that a node on another key may have written after, while
/// its heartbeat still says so (it's deleted once a day old): at the node's start, before its
/// own first heartbeat prunes old ones, and on every pass.
pub(crate) fn forget_superseded(store: &Store, key: &str) -> anyhow::Result<Option<i64>> {
    let live_until = store.old_keys_live_until()?;
    if let Some(l) = live_until {
        store.forget_reseals_until(key, l)?;
    }
    Ok(live_until)
}

/// Records made at or before this (ms) don't count: a node on another key may have written after.
fn counts_after(live_until: Option<i64>) -> i64 {
    live_until.unwrap_or(-1)
}

impl Store {
    /// The catalog's reseal under the current key at `now` (the database's clock), and until when
    /// a node on another key may still be live (and sealing).
    pub fn catalog_resealed(&self, now: i64) -> anyhow::Result<(Status, Option<i64>)> {
        let keys = Keys::of(self);
        Ok(self.db().read(|c| Ok::<_, code_sql::Error>((keys.sweep().status_at(c, now)?, keys.sweep().old_keys_live_until(c)?)))?)
    }

    /// Drops the records under key `key` made at or before `until` (the newest heartbeat of a
    /// node on another key, plus the window): they never count, and so they don't count again
    /// once that heartbeat is a day old and deleted.
    pub(crate) fn forget_reseals_until(&self, key: &str, until: i64) -> anyhow::Result<usize> {
        Ok(self.db().write(|x| x.execute("DELETE FROM search_reseal_clusters WHERE key = ?1 AND at <= ?2", code_sql::params![key, until]))?)
    }

    /// Until when a node on another key may still be live: the newest such heartbeat plus the window.
    pub(crate) fn old_keys_live_until(&self) -> anyhow::Result<Option<i64>> {
        let keys = Keys::of(self);
        Ok(self.db().read(|c| keys.sweep().old_keys_live_until(c))?)
    }

    /// Tests: every node's reseal heartbeat as if it stopped a window ago.
    #[doc(hidden)]
    pub fn backdate_reseal_heartbeats(&self) -> anyhow::Result<()> {
        let now = self.db().now_ms()?;
        Ok(self.db().write(|c| roll_keyring::reseal::backdate_heartbeats(c, TABLE, PREFIX, now))?)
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

    /// Whether cluster `cluster_id` has a record under key `key` that counts (made after `after`).
    fn has_reseal(&self, cluster_id: &str, key: &str, after: i64) -> anyhow::Result<bool> {
        let n: i64 = self.db().read(|x| x.query_row("SELECT COUNT(*) FROM search_reseal_clusters WHERE cluster_id = ?1 AND key = ?2 AND at > ?3", code_sql::params![cluster_id, key, after], |r| r.get(0)))?;
        Ok(n > 0)
    }

    /// Under key `key`, of records made after `after`: live clusters with none, deleted ones kept
    /// for restoring with none, live ones backing off after a failure, and what the loads that
    /// made them resealed and couldn't open.
    pub(crate) fn reseal_counts(&self, key: &str, after: i64) -> anyhow::Result<Counts> {
        let none = "NOT EXISTS (SELECT 1 FROM search_reseal_clusters r WHERE r.cluster_id = c.id AND r.key = ?1 AND r.at > ?2)";
        let sql = format!(
            "SELECT (SELECT COUNT(*) FROM search_clusters c WHERE deleting = 0 AND deleted_at IS NULL AND {none}), \
             (SELECT COUNT(*) FROM search_clusters c WHERE deleting = 0 AND deleted_at IS NOT NULL AND {none}), \
             (SELECT COUNT(*) FROM search_clusters c JOIN search_reseal_failures f ON f.cluster_id = c.id AND f.key = ?1 WHERE deleting = 0 AND deleted_at IS NULL AND {none}), \
             (SELECT COALESCE(SUM(r.resealed), 0) FROM search_reseal_clusters r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.key = ?1 AND r.at > ?2), \
             (SELECT COALESCE(SUM(r.unopened), 0) FROM search_reseal_clusters r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.key = ?1 AND r.at > ?2)"
        );
        Ok(self.db().read(|x| {
            x.query_row(&sql, code_sql::params![key, after], |r| Ok(Counts { pending: r.get(0)?, deleted_pending: r.get(1)?, failing: r.get(2)?, resealed: r.get(3)?, unopened: r.get(4)? }))
        })?)
    }
}

impl Control {
    /// The reseal under the current deployment key, as `GET /v1/search` shows the operator:
    /// `{key, resealed: "all" | count, unopened, finished_at, clusters: {pending, deleted_pending,
    /// failing}, waiting_until?}`, about the key in `key` (`waiting_until`: while a node on another
    /// key may still be live, when it stops being so if it beats no more). `"all"` once the catalog's pass is done by roll-keyring's
    /// rule (it began after every node on another key stopped being live) and every cluster has a
    /// record made after that too, with every value opened. Whether the previous key can go is
    /// docs/secrets.md's ("Key rotation"), not this answer's alone.
    pub fn resealed(&self) -> anyhow::Result<Value> {
        let now = self.db_now()?;
        let (catalog, live_until) = self.store.catalog_resealed(now)?;
        let rotating = self.cfg.sealer.as_ref().is_some_and(|s| s.rotating());
        let mut n = match &self.cfg.sealer {
            Some(s) => self.store.reseal_counts(&s.key_id(), counts_after(live_until))?,
            None => Counts { pending: 0, deleted_pending: 0, failing: 0, resealed: 0, unopened: 0 },
        };
        if !rotating {
            (n.pending, n.deleted_pending, n.failing) = (0, 0, 0);
        }
        let all = catalog.all && n.pending == 0 && n.deleted_pending == 0 && n.unopened == 0;
        let count = if all { json!("all") } else { json!(catalog.resealed as i64 + n.resealed) };
        let mut out = json!({
            "key": catalog.key,
            "resealed": count,
            "unopened": catalog.unopened as i64 + n.unopened,
            "finished_at": catalog.finished_at,
            "clusters": { "pending": n.pending, "deleted_pending": n.deleted_pending, "failing": n.failing },
        });
        // A node on another key may still be live: the passes wait for it (`pending` stands still).
        if let Some(l) = live_until.filter(|l| rotating && now <= *l) {
            out["waiting_until"] = json!(l);
        }
        Ok(out)
    }

    /// Reseals loaded cluster `cluster`'s state under the current key and records it, on a node
    /// that's rotating. Run by every load once its instance is published (the node holding its
    /// lease: [`Control::reconcile`]), by the pass for a loaded cluster with no record that counts,
    /// and by the pass's own wakes before they put the cluster back to sleep. One at a time per
    /// cluster: whoever comes second finds the state resealed and writes nothing.
    ///
    /// The cluster serves meanwhile. Its state changes only in state updates, one at a time, and
    /// the reseal is one of them over the state as it is then: a value sealed before it is
    /// replaced there, and a new one sealed after is the current key's already. A value an update
    /// kept (read before the reseal, saved after it) is sealed again by that update: on a
    /// rotating node every state update reseals what it changed (`search_es::seal::reseal_changed`),
    /// so nothing under the previous key comes back once the reseal ran. The record is written
    /// only after that update, and only for the instance that is the loaded one, so a cluster
    /// whose reseal hasn't run (or failed) never counts as done.
    pub(crate) async fn reseal_loaded(&self, cluster: &Arc<Cluster>) {
        if !cluster.config.sealer.as_ref().is_some_and(|s| s.rotating()) {
            return;
        }
        let id = crate::meter::id_of(cluster);
        let turn = self.reseals.lock().entry(id.to_string()).or_default().clone();
        let held = turn.lock().await;
        self.reseal_in_turn(cluster).await;
        drop(held);
        // The map's and this one: nobody waits for the turn.
        let mut turns = self.reseals.lock();
        if turns.get(id).is_some_and(|t| Arc::strong_count(t) == 2) {
            turns.remove(id);
        }
    }

    /// Tests: holds cluster `id`'s reseal turn, so its reseal waits until the guard is dropped.
    #[doc(hidden)]
    pub async fn hold_reseal(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = self.reseals.lock().entry(id.to_string()).or_default().clone();
        turn.lock_owned().await
    }

    /// [`Control::reseal_loaded`], holding the cluster's turn.
    async fn reseal_in_turn(&self, cluster: &Arc<Cluster>) {
        let id = crate::meter::id_of(cluster);
        let Some(key) = cluster.config.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id()) else { return };
        if self.wakes.is_deleting(&cluster.name) {
            return;
        }
        // Whether this instance is still the loaded one: it waited for its turn, and the reseal
        // runs while the cluster serves, so it may have been unloaded meanwhile.
        let loaded = || self.node.get_loaded(&cluster.name).is_some_and(|l| Arc::ptr_eq(&l.cluster, cluster));
        match Box::pin(search_es::seal::reseal_cluster(cluster)).await {
            // A look that found nothing to change saves nothing, so it succeeds on an instance
            // unloaded meanwhile too: that says nothing about the cluster as it is now.
            Ok(_) if !loaded() => {}
            Ok(r) => {
                if r.resealed > 0 || r.unopened > 0 {
                    tracing::info!(cluster = cluster.name, resealed = r.resealed, unopened = r.unopened, "resealed the cluster's secrets under the current deployment key");
                }
                // A load that found nothing to do and a record that counts writes nothing.
                let after = self.store.old_keys_live_until().map(counts_after);
                let kept = r == Resealed::default() && after.and_then(|a| self.store.has_reseal(id, &key, a)).unwrap_or(false);
                if !kept && let Err(e) = self.store.note_resealed(id, &key, &r) {
                    tracing::warn!(cluster = cluster.name, error = %e, "recording a search cluster's reseal failed");
                }
            }
            // Unloaded under the reseal: no failure of the cluster's, and its next load, or the
            // pass, does it.
            Err(_) if !loaded() => {}
            Err(e) => {
                tracing::warn!(cluster = cluster.name, error = %e.reason(), "resealing a search cluster's secrets failed: tried again later");
                if let Err(e) = self.store.note_reseal_failed(id, &key) {
                    tracing::warn!(cluster = cluster.name, error = %e, "recording a search cluster's failed reseal failed");
                }
            }
        }
    }

    /// The reseal, every [`EVERY`] while this node is rotating: catalog pages, then the clusters
    /// no load has resealed that are this node's to. (Its heartbeat runs on every node:
    /// [`start_heartbeat`].)
    pub(crate) fn start_reseal(&self) {
        use roll_keyring::Resealer as _;
        let Some(me) = self.me.get().cloned() else { return };
        if !Keys::of(&self.store).rotating() && !self.cfg.sealer.as_ref().is_some_and(|s| s.rotating()) {
            return;
        }
        tokio::spawn(async move {
            let mut after = String::new();
            loop {
                tokio::time::sleep(EVERY).await;
                let Some(c) = me.upgrade() else { return };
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

    /// One pass over the clusters with no record under the current key that counts, from the one
    /// after `after` (moved on as it goes; back to the start once the catalog has no more). Nothing
    /// while a node on another key may be live: what it seals would need doing again.
    pub async fn reseal_sleeping(&self, after: &mut String) -> anyhow::Result<()> {
        let Some(key) = self.cfg.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id()) else { return Ok(()) };
        let (now, live_until) = (self.db_now()?, forget_superseded(&self.store, &key)?);
        if live_until.is_some_and(|l| now <= l) {
            return Ok(());
        }
        let page = self.store.reseal_pending(&key, after, CLUSTERS_PER_PAGE, now, counts_after(live_until)).await?;
        let full = page.len() as i64 == CLUSTERS_PER_PAGE;
        // `left`: a cluster of this node's stays for a later pass, which goes on from the first.
        let (mut woke, mut left) = (0, false);
        for c in &page {
            if let Some(l) = self.node.get_loaded(&c.name) {
                let cluster = l.cluster.clone();
                drop(l);
                self.reseal_loaded(&cluster).await;
            } else if !self.wakes.is_deleting(&c.name) && self.wakes_here(&c.name) {
                // Out of wakes for this pass, or no room for this one without unloading a cluster
                // in use: the loaded ones further on are still done, and so are the sleeping ones
                // there's room for while wakes last.
                if woke == self.cfg.reseal_wakes_per_minute || !self.wake_fits(c) {
                    left = true;
                    continue;
                }
                woke += 1;
                self.reseal_wake(c.clone(), &key).await;
            }
            if !left {
                after.clone_from(&c.id);
            }
        }
        match (left, page.last()) {
            // The catalog's end: from the start again.
            (false, _) if !full => after.clear(),
            // Room for none of this node's here (out of wakes, it would have woken one): the
            // clusters after these get their turn, or the first ones again at the catalog's end.
            (true, Some(last)) if woke == 0 && full => after.clone_from(&last.id),
            (true, _) if woke == 0 => after.clear(),
            _ => {}
        }
        Ok(())
    }

    /// Whether the node has room to wake sleeping cluster `c` without unloading another
    /// (`search_server::Node::wake_fits`), for what [`Control::wake_room`] says it holds loaded.
    fn wake_fits(&self, c: &crate::store::SearchCluster) -> bool {
        // No room for any wake: nothing to look up.
        self.node.wake_fits(0) && self.node.wake_fits(self.wake_room(c))
    }

    /// What sleeping cluster `c` holds once loaded, as the node's memory budget counts it (its
    /// shards' heap): the size the meter last measured it at while loaded, less what the meter
    /// adds for the cluster itself ([`crate::meter::LOADED_BASE_BYTES`]). Never measured (never
    /// loaded but by roll's own unbilled loads: a branch nobody opened), the bytes it stores, as
    /// the meter takes a cluster it can't see.
    pub(crate) fn wake_room(&self, c: &crate::store::SearchCluster) -> u64 {
        let measured = self.store.last_loaded_bytes(&c.id).unwrap_or_else(|e| {
            tracing::warn!(cluster = c.name, error = %e, "reading a search cluster's last measured size failed");
            None
        });
        let bytes = match measured {
            Some(loaded) => loaded.saturating_sub(crate::meter::LOADED_BASE_BYTES),
            None => c.stored_bytes,
        };
        u64::try_from(bytes).unwrap_or(0)
    }

    /// Wakes sleeping cluster `c` and reseals it ([`Control::reseal_loaded`]: here, before it's
    /// put back to sleep, whether or not its load's own reseal got there first).
    /// Unbilled ([`crate::meter::Meter::exempt_load`]; a capped one too, as managing it is) and put
    /// back to sleep, unless something keeps it (a request, a task, a job, a sync, a follower):
    /// then it's billed from now and sleeps when idle. One at its spend cap runs no job while it's
    /// up (the node holds a capped cluster's scheduler), and anything else of its own that keeps
    /// it is ended by unloading it, as its cap's pass does: only a request in flight keeps it. An
    /// always-on cluster under no cap stays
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
        if let Ok(l) = &opened {
            self.reseal_loaded(&l.cluster).await;
        }
        match opened {
            Ok(_) if always_on => {}
            Ok(l) => {
                let mut asleep = self.node.unload_if_unused(&l).await;
                // At its cap (as the instance has it now: the cap may have lifted while it was
                // up), what came up with it that isn't the scheduler's (a follower's reads, a
                // restore going on) ends as the cap's own pass ends it: this instance unloads.
                if !asleep && l.spec().spend_capped.is_some() {
                    asleep = self.node.unload_instance(&l).await;
                }
                drop(l);
                if !asleep {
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
    /// A cluster record made before an old-key node's last heartbeat never counts, also once that
    /// heartbeat is a day old and pruned: the pass (and a node's start) drops such records while
    /// the heartbeat still says so.
    #[tokio::test]
    async fn a_record_from_before_an_old_key_node_s_last_word_never_counts_again() {
        const DAY: i64 = 86_400_000;
        let s = crate::store::Store::memory().unwrap();
        let key = super::Keys::of(&s).sealer.key_id();
        s.insert(&crate::store::tests::cluster("srch_p", "probe"), crate::store::Caps::NONE).await.unwrap();
        let now = s.db().now_ms().unwrap();
        s.db()
            .write(|x| {
                // Recorded two days ago by a node on the current key, then a node on the old key
                // was live a minute after (it could load the cluster and seal into it), and stopped.
                x.execute("INSERT INTO search_reseal_clusters (cluster_id, key, resealed, unopened, at) VALUES ('srch_p', ?1, 0, 0, ?2)", code_sql::params![key, now - 2 * DAY])?;
                let beat = format!("{{\"key\":\"an-old-key\",\"at\":{}}}", now - 2 * DAY + 60_000);
                x.execute("INSERT INTO search_reseal (key, value) VALUES ('search:reseal:node:old', ?1)", code_sql::params![beat])
            })
            .unwrap();
        let pending = |s: &crate::store::Store| s.reseal_counts(&key, super::counts_after(s.old_keys_live_until().unwrap())).unwrap().pending;
        assert_eq!(pending(&s), 1);
        // A node starts: it drops what the old heartbeat superseded, then its own first heartbeat
        // prunes the day-old one.
        super::forget_superseded(&s, &key).unwrap();
        let _beat = super::start_heartbeat(&s);
        assert_eq!(s.old_keys_live_until().unwrap(), None, "the old heartbeat is gone");
        assert_eq!(pending(&s), 1, "the record from before the old-key node's last word still doesn't count");
    }
}
