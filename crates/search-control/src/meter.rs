//! Metering: how long each cluster is loaded, how big it is while loaded, how many requests it
//! serves, and how much it stores.
//!
//! The node tells the meter when a cluster loads and unloads ([`MeterHooks`], the node's
//! `LifecycleHooks`), so loaded time is exact: every tick (60 s in rolld) accounts the whole
//! seconds since the last one for each loaded cluster, and an unload accounts the remainder
//! (rounded up: a cluster woken for 200 ms is billed one second). Nothing runs per cluster while
//! it sleeps: storage accrues from the change log in `search_storage` (see [`crate::store`]).
//!
//! Requests are the node's own count of requests admitted to each cluster
//! (`search_server::Node::take_request_counts`, console requests included), handed to
//! [`Meter::count_requests`] by every metering pass; each request is billed once, also when its
//! cluster unloaded in between.
//!
//! Requests are billed by the CPU time they took too (and a small flat part each,
//! `crate::pricing`): the node charges each request's thread CPU time, on every thread it ran on,
//! to its cluster (`search_server::Node::take_request_cpu`, `search_index::cpu`), and every pass
//! hands it to [`Meter::count_request_cpu`], recorded like inference below.
//!
//! Inference is billed by the CPU time it took: the node's embedding pool measures each job's
//! thread CPU time (`search_server::embed`), and every metering pass hands each cluster's to
//! [`Meter::count_inference`], recorded with the interval's requests (milliseconds, rounded up
//! per pass so no cluster's work is lost to rounding).
//!
//! Provider tokens of completions and chat answers (`search_server::Node::take_tokens`) are
//! recorded the same way ([`Meter::count_tokens`]), input and output apart. They're metered, not
//! priced: the provider bills them, and owners see them beside chat's limits.
//!
//! Request metrics, slow log entries and search analytics (`search_server::Node::take_observations`)
//! go to the catalog's rings with the same pass ([`Meter::observe`]): nothing per cluster runs for them
//! either, and a cluster's history stays in the catalog wherever it loads next.
//!
//! Everything here is keyed by the cluster's catalog id ([`id_of`]), never its name: a deleted
//! cluster's name may be taken again before the next pass, and the new cluster must not be billed
//! for, or shown, what the old one did.
//!
//! The resident size of a loaded cluster is measured from its engine ([`resident_bytes`]): the
//! heap its shards hold (segments still in memory, segment readers' heap and caches, indexing
//! buffers, the version map) plus [`LOADED_BASE_BYTES`] for the cluster itself (state, analysis
//! chains, scripts). It is measured every tick and once more as the cluster unloads, and each
//! interval is billed at the larger of the two measurements around it, so a cluster that grew
//! and shrank between ticks is billed for its size at either end, never less. Segments on local
//! disk are a cache and not counted (they are billed as storage).

use crate::store::{Store, UsageSample};
use async_trait::async_trait;
use parking_lot::Mutex;
use search_es::Cluster;
use search_server::LifecycleHooks;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

/// Memory a loaded cluster holds besides its segments.
pub const LOADED_BASE_BYTES: i64 = 16 << 20;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Engine figures of a loaded cluster, summed over its open shards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineFigures {
    /// Live Lucene documents, nested ones included: what `_stats` and `_cat/indices` report as
    /// `docs.count` (the root-document figure is `_count`'s), and what the commit points count
    /// while the cluster sleeps.
    pub docs: u64,
    pub deleted_docs: u64,
    /// Bytes of the shards' segments, in memory or on disk.
    pub segment_bytes: u64,
    /// Heap the shards hold (see the module docs).
    pub heap_bytes: u64,
    /// Indices of the cluster's state whose engine is open (an index's shards open on its first
    /// use after a wake).
    pub open_indices: usize,
    /// Indices in the cluster's state.
    pub indices: usize,
    /// Hidden indices (named with a leading `.`: security, tasks, async results) whose engine
    /// isn't open.
    pub closed_hidden: usize,
}

impl EngineFigures {
    /// Whether every index is open, so the figures cover the whole cluster.
    pub fn complete(&self) -> bool {
        self.open_indices == self.indices
    }

