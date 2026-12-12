//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation";
//! docs/search/architecture.md, "Key rotation"): every value roll search keeps sealed that opens
//! only with a key other than the current one (the rotation's previous key, or a single node's
//! former key file) is opened and sealed again with the current one (when
//! `ROLL_SECRET_KEY_PREVIOUS` can go is docs/secrets.md's to say). Search keeps sealed values in two places, and each gets the
//! pass that fits it:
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
//!   ([`Control::reseal_loaded`]). A sleeping cluster's state can't be rewritten without loading
//!   it (its saved state is written only by its owner), so each node walks the catalog's clusters
//!   no load has recorded, by id ([`Store::reseal_pending`]), and wakes the ones placed on it, a
//!   few a minute ([`WAKES_PER_PASS`]), putting each to sleep again once resealed. A cluster
//!   loaded or placed elsewhere is that node's to do.
//!
//! Only a node that seals with the rotation's new key reseals (`Sealer::rotating`: an older key
//! opens, no next key is set). During a rolling restart, nodes not yet restarted still seal with
//! the old key, so a cluster resealed before then may hold their writes: every rotating node, as it
//! starts, forgets the records made before it started ([`Store::forget_reseals_before`]), and the
//! clusters are resealed again (roll-keyring's catalog pass resets the same way). A value no key opens is counted as unopened, never an error that
//! stops a pass. Deleted clusters kept for restoring aren't loaded: they stay pending until
//! they're restored (and loaded) or purged.

use crate::control::Control;
use crate::store::Store;
use roll_keyring::Reseal;
use roll_keyring::reseal::{Column, Status, Sweep};
use search_es::Cluster;
use search_es::seal::Sealer;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// How often each node takes its turn: catalog pages, then sleeping clusters.
const EVERY: Duration = Duration::from_secs(60);
/// Catalog pages a pass takes.
const PAGES_PER_PASS: usize = 8;
/// Sleeping clusters a pass wakes on one node, one after the other.
pub const WAKES_PER_PASS: usize = 6;
/// Clusters a pass reads from the catalog at once.
const CLUSTERS_PER_PAGE: i64 = 250;

/// How a catalog column's value is sealed.
#[derive(Clone, Copy)]
pub(crate) enum Which {
    /// The whole value, for the column's associated data.
    Value,
    /// An alert rule's targets (JSON): each webhook's `secret`, for the rule and its place.
    AlertTargets,
}

const COLUMNS: &[Column<Which>] = &[
    Column::new("search_clusters", &["id"], "password", Which::Value, |v| crate::store::password_kind(&v[0])),
    Column::new("search_remotes", &["cluster_id", "alias"], "credentials", Which::Value, |v| crate::remotes::kind(&v[0], &v[1], &v[2])).more(&["target_id"]),
    Column::new("search_export_targets", &["cluster_id", "name"], "headers", Which::Value, |v| crate::exports::sealed_kind(&v[0], &v[1])),
    Column::new("search_alert_rules", &["id"], "targets", Which::AlertTargets, |v| v[0].clone()),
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
            Which::AlertTargets => {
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
                match (changed, unopened) {
                    (true, _) => Reseal::New(Value::Array(targets).to_string()),
                    (false, true) => Reseal::Unopened,
                    (false, false) => Reseal::Current,
                }
            }
        }
    }
}

impl Store {
    /// The catalog's reseal under the current key.
    pub fn catalog_resealed(&self) -> anyhow::Result<Status> {
        let keys = Keys::of(self);
        Ok(self.db().read(|c| keys.sweep().status(c))?)
    }

    /// One page of the catalog's reseal: `false` once a pass under the current key is finished
    /// (or none is needed). Every node may call it; each page is one write.
    pub fn reseal_page(&self) -> anyhow::Result<bool> {
        use roll_keyring::Resealer as _;
        let keys = Keys::of(self);
        if !keys.rotating() {
            return Ok(false);
        }
        let now = crate::meter::now_ms();
        Ok(self.db().write(|c| keys.sweep().page(c, now))?)
    }

    /// Records that cluster `cluster_id`'s state was resealed under key `key` (`r`: what that load
    /// did).
    pub(crate) fn note_resealed(&self, cluster_id: &str, key: &str, r: &search_es::seal::Resealed) -> anyhow::Result<()> {
        let (resealed, unopened, at) = (r.resealed as i64, r.unopened as i64, crate::meter::now_ms());
        self.db().write(|x| {
            x.execute(
                "INSERT INTO search_reseal_clusters (cluster_id, key, resealed, unopened, at) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (cluster_id, key) DO UPDATE SET resealed = search_reseal_clusters.resealed + excluded.resealed, unopened = excluded.unopened, at = excluded.at",
                code_sql::params![cluster_id, key, resealed, unopened, at],
            )
        })?;
        Ok(())
    }

    /// Forgets the records under key `key` made before `before` (ms): a node starting now may
    /// have sealed with an older key since.
    pub(crate) fn forget_reseals_before(&self, key: &str, before: i64) -> anyhow::Result<usize> {
        Ok(self.db().write(|x| x.execute("DELETE FROM search_reseal_clusters WHERE key = ?1 AND at < ?2", code_sql::params![key, before]))?)
    }

