//! The job scheduler of one cluster: runs what is due in the background — OpenSearch's Index
//! State Management jobs ([`super::ism_run`]), the triggers of started x-pack transforms
//! ([`crate::xpack::transform`]), of active watches ([`crate::xpack::watcher`]) and enabled
//! alerting monitors ([`super::alerting`]), of started
//! rollup jobs ([`crate::xpack::rollup`]), Elasticsearch's index lifecycle management
//! ([`crate::xpack::ilm_run`]) and data stream lifecycle
//! ([`crate::api::data_stream_lifecycle`]), snapshot lifecycle policies and their retention
//! ([`crate::xpack::slm`]), and connector syncs ([`crate::xpack::entsearch::sync`]: started here,
//! each running as a task of its own).
//!
//! One task per cluster, started when the cluster may run background work
//! ([`Cluster::enable_background_tasks`]) and has a job. It sleeps until the earliest due
//! time (an ISM job's `next_run`, a started transform's next trigger) and is woken early by
//! every published state change (a new managed index, a retry, a setting change, a transform
//! started or scheduled now), so it never polls: an idle cluster's scheduler is a parked task
//! with no timer, and a cluster without jobs has none at all (the task ends when the last job
//! goes and starts again with the next). The task holds only a weak handle while it waits, so
//! it never keeps an unloaded cluster alive; dropping the cluster ends it. Jobs keep their
//! schedule in the cluster state, so what came due while the cluster slept runs when it loads.
//!
//! The lifecycles also poll while the cluster is loaded (`indices.lifecycle.poll_interval`,
//! `data_streams.lifecycle.poll_interval`), but only while a write could change an outcome (a
//! rollover's size or document-count condition, a retried failure): that poll is never a
//! reason to wake a sleeping cluster ([`next_due`] leaves it out), since only writes, which
//! load the cluster, can make such a condition true.
//!
//! While jobs run, [`Jobs::busy`] is true: the host must not unload the cluster then (their
//! steps write through the cluster like requests do).
//!
//! The host can hold the scheduler ([`Jobs::hold`]: a cluster at its spend cap, which takes no
//! billable work): held, it starts nothing, whatever is due, and its task ends once the run under
//! way has. Jobs stay due in the cluster state, so letting go runs what came due meanwhile.

use crate::cluster::Cluster;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;

#[derive(Default)]
struct Shared {
    wake: Notify,
    closed: AtomicBool,
    /// Whether the task is alive (only one per cluster).
    started: AtomicBool,
    running: AtomicUsize,
    /// The host holds the scheduler: nothing starts ([`Jobs::hold`]).
    held: AtomicBool,
    /// When the ILM and data stream lifecycle passes last ran (their polls count from there).
    ilm_polled: std::sync::atomic::AtomicI64,
    dsl_polled: std::sync::atomic::AtomicI64,
}

/// A cluster's job scheduler handle (a field of [`Cluster`]).
#[derive(Default)]
pub struct Jobs {
    shared: Arc<Shared>,
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }
}