    /// Whether the figures cover every index a person made, so its live document count can be
    /// shown: a hidden index (making an API key creates `.security`) holds roll's and
    /// Elasticsearch's own records, and one not open yet would otherwise hide the live count
    /// behind the last metered sample.
    pub fn complete_for_display(&self) -> bool {
        self.open_indices + self.closed_hidden == self.indices
    }
}

/// Per-index engine figures of an open index (`None` when its shards aren't open).
pub fn index_figures(cluster: &Cluster, uuid: &str) -> Option<EngineFigures> {
    let ie = cluster.engine.loaded(uuid)?;
    let mut f = EngineFigures { open_indices: 1, indices: 1, ..Default::default() };
    // Shard statistics only: no search runs, so reading them is cheap and grows no cache.
    for s in &ie.shards {
        let st = s.shard.stats();
        f.docs += st.num_docs;
        f.deleted_docs += st.deleted_docs;
        f.segment_bytes += st.segment_bytes;
        f.heap_bytes += shard_heap(&st);
    }
    Some(f)
}

/// Figures of every open index of a loaded cluster.
pub fn engine_figures(cluster: &Cluster) -> EngineFigures {
    let st = cluster.state();
    let mut total = EngineFigures { indices: st.metadata.indices.len(), ..Default::default() };
    for idx in st.metadata.indices.values() {
        if let Some(f) = index_figures(cluster, &idx.uuid) {
            total.docs += f.docs;
            total.deleted_docs += f.deleted_docs;
            total.segment_bytes += f.segment_bytes;
            total.heap_bytes += f.heap_bytes;
            total.open_indices += 1;
        } else if idx.name.starts_with('.') {
            total.closed_hidden += 1;
        }
    }
    total
}

/// What a loaded cluster holds in memory now. Reads only shard statistics: it runs no search,
/// so measuring never grows the caches it measures.
pub fn resident_bytes(cluster: &Cluster) -> i64 {
    let st = cluster.state();
    let mut heap = 0u64;
    for idx in st.metadata.indices.values() {
        if let Some(ie) = cluster.engine.loaded(&idx.uuid) {
            heap += ie.shards.iter().map(|s| shard_heap(&s.shard.stats())).sum::<u64>();
        }
    }
    LOADED_BASE_BYTES.saturating_add(i64::try_from(heap).unwrap_or(i64::MAX))
}

fn shard_heap(st: &search_index::ShardStats) -> u64 {
    st.segment_memory_bytes + st.segment_heap_bytes + st.buffer_bytes + st.version_map_bytes
}

/// The catalog id the meter keys a cluster by (`search_server::Loaded::id`: its name only on a
/// node without a catalog).
pub fn id_of(cluster: &Cluster) -> &str {
    cluster.config.catalog_id.as_deref().unwrap_or(&cluster.name)
}

/// A loaded cluster as the meter tracks it.
struct Resident {
    /// The time up to which its loaded time is accounted (ms).
    since: i64,
    /// The cluster, to measure (gone once the node dropped it).
    cluster: Option<Weak<Cluster>>,
    /// The size measured at `since` (`None`: not measured yet).
    bytes: Option<i64>,
}

#[derive(Default)]
struct State {
    /// Loaded clusters by catalog id.
    loaded: HashMap<String, Resident>,
    /// What was counted since the last sample, by catalog id.
    counted: HashMap<String, Counted>,
    /// Clusters whose figures (indices, docs, stored bytes) should be refreshed.
    dirty: HashSet<String>,
    /// Index counts seen when clusters unloaded, for the next refresh.
    indices: HashMap<String, i64>,
    /// Loads roll makes for its own work (the reseal after a key rotation, [`Meter::exempt_load`]),
    /// by catalog id: unbilled until their cluster does work of its own.
    exempt: HashMap<String, Exempt>,
}

/// A load [`Meter::exempt_load`] asked for.
enum Exempt {
    /// Asked for; the load hasn't happened.
    Asked,
    /// Loaded, and nothing counted for it yet: no loaded time accrues.
    Loaded(Option<Weak<Cluster>>),
}