    /// Under key `key`: live clusters no load has resealed, deleted ones kept for restoring that
    /// none had, and what the loads that did resealed and couldn't open.
    pub(crate) fn reseal_counts(&self, key: &str) -> anyhow::Result<(i64, i64, i64, i64)> {
        let none = "NOT EXISTS (SELECT 1 FROM search_reseal_clusters r WHERE r.cluster_id = c.id AND r.key = ?1)";
        let sql = format!(
            "SELECT (SELECT COUNT(*) FROM search_clusters c WHERE deleting = 0 AND deleted_at IS NULL AND {none}), \
             (SELECT COUNT(*) FROM search_clusters c WHERE deleting = 0 AND deleted_at IS NOT NULL AND {none}), \
             (SELECT COALESCE(SUM(r.resealed), 0) FROM search_reseal_clusters r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.key = ?1), \
             (SELECT COALESCE(SUM(r.unopened), 0) FROM search_reseal_clusters r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.key = ?1)"
        );
        Ok(self.db().read(|x| x.query_row(&sql, code_sql::params![key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?)
    }
}

impl Control {
    /// The reseal under the current deployment key, as `GET /v1/search` shows the operator:
    /// `{key, resealed: "all" | count, unopened, finished_at, clusters: {pending, deleted_pending}}`.
    /// `all` once a pass over the catalog and over every cluster's state (deleted ones kept for
    /// restoring too) finished with every value opened, since this node started. Whether the
    /// previous key can go is docs/secrets.md's ("Key rotation"), not this answer's alone.
    pub fn resealed(&self) -> anyhow::Result<Value> {
        let catalog = self.store.catalog_resealed()?;
        let rotating = self.cfg.sealer.as_ref().is_some_and(|s| s.rotating());
        let (pending, deleted, resealed, unopened) = match &self.cfg.sealer {
            Some(s) => self.store.reseal_counts(&s.key_id())?,
            None => (0, 0, 0, 0),
        };
        let (pending, deleted) = if rotating { (pending, deleted) } else { (0, 0) };
        let all = catalog.all && pending == 0 && deleted == 0 && unopened == 0;
        let count = if all { json!("all") } else { json!(catalog.resealed as i64 + resealed) };
        Ok(json!({
            "key": catalog.key,
            "resealed": count,
            "unopened": catalog.unopened as i64 + unopened,
            "finished_at": catalog.finished_at,
            "clusters": { "pending": pending, "deleted_pending": deleted },
        }))
    }

    /// Reseals loaded cluster `cluster`'s state under the current key and records it, on a node
    /// that's rotating. Run by every load (the node loading it holds its lease).
    pub(crate) async fn reseal_loaded(&self, cluster: &Arc<Cluster>) {
        let Some(key) = cluster.config.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id()) else { return };
        if self.wakes.is_deleting(&cluster.name) {
            return;
        }
        match Box::pin(search_es::seal::reseal_cluster(cluster)).await {
            Ok(r) => {
                if r.resealed > 0 || r.unopened > 0 {
                    tracing::info!(cluster = cluster.name, resealed = r.resealed, unopened = r.unopened, "resealed the cluster's secrets under the current deployment key");
                }
                if let Err(e) = self.store.note_resealed(crate::meter::id_of(cluster), &key, &r) {
                    tracing::warn!(cluster = cluster.name, error = %e, "recording a search cluster's reseal failed");
                }
            }
            Err(e) => tracing::warn!(cluster = cluster.name, error = %e.reason(), "resealing a search cluster's secrets failed: tried again as it loads next"),
        }
    }

    /// The reseal, every [`EVERY`] on every node while it's rotating: catalog pages, then the
    /// clusters no load has resealed that are this node's to (loaded here, or sleeping and placed
    /// here: woken, resealed by the load, and put back to sleep), [`WAKES_PER_PASS`] wakes a pass.
    pub(crate) fn start_reseal(&self) {
        use roll_keyring::Resealer as _;
        let Some(me) = self.me.get().cloned() else { return };
        let clusters = self.cfg.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id());
        if !Keys::of(&self.store).rotating() && clusters.is_none() {
            return;
        }
        if let Some(key) = clusters {
            match self.store.forget_reseals_before(&key, crate::meter::now_ms()) {
                Ok(0) => {}
                Ok(n) => tracing::info!(clusters = n, "search clusters resealed before this node started are resealed again"),
                Err(e) => tracing::warn!(error = %e, "forgetting search clusters' earlier reseals failed"),
            }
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

    /// One pass over the clusters no load has resealed under the current key, from the one after
    /// `after` (moved on as it goes; back to the start once the catalog has no more).
    pub async fn reseal_sleeping(&self, after: &mut String) -> anyhow::Result<()> {
        let Some(key) = self.cfg.sealer.as_ref().filter(|s| s.rotating()).map(|s| s.key_id()) else { return Ok(()) };
        let page = self.store.reseal_pending(&key, after, CLUSTERS_PER_PAGE).await?;
        let full = page.len() as i64 == CLUSTERS_PER_PAGE;
        let mut woke = 0;
        for c in &page {
            if let Some(l) = self.node.get_loaded(&c.name) {
                self.reseal_loaded(&l.cluster).await;
            } else if !self.wakes.is_deleting(&c.name) && self.wakes_here(&c.name) {
                if woke == WAKES_PER_PASS {
                    return Ok(());
                }
                woke += 1;
                // The load reseals it ([`Control::reseal_loaded`]); asleep again unless a request
                // came in meanwhile, or it's always on.
                match self.node.open(crate::control::spec_for(c)).await {
                    Ok(_) if c.idle_timeout_s > 0 => {
                        self.node.unload(&c.name).await;
                    }
                    Ok(_) => {}
                    Err(e) => tracing::info!(cluster = c.name, error = %e, "waking a search cluster to reseal its secrets failed"),
                }
            }
            after.clone_from(&c.id);
        }
        if !full {
            after.clear();
        }
        Ok(())
    }
}