impl Jobs {
    /// Called after every published state change: wakes the task, or starts it when jobs
    /// exist and background work is enabled.
    pub fn kick(&self, cluster: &Cluster) {
        if self.shared.started.load(Ordering::SeqCst) {
            self.shared.wake.notify_one();
            return;
        }
        if self.shared.held.load(Ordering::SeqCst) || !has_work(cluster) {
            return;
        }
        let Some(strong) = cluster.handle() else { return };
        if self.shared.started.swap(true, Ordering::SeqCst) {
            self.shared.wake.notify_one();
            return;
        }
        let shared = self.shared.clone();
        let weak = Arc::downgrade(&strong);
        drop(strong);
        let started = crate::time::now_millis();
        shared.ilm_polled.store(started, Ordering::SeqCst);
        shared.dsl_polled.store(started, Ordering::SeqCst);
        tokio::spawn(async move {
            loop {
                if shared.closed.load(Ordering::SeqCst) {
                    break;
                }
                let due = match weak.upgrade() {
                    // Held: as with no job left, until the host lets go.
                    Some(_) if shared.held.load(Ordering::SeqCst) => None,
                    Some(c) => loaded_due(&c, &shared).map(|(t, _, _)| t),
                    None => break,
                };
                let Some(due) = due else {
                    // No job left: end; the next managed index starts a new task. Recheck
                    // after clearing the flag, so a job added (or a hold let go) meanwhile
                    // isn't missed.
                    shared.started.store(false, Ordering::SeqCst);
                    let again = !shared.held.load(Ordering::SeqCst) && weak.upgrade().is_some_and(|c| has_work(&c));
                    if again && !shared.started.swap(true, Ordering::SeqCst) {
                        continue;
                    }
                    return;
                };
                let wait = due - crate::time::now_millis();
                if wait > 0 {
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait as u64);
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => {}
                        _ = shared.wake.notified() => continue,
                    }
                }
                // Held while it slept: nothing starts.
                if shared.held.load(Ordering::SeqCst) {
                    continue;
                }
                let Some(c) = weak.upgrade() else { break };
                shared.running.fetch_add(1, Ordering::SeqCst);
                let now = crate::time::now_millis();
                super::ism_run::run_due(&c, now).await;
                crate::xpack::transform::run_due(&c, now).await;
                crate::xpack::watcher::run_due(&c, now).await;
                super::alerting::run_due(&c, now).await;
                crate::xpack::rollup::run_due(&c, now).await;
                crate::xpack::slm::run_due(&c, now).await;
                crate::xpack::entsearch::sync::run_due(&c, now).await;
                // Due times read at the run's instant: the lifecycles' are relative to the clock
                // (an index to move on is due "now"), so read after the jobs above took a
                // millisecond they'd be past `now`, never due, and the task would loop at once.
                if let Some((_, ilm, dsl)) = crate::time::at_sync(now, || loaded_due(&c, &shared)) {
                    if ilm.is_some_and(|t| t <= now) {
                        shared.ilm_polled.store(now, Ordering::SeqCst);
                        crate::xpack::ilm_run::run(&c, now).await;
                    }
                    if dsl.is_some_and(|t| t <= now) {
                        shared.dsl_polled.store(now, Ordering::SeqCst);
                        crate::api::data_stream_lifecycle::run(&c, now).await;
                    }
                }
                shared.running.fetch_sub(1, Ordering::SeqCst);
                // A run whose writes failed (a store refusing) leaves its jobs due: retry them
                // a little later instead of spinning.
                let stuck = crate::time::at_sync(now, || loaded_due(&c, &shared)).is_some_and(|(t, _, _)| t <= now);
                drop(c);
                if stuck {
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                        _ = shared.wake.notified() => {}
                    }
                }
            }
            shared.started.store(false, Ordering::SeqCst);
        });
    }

    /// Holds the scheduler (`on`) or lets it go: held, it starts no job, whatever is due (a run
    /// under way ends on its own); let go, it runs what came due meanwhile. The same call again
    /// changes nothing.
    pub fn hold(&self, cluster: &Cluster, on: bool) {
        if self.shared.held.swap(on, Ordering::SeqCst) == on {
            return;
        }
        match on {
            // Its task, asleep until the next due time, ends now (without one, nothing to wake).
            true if self.shared.started.load(Ordering::SeqCst) => self.shared.wake.notify_one(),
            true => {}
            false => self.kick(cluster),
        }
    }

    /// Whether the host holds the scheduler ([`Jobs::hold`]).
    pub fn held(&self) -> bool {
        self.shared.held.load(Ordering::SeqCst)
    }

    /// Whether jobs are running right now.
    pub fn busy(&self) -> bool {
        self.shared.running.load(Ordering::SeqCst) > 0
    }
}

/// The earliest due time of any job (Unix ms): what the host records when the cluster unloads,
/// to wake it then. The lifecycles' polls aren't in it (see the module docs).
pub fn next_due(cluster: &Cluster, st: &crate::meta::ClusterState) -> Option<i64> {
    due(cluster, st, None)
}

