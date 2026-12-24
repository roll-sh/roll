//! roll's model gateway (docs/code/gateway.md): an HTTP server on one of the owner's machines
//! that takes the requests their coding agents make (Anthropic Messages, OpenAI Chat
//! Completions and Responses) and sends them on to the owner's upstreams (Anthropic, OpenAI,
//! Azure OpenAI, Bedrock, Vertex, OpenRouter, any compatible base URL, and the owner's own plan
//! sign-ins: Claude, ChatGPT through Codex, GitHub Copilot, Kimi, xAI, Meta), translating between the
//! APIs where an upstream speaks another one, failing over between upstreams on errors and
//! outages, and keeping usage and cost history.
//!
//! It runs inside `roll agent up` (`agent-host/src/gateway.rs` supervises it, and its
//! management is daemon commands, so there is no management HTTP API to protect), or alone as
//! `roll gateway serve --config <file>` ([`config`]).
//!
//! **Subscriptions** ([`subscription`]): the owner's sign-ins live in `gateway.db` (0600) on the
//! host and nowhere else (never a reply, the relay, a log line, an error or `Debug`). Pooling
//! them is the owner's call: a subscription upstream's accounts take turns, and one that answered
//! 429 cools down while the request moves to the next.
//!
//! **Cloaking and credential pools** (docs/code/gateway.md, "Limits" and "Cloaking", the owner's
//! request to match CLIProxyAPI): subscriptions present non-native clients as the provider's own
//! client by default (Claude Code for Claude, Codex for Codex, Antigravity and Devin as their own
//! clients), configurable per upstream by `UpstreamSpec::cloak` ([`cloak`]); API keys stay
//! caller-owned unless configured. A 429 cools only the credential that answered it and the next
//! credential in the owner's order (including another key of the same provider) may take over.
//!
//! Layout:
//! - [`wire`]: the three APIs, the translation between them (requests, responses and streams)
//!   and a bounded SSE parser. No I/O.
//! - [`upstream`]: each upstream kind's URL, auth (bearer, `x-api-key`, `api-key`, SigV4, a
//!   Vertex access token) and stream framing (Bedrock's event stream).
//! - [`stream`]: an upstream's stream read event by event, each with its exact bytes.
//! - [`route`]: which upstreams serve a request, in order: routes, aliases, priorities,
//!   circuits, cool-downs and session affinity.
//! - [`net`]: the HTTP client: no redirects, private addresses refused unless allowed.
//! - [`server`]: the inbound routes, client keys, limits, listeners and the proxy loop.
//! - [`store`]: `gateway.db`: client keys (hashes), subscription accounts, usage roll-ups, the
//!   request log.
//! - [`subscription`]: sign-ins, accounts, renewal and each provider's requests.
//! - [`moving`]: the accounts as a move to another machine carries them.
//! - [`price`]: list prices and cost.
//! - [`budget`]: a key's tokens a day, reserved while its requests run.
//! - [`config`]: the standalone config file and its hot reload.

pub mod budget;
pub mod cloak;
pub mod config;
pub mod moving;
pub mod net;
pub mod price;
pub mod route;
pub mod server;
pub mod store;
pub mod stream;
pub mod subscription;
pub mod upstream;
pub mod wire;

mod types;

pub use types::{ClientRef, Record, Secret, Usage};

use agent_proto::{ClientSeen, GatewayClient, GatewayRun, GatewaySettings, GatewayStatus, LogBody, LogEntry, MachineId, UpstreamCheck, UsageBucket, UsageBy, UsageReport};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use upstream::Upstream;

/// Requests waiting to be written to the store; past this, records are dropped (and logged).
const RECORD_QUEUE: usize = 4096;
/// Requests remembered per upstream for `requests_hour` and `p50_ms`.
const STATS_PER_UPSTREAM: usize = 20_000;
const HOUR_MS: u64 = 3_600_000;

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A running (or stopped) gateway: its store, its settings and keys, and its listeners. Cheap
/// to clone; every clone is the same gateway.
#[derive(Clone)]
pub struct Gateway {
    pub(crate) inner: Arc<Inner>,
}

/// The settings and upstreams requests use: swapped whole by [`Gateway::apply`]; a request
/// keeps the one it started with.
pub(crate) struct Live {
    pub settings: GatewaySettings,
    pub upstreams: HashMap<String, Arc<Upstream>>,
}