impl State {
    /// A cluster roll loaded for itself did work of its own: billed as loaded from `since` (ms) on.
    /// Work counted at a metering pass (requests, CPU, tokens) is billed from that pass, so a
    /// request that joined roll's load goes unbilled for at most one metering interval.
    fn bill_exempt(&mut self, cluster: &str, since: i64) {
        if !matches!(self.exempt.get(cluster), Some(Exempt::Loaded(_))) {
            return;
        }
        let Some(Exempt::Loaded(instance)) = self.exempt.remove(cluster) else { return };
        self.loaded.entry(cluster.to_string()).or_insert(Resident { since, cluster: instance, bytes: None });
        self.dirty.insert(cluster.to_string());
    }
}

/// What a cluster did in an interval, besides being loaded.
#[derive(Clone, Copy, Debug, Default)]
struct Counted {
    requests: i64,
    /// CPU time the node's embedding pool spent on its inputs.
    inference: std::time::Duration,
    /// CPU time its requests took on the node.
    request_cpu: std::time::Duration,
    input_tokens: i64,
    output_tokens: i64,
}

impl Counted {
    fn is_empty(&self) -> bool {
        self.requests == 0 && self.inference.is_zero() && self.request_cpu.is_zero() && self.input_tokens == 0 && self.output_tokens == 0
    }
}

pub struct Meter {
    store: Arc<Store>,
    state: Mutex<State>,
}

impl Meter {
    pub fn new(store: Arc<Store>) -> Arc<Meter> {
        Arc::new(Meter { store, state: Mutex::new(State::default()) })
    }

    pub fn count_request(&self, cluster: &str) {
        self.count_requests(cluster, 1);
    }

    pub fn count_requests(&self, cluster: &str, n: i64) {
        let mut st = self.state.lock();
        st.bill_exempt(cluster, now_ms());
        let c = st.counted.entry(cluster.to_string()).or_default();
        c.requests = c.requests.saturating_add(n);
    }

    /// CPU time the node's embedding pool spent on `cluster`'s inputs.
    pub fn count_inference(&self, cluster: &str, cpu: std::time::Duration) {
        let mut st = self.state.lock();
        st.bill_exempt(cluster, now_ms());
        st.counted.entry(cluster.to_string()).or_default().inference += cpu;
    }

    /// CPU time `cluster`'s requests took on the node.
    pub fn count_request_cpu(&self, cluster: &str, cpu: std::time::Duration) {
        let mut st = self.state.lock();
        st.bill_exempt(cluster, now_ms());
        st.counted.entry(cluster.to_string()).or_default().request_cpu += cpu;
    }

    /// Provider tokens of `cluster`'s completions and chat answers.
    pub fn count_tokens(&self, cluster: &str, input: u64, output: u64) {
        let mut st = self.state.lock();
        st.bill_exempt(cluster, now_ms());
        let c = st.counted.entry(cluster.to_string()).or_default();
        c.input_tokens = c.input_tokens.saturating_add(input.min(i64::MAX as u64) as i64);
        c.output_tokens = c.output_tokens.saturating_add(output.min(i64::MAX as u64) as i64);
    }

    /// Whether the cluster is loaded as the meter saw it (roll's own unbilled loads too).
    pub fn is_loaded(&self, cluster: &str) -> bool {
        let st = self.state.lock();
        st.loaded.contains_key(cluster) || matches!(st.exempt.get(cluster), Some(Exempt::Loaded(_)))
    }

    /// The next load of `cluster` is roll's own (the reseal after a key rotation): it accrues no
    /// loaded time, and its unload records none, until the cluster does work of its own (a request,
    /// CPU, tokens), from when it's billed as any load. Ended with [`Meter::end_exempt`].
    pub fn exempt_load(&self, cluster: &str) {
        self.state.lock().exempt.insert(cluster.to_string(), Exempt::Asked);
    }

    /// A load roll made for its own work stays up for the cluster's own (a task, a job, a sync, a
    /// follower, or always on): billed as any load from now on.
    pub fn bill_from_now(&self, cluster: &str) {
        self.bill_from(cluster, now_ms());
    }