/// The earliest due time; `syncs` is a loaded cluster's running connector syncs (a sync already
/// starting isn't due again).
fn due(cluster: &Cluster, st: &crate::meta::ClusterState, syncs: Option<&crate::xpack::entsearch::sync::Syncs>) -> Option<i64> {
    [
        super::ism_run::next_due(st),
        crate::xpack::transform::next_due(st),
        crate::xpack::watcher::next_due(st),
        super::alerting::next_due(st),
        crate::xpack::rollup::next_due(st),
        crate::xpack::slm::next_due(st),
        crate::xpack::entsearch::sync::next_due(cluster, st, syncs),
        crate::xpack::ilm_run::next_due(st),
        crate::api::data_stream_lifecycle::next_due(st),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// Whether a loaded cluster's scheduler has anything to run or poll. It must agree with
/// [`loaded_due`] (the loaded view: a connector sync already starting isn't due again), or the
/// task's "nothing left, but there is work" recheck would loop without ever waiting.
fn has_work(c: &Cluster) -> bool {
    let state = c.state();
    let st = &*state;
    due(c, st, Some(&c.xpack.connector_syncs)).is_some() || crate::xpack::ilm_run::polls(st) || crate::api::data_stream_lifecycle::polls(st)
}

/// When a loaded cluster's scheduler runs next: [`next_due`] or a lifecycle's poll; with when
/// the ILM and the data stream lifecycle passes are due.
fn loaded_due(c: &Cluster, shared: &Shared) -> Option<(i64, Option<i64>, Option<i64>)> {
    let state = c.state();
    let st = &*state;
    use crate::api::data_stream_lifecycle as dsl;
    use crate::xpack::ilm_run as ilm;
    let poll = |polls: bool, last: &std::sync::atomic::AtomicI64, interval: i64| polls.then(|| last.load(Ordering::SeqCst).saturating_add(interval));
    let ilm_due = [ilm::next_due(st), poll(ilm::polls(st), &shared.ilm_polled, ilm::poll_interval(st))].into_iter().flatten().min();
    let dsl_due = [dsl::next_due(st), poll(dsl::polls(st), &shared.dsl_polled, dsl::poll_interval(st))].into_iter().flatten().min();
    let others = [super::ism_run::next_due(st), crate::xpack::transform::next_due(st), crate::xpack::watcher::next_due(st), super::alerting::next_due(st), crate::xpack::rollup::next_due(st), crate::xpack::slm::next_due(st), crate::xpack::entsearch::sync::next_due(c, st, Some(&c.xpack.connector_syncs))];
    let due = others.into_iter().chain([ilm_due, dsl_due]).flatten().min()?;
    Some((due, ilm_due, dsl_due))
}

#[cfg(test)]
mod tests {
    use crate::cluster::{Cluster, ClusterConfig, Dialect, MemoryStore};
    use crate::json::Value;
    use crate::rest::EsRequest;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> u16 {
        let req = if body.is_empty() { EsRequest::new(method, uri) } else { EsRequest::json(method, uri, body.to_string()) };
        crate::rest::handle(c, req).await.status
    }

    fn metadata_info(c: &Cluster, index: &str) -> Option<String> {
        let st = c.state();
        let rec = st.metadata.xpack.get(super::super::ism::MANAGED, index)?;
        rec.get("metadata")?.get("info")?.get("message").and_then(Value::as_str).map(str::to_string)
    }

    #[tokio::test]
    async fn runs_jobs_when_due_and_parks_without_them() {
        let mut cfg = ClusterConfig::new("c");
        cfg.dialect = Dialect::OpenSearch;
        let c = Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap());
        c.enable_background_tasks();
        assert!(!c.jobs.shared.started.load(Ordering::SeqCst), "no job, no task");
        assert_eq!(call(&c, "PUT", "/_plugins/_ism/policies/p", r#"{"policy":{"description":"d","default_state":"a","states":[{"name":"a"}]}}"#).await, 201);
        assert_eq!(call(&c, "PUT", "/i", "").await, 200);
        assert_eq!(call(&c, "POST", "/_plugins/_ism/add/i", r#"{"policy_id":"p"}"#).await, 200);
        assert!(c.jobs.shared.started.load(Ordering::SeqCst), "a managed index starts the scheduler");
        // The first run is a job interval (minutes) away: nothing ran yet.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(metadata_info(&c, "i"), None);
        // Bring the job's next run close: the state change wakes the scheduler, which sleeps
        // until then and runs it.
        let due = crate::time::now_millis() + 300;
        c.update(|st| {
            if let Some(Value::Obj(r)) = crate::xpack::store::family_mut(st, super::super::ism::MANAGED).get_mut("i") {
                r.insert("next_run".into(), Value::from(due));
            }
            Ok(())
        })
        .await
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while metadata_info(&c, "i").is_none() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(metadata_info(&c, "i").as_deref(), Some("Successfully initialized policy: p"));
        assert!(crate::time::now_millis() >= due, "not before it was due");
        assert!(!c.jobs.busy());
        // Removing the last managed index ends the task.
        assert_eq!(call(&c, "POST", "/_plugins/_ism/remove/i", "").await, 200);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while c.jobs.shared.started.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!c.jobs.shared.started.load(Ordering::SeqCst));
    }

    /// A held scheduler starts nothing, due or not, and its task ends; let go, it runs what came
    /// due meanwhile (a cluster at its spend cap, then under it again).
    #[tokio::test]
    async fn a_held_scheduler_runs_nothing_until_it_is_let_go() {
        let mut cfg = ClusterConfig::new("c");
        cfg.dialect = Dialect::OpenSearch;
        let c = Arc::new(Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap());
        c.jobs.hold(&c, true);
        c.enable_background_tasks();
        assert_eq!(call(&c, "PUT", "/_plugins/_ism/policies/p", r#"{"policy":{"description":"d","default_state":"a","states":[{"name":"a"}]}}"#).await, 201);
        assert_eq!(call(&c, "PUT", "/i", "").await, 200);
        assert_eq!(call(&c, "POST", "/_plugins/_ism/add/i", r#"{"policy_id":"p"}"#).await, 200);
        let due_now = |c: &Arc<Cluster>| {
            let c = c.clone();
            async move {
                let due = crate::time::now_millis();
                c.update(|st| {
                    if let Some(Value::Obj(r)) = crate::xpack::store::family_mut(st, super::super::ism::MANAGED).get_mut("i") {
                        r.insert("next_run".into(), Value::from(due));
                    }
                    Ok(())
                })
                .await
                .unwrap();
            }
        };
        due_now(&c).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!c.jobs.shared.started.load(Ordering::SeqCst), "held: no task, though a job is due");
        assert_eq!(metadata_info(&c, "i"), None, "the due job didn't run");
        assert_eq!(super::next_due(&c, &c.state()).map(|t| t <= crate::time::now_millis()), Some(true), "it stays due");

        // Let go: what came due runs.
        c.jobs.hold(&c, false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while metadata_info(&c, "i").is_none() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(metadata_info(&c, "i").as_deref(), Some("Successfully initialized policy: p"));

        // Held again while its task sleeps until the next run: the task ends, and nothing starts.
        c.jobs.hold(&c, true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while c.jobs.shared.started.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!c.jobs.shared.started.load(Ordering::SeqCst) && !c.jobs.busy());
    }

    #[tokio::test]
    async fn jobs_share_one_policy_copy_per_version() {
        let mut cfg = ClusterConfig::new("c");
        cfg.dialect = Dialect::OpenSearch;
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let copies = |c: &Cluster| c.state().metadata.xpack.iter("ism.meta").filter(|(k, _)| k.starts_with("policy:")).count();
        let policy = r#"{"policy":{"description":"d","default_state":"a","states":[{"name":"a"}]}}"#;
        assert_eq!(call(&c, "PUT", "/_plugins/_ism/policies/p", policy).await, 201);
        for i in ["a", "b"] {
            assert_eq!(call(&c, "PUT", &format!("/{i}"), "").await, 200);
        }
        assert_eq!(call(&c, "POST", "/_plugins/_ism/add/a,b", r#"{"policy_id":"p"}"#).await, 200);
        assert_eq!(copies(&c), 1);
        // A new version: the next managed index gets it, the others keep theirs.
        assert_eq!(call(&c, "PUT", "/_plugins/_ism/policies/p?if_seq_no=0&if_primary_term=1", policy).await, 200);
        assert_eq!(call(&c, "PUT", "/x", "").await, 200);
        assert_eq!(call(&c, "POST", "/_plugins/_ism/add/x", r#"{"policy_id":"p"}"#).await, 200);
        assert_eq!(copies(&c), 2);
        assert_eq!(call(&c, "DELETE", "/a", "").await, 200);
        assert_eq!(copies(&c), 2);
        assert_eq!(call(&c, "POST", "/_plugins/_ism/remove/b", "").await, 200);
        assert_eq!(copies(&c), 1, "the old version's last job went");
    }

    /// Batching: one sweep over N due jobs writes the cluster state a constant number of times
    /// instead of once per job. `cargo test -p search-es --lib batched_sweep -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn batched_sweep_cost() {
        let n = 400;
        let mut cfg = ClusterConfig::new("c");
        cfg.dialect = Dialect::OpenSearch;
        let c = Cluster::open(cfg, Arc::new(MemoryStore::new())).await.unwrap();
        let policy = r#"{"policy":{"description":"d","default_state":"a","states":[{"name":"a","actions":[{"index_priority":{"priority":1}}]}]}}"#;
        call(&c, "PUT", "/_plugins/_ism/policies/p", policy).await;
        let names: Vec<String> = (0..n).map(|i| format!("i{i}")).collect();
        for name in &names {
            call(&c, "PUT", &format!("/{name}"), "").await;
        }
        call(&c, "POST", "/_plugins/_ism/add/i*", r#"{"policy_id":"p"}"#).await;
        let now = crate::time::now_millis();
        let v0 = c.state().version;
        let t = std::time::Instant::now();
        super::super::ism_run::run_at(&c, &names[..n / 2], now).await;
        let batched = t.elapsed();
        let v1 = c.state().version;
        let t = std::time::Instant::now();
        for name in &names[n / 2..] {
            super::super::ism_run::run_at(&c, std::slice::from_ref(name), now).await;
        }
        let single = t.elapsed();
        let v2 = c.state().version;
        println!("{} jobs initialized: batched {batched:?} ({} state writes), one by one {single:?} ({} state writes)", n / 2, v1 - v0, v2 - v1);
    }
}