/// What an upstream lists, and when it was asked.
pub(crate) struct Listing {
    pub at: u64,
    /// `None`: it can't list, or asking failed (it's then assumed to serve what it's asked).
    pub models: Option<Vec<String>>,
}

/// (when, time to the answer's headers; `None` when it failed), oldest first.
type Ring = VecDeque<(u64, Option<u32>)>;

enum Job {
    /// A record, and the reservation it settles (let go once the record is written).
    Record(Box<Record>, Vec<agent_proto::ModelPrice>, bool, Option<budget::Reserved>),
}

pub(crate) struct Inner {
    dir: PathBuf,
    pub(crate) store: Arc<store::Store>,
    pub(crate) live: RwLock<Arc<Live>>,
    pub(crate) health: route::Health,
    pub(crate) net: net::Net,
    pub(crate) run: tokio::sync::watch::Sender<GatewayRun>,
    pub(crate) listeners: tokio::sync::Mutex<server::Listeners>,
    /// Per upstream: (when, time to its answer's headers; `None` when it failed).
    stats: Mutex<HashMap<String, Ring>>,
    pub(crate) models: Mutex<HashMap<String, Listing>>,
    /// One refresh of the model lists at a time.
    pub(crate) listing: tokio::sync::Mutex<()>,
    pub(crate) inflight: Arc<tokio::sync::Semaphore>,
    /// Keys' daily tokens reserved by the requests running now.
    pub(crate) budgets: Arc<budget::Budgets>,
    recorder: Mutex<Option<(std::sync::mpsc::SyncSender<Job>, std::thread::JoinHandle<()>)>>,
    retention: Arc<AtomicU16>,
    pub(crate) vertex_token_uri: Mutex<Option<String>>,
    /// (to an answer's headers, between two reads of a stream): [`net::FIRST_BYTE_TIMEOUT`] and
    /// [`net::IDLE_TIMEOUT`] but in tests.
    pub(crate) timeouts: Mutex<(Duration, Duration)>,
    /// Upstreams whose key the owner's key store refused (a `roll://` key whose maker can no
    /// longer read it), with why: no key is used for them, and none of their provider's either
    /// ([`Gateway::refuse_keys`]).
    pub(crate) refused: Mutex<HashMap<String, String>>,
    /// Subscription accounts, and the sign-ins in progress.
    pub(crate) accounts: Arc<subscription::Accounts>,
    pub(crate) signins: subscription::Signins,
    /// Where the providers are (their own hosts, or the tests' mock).
    pub(crate) hosts: Mutex<subscription::oauth::Hosts>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.signins.stop_all();
    }
}