    fn bill_from(&self, cluster: &str, at_ms: i64) {
        self.state.lock().bill_exempt(cluster, at_ms);
    }

    /// Takes back an [`Meter::exempt_load`] the load didn't use (the cluster was loaded already,
    /// or the load failed), so it never covers another load.
    pub fn end_exempt(&self, cluster: &str) {
        let mut st = self.state.lock();
        if matches!(st.exempt.get(cluster), Some(Exempt::Asked)) {
            st.exempt.remove(cluster);
        }
    }

    /// A cluster loaded at `at_ms`; `instance` lets the meter measure its resident size.
    pub fn on_loaded(&self, cluster: &str, at_ms: i64, instance: Option<&Arc<Cluster>>) {
        let mut st = self.state.lock();
        if let Some(e) = st.exempt.get_mut(cluster).filter(|e| matches!(e, Exempt::Asked)) {
            *e = Exempt::Loaded(instance.map(Arc::downgrade));
            return;
        }
        drop(st);
        let bytes = instance.map(|c| resident_bytes(c));
        let mut st = self.state.lock();
        st.loaded.entry(cluster.to_string()).or_insert(Resident { since: at_ms, cluster: instance.map(Arc::downgrade), bytes });
        st.dirty.insert(cluster.to_string());
    }

    /// Accounts the rest of a cluster's loaded time and marks it for a figures refresh.
    /// `resident` is its size measured now.
    pub async fn on_unloading(&self, cluster: &str, at_ms: i64, indices: Option<i64>, resident: Option<i64>) -> anyhow::Result<()> {
        let (r, counted) = {
            let mut st = self.state.lock();
            // Roll's own load that did nothing of the cluster's: nothing to bill.
            if matches!(st.exempt.get(cluster), Some(Exempt::Loaded(_))) {
                st.exempt.remove(cluster);
                st.dirty.insert(cluster.to_string());
                if let Some(n) = indices {
                    st.indices.insert(cluster.to_string(), n);
                }
                return Ok(());
            }
            let r = st.loaded.remove(cluster);
            st.dirty.insert(cluster.to_string());
            if let Some(n) = indices {
                st.indices.insert(cluster.to_string(), n);
            }
            (r, st.counted.remove(cluster).unwrap_or_default())
        };
        let Some(r) = r else {
            // Counted after its last interval: billed on its own.
            return self.record(cluster, at_ms, 0, counted, None).await;
        };
        let seconds = ((at_ms - r.since).max(0) + 999) / 1000;
        let recorded = self.record(cluster, at_ms, seconds, counted, larger(r.bytes, resident)).await;
        if recorded.as_ref().is_err_and(code_sql::unavailable) {
            self.put_back(cluster, at_ms, 0, counted);
        }
        recorded
    }