impl Gateway {
    /// Opens (or makes) `dir/gateway.db` (mode 0600). Doesn't listen: [`Gateway::apply`] does.
    pub async fn open(dir: &Path) -> anyhow::Result<Gateway> {
        let dir = dir.to_path_buf();
        let store = {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<store::Store> {
                std::fs::create_dir_all(&dir)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
                }
                store::Store::open(&dir.join("gateway.db"))
            })
            .await??
        };
        let store = Arc::new(store);
        let accounts = Arc::new(subscription::Accounts::load(store.clone())?);
        let retention = Arc::new(AtomicU16::new(GatewaySettings::default().retention_days));
        let (tx, rx) = std::sync::mpsc::sync_channel(RECORD_QUEUE);
        let thread = {
            let store = store.clone();
            let retention = retention.clone();
            std::thread::Builder::new().name("gateway-record".into()).spawn(move || record_loop(&store, &rx, &retention))?
        };
        let inner = Inner {
            dir,
            store,
            live: RwLock::new(Arc::new(Live { settings: GatewaySettings::default(), upstreams: HashMap::new() })),
            health: route::Health::new(),
            net: net::Net::new()?,
            run: tokio::sync::watch::channel(GatewayRun::Stopped).0,
            listeners: tokio::sync::Mutex::new(server::Listeners::default()),
            stats: Mutex::new(HashMap::new()),
            models: Mutex::new(HashMap::new()),
            listing: tokio::sync::Mutex::new(()),
            inflight: Arc::new(tokio::sync::Semaphore::new(server::MAX_IN_FLIGHT)),
            budgets: Arc::default(),
            recorder: Mutex::new(Some((tx, thread))),
            retention,
            vertex_token_uri: Mutex::new(None),
            timeouts: Mutex::new((net::FIRST_BYTE_TIMEOUT, net::IDLE_TIMEOUT)),
            refused: Mutex::new(HashMap::new()),
            accounts,
            signins: subscription::Signins::default(),
            hosts: Mutex::new(subscription::oauth::Hosts::default()),
        };
        let inner = Arc::new(inner);
        subscription::spawn_sweep(Arc::downgrade(&inner));
        Ok(Gateway { inner })
    }

    /// Uses `settings` and `keys` (upstream id → key) from the next request on, and listens as
    /// they say: loopback plus `settings.listen`, on `settings.port`; nothing when disabled.
    /// Listeners are only rebound when the addresses or port change, so a change of upstreams
    /// or routes never drops a request in flight. Returns the run state it reached.
    ///
    /// Settings that don't pass [`GatewaySettings::check`] change nothing: the gateway keeps
    /// serving as it was, and the state says why it didn't take them.
    /// Upstreams (by id) whose key was refused where it's kept, with why (replaces the last
    /// call's). Such an upstream gets no key, and a request never goes on to another upstream of
    /// its provider instead ([`route::same_provider`]): another key of the same provider is never
    /// the way around a key that was taken away. `gateway.status` says why for each.
    pub fn refuse_keys(&self, refused: HashMap<String, String>) {
        *self.inner.refused.lock().unwrap() = refused;
    }

    pub async fn apply(&self, settings: GatewaySettings, keys: HashMap<String, Secret>) -> GatewayRun {
        let settings = match settings.check() {
            Ok(s) => s,
            Err(e) => {
                let addresses = match self.run_state() {
                    GatewayRun::Running { addresses, .. } | GatewayRun::Failed { addresses, .. } => addresses,
                    GatewayRun::Stopped => vec![],
                };
                let run = GatewayRun::Failed { error: format!("settings not applied: {e}"), addresses };
                self.inner.run.send_replace(run.clone());
                return run;
            }
        };
        let old = self.live();
        let upstreams: HashMap<String, Arc<Upstream>> = settings
            .upstreams
            .iter()
            .map(|spec| {
                let key = keys.get(&spec.id);
                let up = match old.upstreams.get(&spec.id) {
                    Some(u) if u.same(spec, key) => u.clone(),
                    _ => Arc::new(Upstream::new(spec.clone(), key.cloned())),
                };
                (spec.id.clone(), up)
            })
            .collect();
        {
            // A changed upstream lists its models again.
            let mut models = self.inner.models.lock().unwrap();
            models.retain(|id, _| upstreams.get(id).is_some_and(|u| old.upstreams.get(id).is_some_and(|o| Arc::ptr_eq(o, u))));
        }
        let ids: Vec<&str> = settings.upstreams.iter().map(|u| u.id.as_str()).collect();
        self.inner.health.retain(&ids);
        self.inner.health.set_affinity_ttl(Duration::from_secs(u64::from(settings.affinity_ttl_minutes.unwrap_or(60)) * 60));
        self.inner.stats.lock().unwrap().retain(|k, _| ids.contains(&k.as_str()));
        self.inner.retention.store(settings.retention_days, Ordering::Relaxed);
        let want = if settings.enabled { server::addresses(&settings) } else { Vec::new() };
        *self.inner.live.write().unwrap() = Arc::new(Live { settings, upstreams });
        self.listen(want).await
    }

    pub(crate) fn live(&self) -> Arc<Live> {
        self.inner.live.read().unwrap().clone()
    }

    /// Whether it serves now.
    pub fn run_state(&self) -> GatewayRun {
        self.inner.run.borrow().clone()
    }

    /// A receiver that sees every change of [`Gateway::run_state`] (a listener failing, a
    /// retry binding it).
    pub fn watch_run(&self) -> tokio::sync::watch::Receiver<GatewayRun> {
        self.inner.run.subscribe()
    }

    /// Stops listening (requests in flight finish).
    pub async fn stop(&self) {
        self.listen(Vec::new()).await;
    }

    /// Mints a client key (`rgk_…`). The store keeps only its hash; the caller seals the key to
    /// the machine that uses it and drops it. A machine's earlier client is revoked.
    pub fn issue_client(&self, name: &str, machine: Option<MachineId>) -> anyhow::Result<(GatewayClient, Secret)> {
        self.inner.store.issue(name, machine, now_ms())
    }

    /// Mints a client key as `new` says (a public one, limits, who asked), with its SHA-256.
    pub fn issue_client_with(&self, new: &store::NewClient) -> anyhow::Result<(GatewayClient, Secret, String)> {
        self.inner.store.issue_with(new, now_ms())
    }

    /// Changes a client's name or limits, from its next request. `false`: no such client.
    pub fn set_client_limits(&self, id: &str, name: Option<&str>, limits: agent_proto::KeyLimits) -> anyhow::Result<bool> {
        self.inner.store.set_limits(id, name, limits)
    }

    /// The public clients with their hashes, for a move ([`moving`]).
    pub fn export_clients(&self) -> anyhow::Result<Vec<store::MovingClient>> {
        self.inner.store.public_clients()
    }

    /// Takes a move's public clients in; how many.
    pub fn import_clients(&self, moving: &[store::MovingClient]) -> anyhow::Result<u32> {
        self.inner.store.take_clients(moving)
    }

    /// Revokes a client: its next request is refused. `false`: no such client.
    pub fn revoke_client(&self, id: &str) -> anyhow::Result<bool> {
        self.inner.store.revoke(id)
    }

    pub fn clients(&self) -> Vec<GatewayClient> {
        self.inner.store.clients().unwrap_or_else(|e| {
            tracing::warn!("gateway: listing clients: {e:#}");
            Vec::new()
        })
    }

    /// Health of every upstream, when each client was last seen, the models offered.
    pub async fn status(&self) -> GatewayStatus {
        let live = self.live();
        let now = now_ms();
        let upstreams = live
            .settings
            .upstreams
            .iter()
            .map(|u| {
                let mut h = self.inner.health.health(&u.id, now);
                (h.requests_hour, h.p50_ms) = self.stats_of(&u.id, now);
                // A subscription waits when all of its accounts do.
                if let Some(until) = u.provider.and_then(|p| self.inner.accounts.cooling(p, None, now)) {
                    h.cooling_until = Some(until);
                    h.last_error.get_or_insert_with(|| "every account is resting or rate limited".into());
                }
                if let Some(why) = self.inner.refused.lock().unwrap().get(&u.id) {
                    h.last_error = Some(format!("its key can't be used: {why}"));
                }
                h
            })
            .collect();
        let store = self.inner.store.clone();
        let seen = tokio::task::spawn_blocking(move || store.last_used()).await.ok().and_then(|r| r.ok()).unwrap_or_default();
        GatewayStatus {
            run: self.run_state(),
            upstreams,
            clients_seen: seen.into_iter().map(|(client, at)| ClientSeen { client, at }).collect(),
            models: self.offered(&live),
            accounts: self.accounts(),
        }
    }

    /// Asks one upstream (or every enabled one) for its models: never generates.
    pub async fn test(&self, upstream: Option<&str>) -> Vec<UpstreamCheck> {
        let live = self.live();
        let token_uri = self.inner.vertex_token_uri.lock().unwrap().clone();
        let picked: Vec<Arc<Upstream>> = live
            .settings
            .upstreams
            .iter()
            .filter(|u| match upstream {
                Some(id) => u.id == id,
                None => !u.disabled,
            })
            .filter_map(|u| live.upstreams.get(&u.id).cloned())
            .collect();
        let checks = picked.into_iter().map(|up| {
            let net = self.inner.net.clone();
            let token_uri = token_uri.clone();
            async move {
                let started = Instant::now();
                let ctx = upstream::Ctx { net: &net, now_ms: now_ms(), vertex_token_uri: token_uri.as_deref() };
                let result = match up.spec.provider {
                    // A plan isn't asked anything (a check would spend its limits): it's ready
                    // when one of its accounts is.
                    Some(p) if up.spec.kind == agent_proto::UpstreamKind::Subscription => self.check_subscription(p),
                    _ => tokio::time::timeout(Duration::from_secs(30), up.check(&ctx)).await.unwrap_or_else(|_| Err("no answer in 30 s".into())),
                };
                let ms = started.elapsed().as_millis() as u32;
                match result {
                    Ok(models) => UpstreamCheck { upstream: up.spec.id.clone(), ok: true, ms, models, error: None },
                    Err(e) => UpstreamCheck { upstream: up.spec.id.clone(), ok: false, ms, models: 0, error: Some(e) },
                }
            }
        });
        futures_util::future::join_all(checks).await
    }

    /// Usage summed by `by`; `clients` narrows it to those client keys' requests (empty: all).
    pub fn usage(&self, from: u64, to: u64, by: UsageBy, bucket: UsageBucket, clients: &[String]) -> anyhow::Result<UsageReport> {
        self.inner.store.usage(from, to, by, bucket, clients)
    }

    pub fn log(&self, after: Option<u64>, before: Option<u64>, limit: u16, errors: bool) -> anyhow::Result<Vec<LogEntry>> {
        self.inner.store.log(after, before, limit, errors)
    }

    pub fn log_body(&self, seq: u64) -> anyhow::Result<Option<LogBody>> {
        self.inner.store.log_body(seq)
    }

    /// Stops and deletes `gateway.db`: clients, accounts, usage and the log.
    pub async fn wipe(self) -> anyhow::Result<()> {
        self.stop().await;
        let recorder = self.inner.recorder.lock().unwrap().take();
        if let Some((tx, thread)) = recorder {
            drop(tx);
            tokio::task::spawn_blocking(move || thread.join()).await?.map_err(|_| anyhow::anyhow!("the gateway's recorder panicked"))?;
        }
        store::remove(&self.inner.dir.join("gateway.db"))
    }

    /// Tests only: Vertex tokens come from `uri` (a mock) instead of Google's token endpoint.
    #[doc(hidden)]
    pub fn set_vertex_token_uri_for_tests(&self, uri: Option<String>) {
        *self.inner.vertex_token_uri.lock().unwrap() = uri;
    }

    /// Tests only: shorter waits for an upstream's answer and between a stream's reads.
    #[doc(hidden)]
    pub fn set_timeouts_for_tests(&self, first_byte: Duration, idle: Duration) {
        *self.inner.timeouts.lock().unwrap() = (first_byte, idle);
    }

    /// Queues a finished request for the store (written off the async path).
    /// Writes `record` to the store (off the request's task); `settles` is let go after it's
    /// written.
    pub(crate) fn record(&self, record: Record, settles: Option<budget::Reserved>) {
        let live = self.live();
        let job = Job::Record(Box::new(record), live.settings.prices.clone(), live.settings.log_bodies, settles);
        let recorder = self.inner.recorder.lock().unwrap();
        if let Some((tx, _)) = recorder.as_ref()
            && let Err(std::sync::mpsc::TrySendError::Full(_)) = tx.try_send(job)
        {
            tracing::warn!("gateway: the store is behind; a request wasn't recorded");
        }
    }

    pub(crate) fn note_attempt(&self, upstream: &str, at: u64, first_byte_ms: Option<u32>) {
        let mut stats = self.inner.stats.lock().unwrap();
        let ring = stats.entry(upstream.to_string()).or_default();
        while ring.front().is_some_and(|(t, _)| at.saturating_sub(*t) > HOUR_MS) || ring.len() >= STATS_PER_UPSTREAM {
            ring.pop_front();
        }
        ring.push_back((at, first_byte_ms));
    }

    /// (requests in the last hour, the median time to an answer among them).
    fn stats_of(&self, upstream: &str, now: u64) -> (u32, Option<u32>) {
        let stats = self.inner.stats.lock().unwrap();
        let Some(ring) = stats.get(upstream) else { return (0, None) };
        let recent: Vec<&(u64, Option<u32>)> = ring.iter().filter(|(t, _)| now.saturating_sub(*t) <= HOUR_MS).collect();
        let mut times: Vec<u32> = recent.iter().filter_map(|(_, ms)| *ms).collect();
        times.sort_unstable();
        (recent.len() as u32, times.get(times.len() / 2).copied().filter(|_| !times.is_empty()))
    }
}

fn record_loop(store: &store::Store, rx: &std::sync::mpsc::Receiver<Job>, retention: &AtomicU16) {
    let mut pruned = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap_or_else(Instant::now);
    loop {
        if pruned.elapsed() >= Duration::from_secs(3600) {
            if let Err(e) = store.prune(now_ms(), retention.load(Ordering::Relaxed)) {
                tracing::warn!("gateway: pruning the store: {e:#}");
            }
            pruned = Instant::now();
        }
        match rx.recv_timeout(Duration::from_secs(600)) {
            Ok(Job::Record(record, prices, log_bodies, settles)) => {
                if let Err(e) = store.record(&record, &prices, log_bodies) {
                    tracing::warn!("gateway: recording a request: {e:#}");
                }
                drop(settles);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}