    /// One metering interval: accounts whole loaded seconds and the requests counted since the
    /// last one. Returns the clusters whose figures may need refreshing: every loaded one, and
    /// those that must be refreshed now (`true`: just loaded or unloaded).
    pub async fn sample(&self, at_ms: i64) -> anyhow::Result<Vec<(String, bool)>> {
        // Measure outside the lock: it walks every shard of the cluster.
        let instances: Vec<(String, Arc<Cluster>)> = {
            let st = self.state.lock();
            st.loaded.iter().filter_map(|(n, r)| Some((n.clone(), r.cluster.as_ref()?.upgrade()?))).collect()
        };
        let measured: HashMap<String, i64> = instances.iter().map(|(n, c)| (n.clone(), resident_bytes(c))).collect();
        drop(instances);
        let work: Vec<(String, i64, Counted, Option<i64>)> = {
            let mut st = self.state.lock();
            let State { loaded, counted, .. } = &mut *st;
            let mut out = Vec::new();
            for (name, r) in loaded.iter_mut() {
                let seconds = (at_ms - r.since).max(0) / 1000;
                r.since += seconds * 1000;
                let now = measured.get(name).copied();
                out.push((name.clone(), seconds, counted.remove(name).unwrap_or_default(), larger(r.bytes, now)));
                if now.is_some() {
                    r.bytes = now;
                }
            }
            // What clusters that unloaded since did (counted after their last interval).
            out.extend(counted.drain().map(|(name, c)| (name, 0, c, None)));
            out
        };
        let mut failed = None;
        for (name, seconds, counted, bytes) in &work {
            if let Err(e) = self.record(name, at_ms, *seconds, *counted, *bytes).await {
                if code_sql::unavailable(&e) {
                    self.put_back(name, at_ms, *seconds, *counted);
                }
                failed.get_or_insert(e);
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        let mut st = self.state.lock();
        let mut refresh: Vec<(String, bool)> = st.dirty.drain().map(|n| (n, true)).collect();
        for name in st.loaded.keys() {
            if !refresh.iter().any(|(n, _)| n == name) {
                refresh.push((name.clone(), false));
            }
        }
        refresh.sort();
        Ok(refresh)
    }

    /// Stores what the node observed of cluster `id` since the last pass: its minutes of
    /// request metrics, its slow log entries, search analytics and browser keys' usage. A
    /// cluster deleted meanwhile is skipped.
    pub async fn observe(&self, id: &str, o: search_server::Observed) -> anyhow::Result<()> {
        if o.is_empty() {
            return Ok(());
        }
        let Some(c) = self.store.get(id).await? else { return Ok(()) };
        self.store.record_metrics(&c.id, &o.minutes).await?;
        let entries: Vec<(i64, String)> = o.slow.iter().map(|e| (e.at_ms, e.to_json().to_string())).collect();
        self.store.record_slowlog(&c.id, &entries).await?;
        let a = &o.analytics;
        self.store.record_analytics(&c.id, &a.cleared, a.enabled.as_deref(), &a.hours).await?;
        self.store.record_experiments(&c.id, &a.experiments).await?;
        self.store.record_browser_usage(&c.id, &o.browser, crate::control::now()).await
    }

    /// The index count a cluster had when it unloaded (consumed).
    pub fn take_indices(&self, cluster: &str) -> Option<i64> {
        self.state.lock().indices.remove(cluster)
    }

    /// Clusters marked for a refresh are put back when the refresh failed.
    pub fn mark_dirty(&self, cluster: &str) {
        self.state.lock().dirty.insert(cluster.to_string());
    }

    /// An interval that couldn't be recorded is in the next one.
    fn put_back(&self, name: &str, at_ms: i64, seconds: i64, c: Counted) {
        let mut st = self.state.lock();
        // (Loaded again since, it began anew.)
        if let Some(r) = st.loaded.get_mut(name).filter(|r| r.since <= at_ms && at_ms - r.since < 1000) {
            r.since -= seconds * 1000;
        }
        if !c.is_empty() {
            let into = st.counted.entry(name.to_string()).or_default();
            into.requests = into.requests.saturating_add(c.requests);
            into.inference += c.inference;
            into.request_cpu += c.request_cpu;
            into.input_tokens = into.input_tokens.saturating_add(c.input_tokens);
            into.output_tokens = into.output_tokens.saturating_add(c.output_tokens);
        }
    }

    /// `resident`: the measured size over the interval; without a measurement (a cluster the
    /// meter can't see), its base plus stored bytes.
    async fn record(&self, id: &str, at_ms: i64, seconds: i64, counted: Counted, resident: Option<i64>) -> anyhow::Result<()> {
        if seconds == 0 && counted.is_empty() {
            return Ok(());
        }
        // Deleted meanwhile: nothing to bill.
        let Some(c) = self.store.get(id).await? else { return Ok(()) };
        let loaded_bytes = if seconds == 0 { 0 } else { resident.unwrap_or_else(|| LOADED_BASE_BYTES.saturating_add(c.stored_bytes)) };
        let sample = UsageSample {
            at: at_ms / 1000,
            seconds,
            loaded_bytes,
            requests: counted.requests,
            inference_ms: ms(counted.inference),
            request_cpu_ms: ms(counted.request_cpu),
            input_tokens: counted.input_tokens,
            output_tokens: counted.output_tokens,
        };
        self.store.record_usage(&c.id, &sample).await
    }
}

/// Milliseconds, rounded up.
fn ms(d: std::time::Duration) -> i64 {
    d.as_micros().div_ceil(1000).min(i64::MAX as u128) as i64
}

fn larger(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// The node's lifecycle hooks: feed the meter.
pub struct MeterHooks(pub Arc<Meter>);

#[async_trait]
impl LifecycleHooks for MeterHooks {
    async fn loaded(&self, cluster: &Arc<Cluster>) {
        self.0.on_loaded(id_of(cluster), now_ms(), Some(cluster));
    }

    async fn unloading(&self, cluster: &Arc<Cluster>) {
        let indices = cluster.state().metadata.indices.len() as i64;
        if let Err(e) = self.0.on_unloading(id_of(cluster), now_ms(), Some(indices), Some(resident_bytes(cluster))).await {
            tracing::warn!(cluster = cluster.name, error = %e, "search metering failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SearchCluster;

    async fn meter() -> (Arc<Meter>, Arc<Store>) {
        let store = Arc::new(Store::memory().unwrap());
        store
            .insert(
                &SearchCluster {
                    id: "srch_a".into(),
                    name: "app".into(),
                    region: "local".into(),
                    flavor: "elasticsearch".into(),
                    password: "pw".into(),
                    idle_timeout_s: 300,
                    max_in_flight: 64,
                    max_body_mb: 100,
                    destructive_requires_name: true,
                    parent_id: None,
                    parent_at: None,
                    created_at: 0,
                    password_rotated_at: None,
                    indices: 0,
                    docs: 0,
                    stored_bytes: 1000,
                    own_bytes: 1000,
                    loaded_on: None,
                    wake_at: None,
                    owner: None,
                    made_by: None,
                    restored_at: None,
                    delete_stopped: None,
                    ip_allowlist: Vec::new(),
                    cors: None,
                    browser_per_minute: None,
                    inherit_pending: false,
                    reindex_whitelist: Vec::new(),
                    protected: false,
                    project_id: None,
                    parent_now: false,
                    spend_cap_usd: None,
                    spend_capped_at: None,
                    history_s: None,
                    expires_at: None,
                    kept_bytes: 0,
                    history_from: None,
                },
                crate::store::Caps::NONE,
            )
            .await
            .unwrap();
        (Meter::new(store.clone()), store)
    }

    #[tokio::test]
    async fn loaded_time_is_exact() {
        let (m, s) = meter().await;
        m.on_loaded("srch_a", 10_000, None);
        m.count_request("srch_a");
        m.count_requests("srch_a", 2);
        assert_eq!(m.sample(70_500).await.unwrap(), vec![("srch_a".to_string(), true)]);
        // Loaded and refreshed already: listed, not forced.
        assert_eq!(m.sample(70_600).await.unwrap(), vec![("srch_a".to_string(), false)]);
        // 60 whole seconds now; the 500 ms carry over.
        let t = s.usage_since("srch_a", 0, 100).await.unwrap();
        assert_eq!((t.loaded_seconds, t.requests), (60, 3));
        // Unloading rounds the remainder up: 70.0 s → 71.7 s is 1.7 s → 2 s.
        m.on_unloading("srch_a", 71_700, Some(4), None).await.unwrap();
        let t = s.usage_since("srch_a", 0, 100).await.unwrap();
        assert_eq!(t.loaded_seconds, 62);
        assert!(!m.is_loaded("srch_a"));
        assert_eq!(m.take_indices("srch_a"), Some(4));
        // Asleep: no rows; the refresh still comes once.
        assert_eq!(m.sample(200_000).await.unwrap(), vec![("srch_a".to_string(), true)]);
        assert!(m.sample(260_000).await.unwrap().is_empty());
        assert_eq!(s.usage_since("srch_a", 0, 300).await.unwrap().loaded_seconds, 62);
        // Not measurable (no instance): base + stored bytes.
        assert_eq!(s.usage_since("srch_a", 0, 300).await.unwrap().peak_loaded_bytes, LOADED_BASE_BYTES + 1000);
    }

    /// A load roll makes for its own work (the reseal) bills nothing, unless the cluster then did
    /// work of its own: billed from then on.
    #[tokio::test]
    async fn roll_s_own_loads_bill_nothing_until_used() {
        let (m, s) = meter().await;
        m.exempt_load("srch_a");
        m.on_loaded("srch_a", 0, None);
        m.end_exempt("srch_a");
        m.sample(120_000).await.unwrap();
        m.on_unloading("srch_a", 130_000, None, None).await.unwrap();
        assert_eq!(s.usage_since("srch_a", 0, 1000).await.unwrap().loaded_seconds, 0);
        // Asked, but the cluster was loaded already: that load is billed as ever.
        m.on_loaded("srch_a", 200_000, None);
        m.exempt_load("srch_a");
        m.end_exempt("srch_a");
        m.on_unloading("srch_a", 210_000, None, None).await.unwrap();
        assert_eq!(s.usage_since("srch_a", 0, 1000).await.unwrap().loaded_seconds, 10);
        // Used while it was up: billed from the first request.
        m.exempt_load("srch_a");
        m.on_loaded("srch_a", 300_000, None);
        m.count_request("srch_a");
        assert!(m.is_loaded("srch_a"));
    }

    /// A load roll made for itself that the cluster's own work keeps up (a task, a job, a sync, a
    /// follower) is billed from when it stayed.
    #[tokio::test]
    async fn a_reseal_load_kept_for_the_cluster_s_work_is_billed() {
        let (m, s) = meter().await;
        m.exempt_load("srch_a");
        m.on_loaded("srch_a", 0, None);
        m.end_exempt("srch_a");
        m.bill_from("srch_a", 60_000);
        for t in 2..=120 {
            m.sample(t * 60_000).await.unwrap();
        }
        m.on_unloading("srch_a", 7_200_000, None, None).await.unwrap();
        assert_eq!(s.usage_since("srch_a", 0, 100_000).await.unwrap().loaded_seconds, 7_140, "from when it stayed, not the reseal's own minute");
    }

    #[tokio::test]
    async fn measured_sizes_bill_the_larger_end() {
        let (m, s) = meter().await;
        m.on_loaded("srch_a", 0, None);
        // Measured only at unload: the whole stay at that size.
        m.on_unloading("srch_a", 10_000, None, Some(5 << 20)).await.unwrap();
        let t = s.usage_since("srch_a", 0, 100).await.unwrap();
        assert_eq!((t.loaded_seconds, t.peak_loaded_bytes), (10, 5 << 20));
        assert!((t.loaded_gib_hours - 10.0 * (5 << 20) as f64 / (1u64 << 30) as f64 / 3600.0).abs() < 1e-12);
        // Request-only rows carry no size, so they don't move the peak.
        m.count_requests("srch_a", 3);
        m.sample(20_000).await.unwrap();
        let t = s.usage_since("srch_a", 0, 100).await.unwrap();
        assert_eq!((t.requests, t.peak_loaded_bytes, t.loaded_seconds), (3, 5 << 20, 10));
        assert_eq!(larger(Some(1), Some(3)), Some(3));
        assert_eq!(larger(None, Some(3)), Some(3));
        assert_eq!(larger(Some(2), None), Some(2));
        assert_eq!(larger(None, None), None);
    }

    /// Runs one REST request against a cluster.
    async fn rest(c: &Cluster, method: &str, uri: &str, body: &str) -> u16 {
        let mut r = search_es::EsRequest::new(method, uri);
        if !body.is_empty() {
            let nd = uri.contains("_bulk");
            r.headers.push(("Content-Type".into(), if nd { "application/x-ndjson" } else { "application/json" }.into()));
            r.body = bytes::Bytes::from(body.to_string());
        }
        search_es::handle(c, r).await.status
    }

    #[tokio::test]
    async fn engine_figures_and_resident_size() {
        let c = Arc::new(Cluster::in_memory("app").await);
        let empty = engine_figures(&c);
        assert_eq!(empty, EngineFigures::default());
        assert!(empty.complete());
        assert_eq!(resident_bytes(&c), LOADED_BASE_BYTES);
        assert_eq!(rest(&c, "PUT", "/a", "").await, 200);
        assert_eq!(rest(&c, "PUT", "/b", "").await, 200);
        // Created, not used yet: its shards aren't open.
        let f = engine_figures(&c);
        assert_eq!((f.indices, f.open_indices, f.complete()), (2, 0, false));
        let bulk = "{\"index\":{\"_index\":\"a\",\"_id\":\"1\"}}\n{\"t\":\"x\"}\n{\"index\":{\"_index\":\"a\",\"_id\":\"2\"}}\n{\"t\":\"y\",\"n\":[{\"k\":1}]}\n{\"index\":{\"_index\":\"b\",\"_id\":\"1\"}}\n{\"t\":\"z\"}\n";
        let status = rest(&c, "POST", "/_bulk?refresh=true", bulk).await;
        if status == 501 {
            // The document APIs aren't wired in this build of search-es.
            return;
        }
        assert_eq!(status, 200);
        let f = engine_figures(&c);
        assert_eq!((f.indices, f.open_indices, f.docs, f.deleted_docs), (2, 2, 3, 0), "{f:?}");
        assert!(f.complete());
        // A hidden index not open yet (as `.security` is once a key is made) keeps the count
        // shown live, though the figures no longer cover the whole cluster.
        assert_eq!(rest(&c, "PUT", "/.roll-figures-test", "").await, 200);
        let h = engine_figures(&c);
        assert_eq!((h.indices, h.closed_hidden, h.docs, h.complete(), h.complete_for_display()), (3, 1, 3, false, true), "{h:?}");
        assert!(f.heap_bytes > 0 && f.segment_bytes > 0, "{f:?}");
        // Measuring is free of side effects: the same figure twice, and the figures' heap.
        assert_eq!(resident_bytes(&c), LOADED_BASE_BYTES + f.heap_bytes as i64);
        assert_eq!(resident_bytes(&c), resident_bytes(&c));
        let uuid = c.state().metadata.indices["a"].uuid.clone();
        assert_eq!(index_figures(&c, &uuid).map(|f| f.docs), Some(2));
        assert_eq!(index_figures(&c, "nope"), None);
        // The meter measures a cluster it was given.
        let (m, s) = meter().await;
        m.on_loaded("srch_a", 0, Some(&c));
        m.sample(60_000).await.unwrap();
        let t = s.usage_since("srch_a", 0, 100).await.unwrap();
        assert_eq!((t.loaded_seconds, t.peak_loaded_bytes), (60, resident_bytes(&c)));
    }

    /// Elasticsearch 9.5.5, an index with a nested field and one document holding two nested
    /// objects: `_cat/indices` docs.count = 3 and `_stats` primaries.docs.count = 3 (`_count` = 1).
    #[tokio::test]
    async fn nested_documents_count_like_stats() {
        let c = Arc::new(Cluster::in_memory("app").await);
        assert_eq!(rest(&c, "PUT", "/n", r#"{"mappings":{"properties":{"items":{"type":"nested"}}}}"#).await, 200);
        let status = rest(&c, "PUT", "/n/_doc/1?refresh=true", r#"{"title":"x","items":[{"k":1},{"k":2}]}"#).await;
        if status == 501 {
            return;
        }
        assert_eq!(status, 201);
        let uuid = c.state().metadata.indices["n"].uuid.clone();
        let f = index_figures(&c, &uuid).unwrap();
        assert_eq!((f.docs, f.deleted_docs), (3, 0), "{f:?}");
        assert_eq!(engine_figures(&c).docs, 3);
    }

    #[tokio::test]
    async fn requests_after_unload_are_kept() {
        let (m, s) = meter().await;
        m.count_request("srch_a");
        m.sample(1_000).await.unwrap();
        assert_eq!(s.usage_since("srch_a", 0, 10).await.unwrap().requests, 1);
        // Unknown clusters (deleted) are ignored.
        m.count_request("gone");
        m.sample(2_000).await.unwrap();
    }
}
