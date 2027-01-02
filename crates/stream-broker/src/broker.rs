//! The broker: streams (tenants), their topics and partitions, and the background work that keeps
//! logs durable and bottomless — group-commit fsync, uploads to object storage, retention, and
//! unloading idle partitions so an idle stream costs nothing but storage.

use crate::auth::{self, PlainCache};
use crate::config::{self, Config};
use crate::error::KafkaError;
use crate::fleet::{Fleet, Tenure};
use crate::groups::Groups;
use crate::ids::{new_id, new_uuid, now, now_ms};
use crate::store::{Credential, Settings, StorageSample, Store, StreamRow, TopicRow, UsageRow};
use crate::topic_config::{self, Effective};
use crate::txn::Txns;
use bytes::Bytes;
use futures::StreamExt;
use kafka_protocol::ResponseError;
use pg_storage::Objects;
use roll_sign_in::SignIns;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use stream_log::{Chunk, CompactionPolicy, Log, LogConfig, Recovered, Retention, TailBudget, batch};
use tokio::sync::{OnceCell, Semaphore, mpsc};
use tracing::{debug, info, warn};
use uuid::Uuid;

pub struct Broker {
    pub config: Config,
    pub store: Arc<Store>,
    pub objects: Objects,
    streams: RwLock<HashMap<String, Arc<Stream>>>,
    pub groups: Groups,
    pub txns: Txns,
    pub plain: PlainCache,
    pub(crate) names: crate::names::Names,
    /// Connections that haven't signed in yet.
    pub(crate) sign_ins: Arc<SignIns>,
    /// What's open here with a stream's key, to end when the key is deleted.
    pub open: crate::open::Open,
    pub(crate) remote: RemoteCache,
    /// The chunks that are being loaded, each once however many want it.
    loading: Mutex<HashMap<String, Arc<OnceCell<LoadedChunk>>>>,
    /// MiB of chunks that may be loaded at a time.
    loads: Semaphore,
    /// Memory for the tail caches of every open partition.
    pub tail_budget: Arc<TailBudget>,
    /// Of answers with a batch for which there's no room: so many at a time have it all the same ([`Stream::beyond`]).
    pub beyond: Arc<Semaphore>,
    /// What fetches' answers hold.
    pub answers: Arc<budget::Budget>,
    flush_tx: mpsc::UnboundedSender<FlushJob>,
    flush_rx: Mutex<Option<mpsc::UnboundedReceiver<FlushJob>>>,
    /// Read-held across a transaction's marker and its `aborted_txns` row, write-held while a
    /// branch takes its cut: a branch never sees an abort marker without its row
    /// (`branch.rs`).
    pub(crate) markers: tokio::sync::RwLock<()>,
    producer_ids: Mutex<(i64, i64)>,
    pub started: Instant,
    /// On the fleet: one owner per stream (`fleet.rs`). `None` on one node, which owns everything.
    pub fleet: Option<Fleet>,
}

/// A tenant: what a Confluent cluster or MSK cluster is, minus the brokers.
pub struct Stream {
    pub id: String,
    pub cluster_id: String,
    pub row: RwLock<StreamRow>,
    topics: RwLock<TopicMap>,
    pub usage: Usage,
    pub ingress: Bucket,
    pub egress: Bucket,
    /// Where its requests wait to unpack batches, one at a time ([`crate::records::apart`]).
    pub unpacking: crate::records::Place,
    /// Of an answer with a batch for which there's no room: one at a time has it all the same, if the
    /// node has a place for it too ([`Broker::beyond`]).
    pub beyond: Arc<Semaphore>,
    /// The same as [`Broker`]'s `loads`, for it alone.
    pub loads: Semaphore,
    /// This node's tenure of the stream (the fleet).
    pub tenure: Tenure,
}

#[derive(Default)]
struct TopicMap {
    by_name: BTreeMap<String, Arc<Topic>>,
    by_id: HashMap<Uuid, Arc<Topic>>,
}

pub struct Topic {
    pub id: Uuid,
    pub name: String,
    pub stream_id: String,
    pub created_at: i64,
    configs: RwLock<BTreeMap<String, String>>,
    effective: RwLock<Effective>,
    partitions: RwLock<Vec<Arc<Partition>>>,
    pub deleted: AtomicBool,
}

pub struct Partition {
    pub topic_id: Uuid,
    pub stream_id: String,
    pub index: i32,
    log: Mutex<Option<Arc<Log>>>,
    last_used_ms: AtomicI64,
    flush_queued: AtomicBool,
    uploading: AtomicBool,
    pub(crate) compacting: AtomicBool,
    /// No compaction before then.
    pub(crate) compact_from_ms: AtomicI64,
    /// Compacted objects of which nobody knows whether they were recorded, until a later pass does.
    pub(crate) unrecorded: Mutex<Vec<String>>,
    /// While closed, the partition is left alone until this time (ms): nothing can expire or
    /// become compactable before it.
    next_clean_ms: AtomicI64,
    /// The fleet: queued for the next write-ahead log object.
    pub(crate) wal_dirty: AtomicBool,
    /// The fleet: object storage has data of it (so retention runs while it's closed, though
    /// this node has no local files of it).
    pub(crate) remote_data: AtomicBool,
}

/// Object storage has no such chunk.
#[derive(Debug, thiserror::Error)]
#[error("chunk {0} is missing")]
struct MissingChunk(String);

#[derive(Default)]
pub struct Usage {
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub records_in: AtomicU64,
    pub requests: AtomicU64,
    pub puts: AtomicU64,
    pub gets: AtomicU64,
    /// Totals since start, for live throughput.
    pub total_in: AtomicU64,
    pub total_out: AtomicU64,
}

/// Token bucket for byte-rate quotas; returns how long to throttle the client.
pub struct Bucket(Mutex<(f64, Instant)>);

impl Default for Bucket {
    fn default() -> Self {
        Self(Mutex::new((0.0, Instant::now())))
    }
}

impl Bucket {
    /// Charge `bytes` against `rate` bytes/s (0 = unlimited) with one second of burst.
    pub fn charge(&self, bytes: u64, rate: u64) -> u32 {
        if rate == 0 {
            return 0;
        }
        let mut g = self.0.lock().unwrap();
        let now = Instant::now();
        let rate = rate as f64;
        g.0 = (g.0 + now.duration_since(g.1).as_secs_f64() * rate).min(rate);
        g.1 = now;
        g.0 -= bytes as f64;
        if g.0 >= 0.0 { 0 } else { ((-g.0 / rate) * 1000.0).ceil().min(30_000.0) as u32 }
    }
}

impl Usage {
    pub fn record_in(&self, bytes: u64, records: u64) {
        self.bytes_in.fetch_add(bytes, Ordering::Relaxed);
        self.total_in.fetch_add(bytes, Ordering::Relaxed);
        self.records_in.fetch_add(records, Ordering::Relaxed);
    }
    pub fn record_out(&self, bytes: u64) {
        self.bytes_out.fetch_add(bytes, Ordering::Relaxed);
        self.total_out.fetch_add(bytes, Ordering::Relaxed);
    }
    fn take(&self) -> UsageRow {
        UsageRow {
            hour: now() / 3600 * 3600,
            bytes_in: self.bytes_in.swap(0, Ordering::Relaxed) as i64,
            bytes_out: self.bytes_out.swap(0, Ordering::Relaxed) as i64,
            records_in: self.records_in.swap(0, Ordering::Relaxed) as i64,
            requests: self.requests.swap(0, Ordering::Relaxed) as i64,
            puts: self.puts.swap(0, Ordering::Relaxed) as i64,
            gets: self.gets.swap(0, Ordering::Relaxed) as i64,
        }
    }

    /// What was taken couldn't be recorded: it's counted next time.
    fn put_back(&self, u: &UsageRow) {
        for (n, was) in [(&self.bytes_in, u.bytes_in), (&self.bytes_out, u.bytes_out), (&self.records_in, u.records_in), (&self.requests, u.requests), (&self.puts, u.puts), (&self.gets, u.gets)] {
            n.fetch_add(was as u64, Ordering::Relaxed);
        }
    }
}

impl Topic {
    pub fn effective(&self) -> Effective {
        self.effective.read().unwrap().clone()
    }
    pub fn configs(&self) -> BTreeMap<String, String> {
        self.configs.read().unwrap().clone()
    }
    pub fn partition(&self, i: i32) -> Option<Arc<Partition>> {
        usize::try_from(i).ok().and_then(|i| self.partitions.read().unwrap().get(i).cloned())
    }
    pub fn partitions(&self) -> Vec<Arc<Partition>> {
        self.partitions.read().unwrap().clone()
    }
    pub fn partition_count(&self) -> i32 {
        self.partitions.read().unwrap().len() as i32
    }
}

impl Partition {
    fn new(topic: &Topic, index: i32) -> Arc<Self> {
        Arc::new(Self {
            topic_id: topic.id,
            stream_id: topic.stream_id.clone(),
            index,
            log: Mutex::new(None),
            last_used_ms: AtomicI64::new(now_ms()),
            flush_queued: AtomicBool::new(false),
            uploading: AtomicBool::new(false),
            compacting: AtomicBool::new(false),
            compact_from_ms: AtomicI64::new(0),
            unrecorded: Mutex::default(),
            next_clean_ms: AtomicI64::new(0),
            wal_dirty: AtomicBool::new(false),
            remote_data: AtomicBool::new(false),
        })
    }

    /// The log, if it's open.
    pub fn loaded(&self) -> Option<Arc<Log>> {
        code_sql::lock(&self.log).clone()
    }

    /// Close the log without anything else (its stream moved away).
    pub(crate) fn close(&self) {
        code_sql::lock(&self.log).take();
        self.remote_data.store(false, Ordering::Relaxed);
        self.next_clean_ms.store(0, Ordering::Relaxed);
    }
}

impl Stream {
    /// What the catalog has of it now, if `still` holds once nobody else can change it. The partitions
    /// it had are closed: nobody else does that later.
    fn replace(&self, row: StreamRow, topics: TopicMap, still: impl FnOnce() -> bool) {
        let old = {
            // (Always in this order.)
            let (mut now, mut list) = (self.row.write().unwrap(), self.topics.write().unwrap());
            if !still() {
                return;
            }
            *now = row;
            std::mem::replace(&mut *list, topics)
        };
        for p in old.by_name.values().flat_map(|t| t.partitions()) {
            p.close();
        }
    }

    pub fn topic(&self, name: &str) -> Option<Arc<Topic>> {
        self.topics.read().unwrap().by_name.get(name).cloned()
    }
    pub fn topic_by_id(&self, id: &Uuid) -> Option<Arc<Topic>> {
        self.topics.read().unwrap().by_id.get(id).cloned()
    }
    pub fn topics(&self) -> Vec<Arc<Topic>> {
        self.topics.read().unwrap().by_name.values().cloned().collect()
    }
    pub fn settings(&self) -> Settings {
        self.row.read().unwrap().settings.clone()
    }
    pub fn name(&self) -> String {
        self.row.read().unwrap().name.clone()
    }
    pub fn partition_total(&self) -> i32 {
        self.topics.read().unwrap().by_name.values().map(|t| t.partition_count()).sum()
    }
}

/// Kafka's legal topic names.
pub fn validate_topic_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(format!("Topic name \"{name}\" is illegal"));
    }
    if name.len() > 249 {
        return Err("Topic name is longer than 249 characters".into());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err(format!(
            "Topic name \"{name}\" is illegal, it contains a character other than ASCII alphanumerics, '.', '_' and '-'"
        ));
    }
    Ok(())
}

/// A failed insert of a new stream: its name was taken at the same moment (another node), or
/// something else.
pub(crate) fn stream_exists(e: anyhow::Error, name: &str) -> KafkaError {
    match crate::store::is_duplicate(&e) {
        true => KafkaError::new(ResponseError::DuplicateResource, format!("stream {name} already exists")),
        false => KafkaError::stored(e),
    }
}

fn cluster_id_for(stream_id: &str) -> String {
    use base64::Engine;
    use roll_crypto::sha2::Digest;
    let h = roll_crypto::sha2::Sha256::digest(stream_id.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&h[..16])
}

/// MiB of chunks that are loaded from object storage at a time, for a node and for one stream. (A larger one is
/// loaded alone.)
const LOADS: usize = 256;
const OWN_LOADS: usize = 128;

/// A chunk, or why it couldn't be loaded: `None` if it isn't there.
type LoadedChunk = std::result::Result<Bytes, Option<String>>;

/// A chunk that's being loaded, until nobody waits for it any more or it's there.
struct Loading<'a> {
    b: &'a Broker,
    key: &'a str,
    /// (There until it's dropped.)
    cell: Option<Arc<OnceCell<LoadedChunk>>>,
}

impl<'a> Loading<'a> {
    fn of(b: &'a Broker, key: &'a str) -> Self {
        let cell = code_sql::lock(&b.loading).entry(key.to_string()).or_default().clone();
        Self { b, key, cell: Some(cell) }
    }
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        let Some(cell) = self.cell.take() else { return };
        // (It goes before the lock does: of two that give up at once the second is the last.)
        let mut all = code_sql::lock(&self.b.loading);
        let last = cell.initialized() || Arc::strong_count(&cell) <= 2;
        if last && all.get(self.key).is_some_and(|c| Arc::ptr_eq(c, &cell)) {
            all.remove(self.key);
        }
        drop(cell);
    }
}

/// Chunks recently read from object storage.
pub(crate) struct RemoteCache {
    max: usize,
    inner: Mutex<RemoteInner>,
}

#[derive(Default)]
struct RemoteInner {
    map: HashMap<String, (Bytes, u64)>,
    bytes: usize,
    tick: u64,
}

impl RemoteCache {
    pub(crate) fn get(&self, key: &str) -> Option<Bytes> {
        let mut g = self.inner.lock().unwrap();
        g.tick += 1;
        let t = g.tick;
        g.map.get_mut(key).map(|(b, used)| {
            *used = t;
            b.clone()
        })
    }
    pub(crate) fn put(&self, key: &str, data: Bytes) {
        if data.len() > self.max {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        g.tick += 1;
        let t = g.tick;
        g.bytes += data.len();
        if let Some((old, _)) = g.map.insert(key.to_string(), (data, t)) {
            g.bytes -= old.len();
        }
        while g.bytes > self.max {
            let Some(k) = g.map.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| k.clone()) else { break };
            if let Some((b, _)) = g.map.remove(&k) {
                g.bytes -= b.len();
            }
        }
    }
    pub(crate) fn remove(&self, key: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some((b, _)) = g.map.remove(key) {
            g.bytes -= b.len();
        }
    }
}

type FlushJob = (Arc<Partition>, Arc<Log>);
type Loaded = (Arc<Stream>, Arc<Topic>, Arc<Partition>, Arc<Log>);

pub type Result<T> = std::result::Result<T, KafkaError>;

impl Broker {
    /// A broker on its own: the catalog in SQLite under `home`.
    pub async fn new(config: Config) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(config.home.join("data"))?;
        let store = Store::open(&config.home.join("stream.db"))?;
        Self::build(config, store, None)
    }

    /// A broker on the fleet: the catalog on `db` (the system database), streams owned through
    /// `fleet`'s cluster, data acknowledged once it's in object storage (`fleet.rs`).
    pub async fn on_fleet(config: Config, db: code_sql::Db, fleet: Fleet) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(config.home.join("data"))?;
        // Nothing local is trusted on a fleet node: its streams are taken over afresh.
        let data = config.home.join("data");
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data)?;
        let store = Store::on(db, true)?;
        Self::build(config, store, Some(fleet))
    }

    fn build(config: Config, store: Store, fleet: Option<Fleet>) -> anyhow::Result<Arc<Self>> {
        // (A partition drops its local segments once they are uploaded.)
        let objects = Objects::new_durable(&config.storage)?;
        let (flush_tx, flush_rx) = mpsc::unbounded_channel();
        let broker = Arc::new(Self {
            remote: RemoteCache { max: config.remote_cache_bytes, inner: Mutex::default() },
            loading: Mutex::default(),
            loads: Semaphore::new(LOADS),
            beyond: Arc::new(Semaphore::new(2)),
            tail_budget: TailBudget::new(config.tail_cache_total_bytes),
            answers: crate::handlers::fetch::budget(),
            groups: Groups::default(),
            txns: Txns::default(),
            plain: PlainCache::default(),
            names: Default::default(),
            sign_ins: SignIns::new("kafka", config.sign_in_places),
            open: Default::default(),
            streams: RwLock::default(),
            flush_tx,
            flush_rx: Mutex::new(Some(flush_rx)),
            markers: tokio::sync::RwLock::new(()),
            producer_ids: Mutex::new((0, 0)),
            started: Instant::now(),
            config,
            store: Arc::new(store),
            objects,
            fleet,
        });
        broker.load()?;
        Ok(broker)
    }

    fn load(&self) -> anyhow::Result<()> {
        let mut streams = HashMap::new();
        for row in self.store.streams()? {
            streams.insert(row.id.clone(), Arc::new(self.stream_from(row)));
        }
        for t in self.store.topics()? {
            if let Some(s) = streams.get(&t.stream_id) {
                let topic = self.topic_from(t);
                let mut m = s.topics.write().unwrap();
                m.by_id.insert(topic.id, topic.clone());
                m.by_name.insert(topic.name.clone(), topic);
            }
        }
        // A branch's partitions have data in object storage before they have local files, and
        // retention has to see them while they're closed.
        for id in self.store.branches()? {
            if let Some(s) = streams.get(&id) {
                for (topic, index) in self.store.partitions_with_chunks(&id)? {
                    if let Some(p) = s.topic_by_id(&topic).and_then(|t| t.partition(index)) {
                        p.remote_data.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
        info!(streams = streams.len(), "stream catalog loaded");
        *self.streams.write().unwrap() = streams;
        Ok(())
    }

    fn stream_from(&self, row: StreamRow) -> Stream {
        Stream {
            id: row.id.clone(),
            cluster_id: cluster_id_for(&row.id),
            row: RwLock::new(row),
            topics: RwLock::default(),
            usage: Usage::default(),
            ingress: Bucket::default(),
            egress: Bucket::default(),
            unpacking: Default::default(),
            beyond: Arc::new(Semaphore::new(1)),
            loads: Semaphore::new(OWN_LOADS),
            tenure: Tenure::default(),
        }
    }

    fn topic_map(&self, rows: Vec<TopicRow>) -> TopicMap {
        let mut m = TopicMap::default();
        for t in rows {
            let topic = self.topic_from(t);
            m.by_id.insert(topic.id, topic.clone());
            m.by_name.insert(topic.name.clone(), topic);
        }
        m
    }

    /// The fleet: the stream as the catalog has it now (taking it over), its topics fresh.
    pub(crate) fn adopt(&self, row: StreamRow, topics: Vec<TopicRow>, lease: i64) -> Arc<Stream> {
        let s = self.stream_cached(&row.id).unwrap_or_else(|| {
            let s = Arc::new(self.stream_from(row.clone()));
            self.streams.write().unwrap().entry(s.id.clone()).or_insert(s).clone()
        });
        // (First: from here on nobody else replaces them.)
        s.tenure.set(crate::fleet::Serving::Recovering { lease });
        s.replace(row, self.topic_map(topics), || true);
        s
    }

    /// Drop a stream this node only had cached (it was deleted elsewhere).
    pub(crate) fn forget_stream(&self, id: &str) {
        self.streams.write().unwrap().remove(id);
    }

    /// A stream from memory only.
    pub(crate) fn stream_cached(&self, id: &str) -> Option<Arc<Stream>> {
        self.streams.read().unwrap().get(id).cloned()
    }

    /// The fleet: a stream another node created, from the catalog.
    fn stream_from_catalog(&self, key: &str) -> anyhow::Result<Option<Arc<Stream>>> {
        let Some(row) = self.store.stream(key)? else { return Ok(None) };
        // (It's kept with its topics, or not at all.)
        let topics = self.store.topics_of(&row.id)?;
        let s = Arc::new(self.stream_from(row));
        *s.topics.write().unwrap() = self.topic_map(topics);
        Ok(Some(self.streams.write().unwrap().entry(s.id.clone()).or_insert(s).clone()))
    }

    /// The fleet: bring the streams list in line with the catalog (streams created or deleted on
    /// other nodes). Streams this node serves keep their state; the others are reloaded.
    pub fn refresh_streams(&self) -> anyhow::Result<()> {
        if self.fleet.is_none() {
            return Ok(());
        }
        let rows = self.store.streams()?;
        let mut topics: HashMap<String, Vec<TopicRow>> = HashMap::new();
        for t in self.store.topics()? {
            topics.entry(t.stream_id.clone()).or_default().push(t);
        }
        let ids: std::collections::HashSet<String> = rows.iter().map(|r| r.id.clone()).collect();
        for row in rows {
            let ts = topics.remove(&row.id).unwrap_or_default();
            match self.stream_cached(&row.id) {
                Some(s) => s.replace(row, self.topic_map(ts), || !self.serves(&s)),
                None => {
                    let s = Arc::new(self.stream_from(row));
                    *s.topics.write().unwrap() = self.topic_map(ts);
                    self.streams.write().unwrap().entry(s.id.clone()).or_insert(s);
                }
            }
        }
        self.streams.write().unwrap().retain(|id, s| ids.contains(id) || self.serves(s));
        Ok(())
    }

    fn topic_from(&self, t: TopicRow) -> Arc<Topic> {
        let effective = topic_config::effective(&t.configs, &self.config.topics);
        let topic = Arc::new(Topic {
            id: t.id,
            name: t.name,
            stream_id: t.stream_id,
            created_at: t.created_at,
            configs: RwLock::new(t.configs),
            effective: RwLock::new(effective),
            partitions: RwLock::new(Vec::new()),
            deleted: AtomicBool::new(false),
        });
        let parts = (0..t.partitions).map(|i| Partition::new(&topic, i)).collect();
        *topic.partitions.write().unwrap() = parts;
        topic
    }

    // ── streams ──

    pub fn streams(&self) -> Vec<Arc<Stream>> {
        let mut v: Vec<_> = self.streams.read().unwrap().values().cloned().collect();
        v.sort_by_key(|s| s.row.read().unwrap().created_at);
        v
    }

    /// By id. On the fleet, a stream another node created is read from the catalog.
    pub fn stream(&self, id: &str) -> Option<Arc<Stream>> {
        self.stream_cached(id).or_else(|| self.fleet.as_ref().and_then(|_| self.stream_from_catalog(id).ok().flatten()))
    }

    /// By id or name.
    pub fn find_stream(&self, key: &str) -> Option<Arc<Stream>> {
        self.look_up_stream(key).ok().flatten()
    }

    /// [`Broker::find_stream`]. An error: whether there is one can't be told just now.
    pub fn look_up_stream(&self, key: &str) -> anyhow::Result<Option<Arc<Stream>>> {
        let cached = self.stream_cached(key).or_else(|| self.streams.read().unwrap().values().find(|s| s.name() == key).cloned());
        match (cached, &self.fleet) {
            (None, Some(_)) => self.stream_from_catalog(key),
            (cached, _) => Ok(cached),
        }
    }

    /// Create a stream and its first API key: `(stream, credential, secret)`.
    pub fn create_stream(&self, name: &str, settings: Settings) -> Result<(Arc<Stream>, Credential, String)> {
        let name = self.new_stream_name(name)?;
        let row = StreamRow { id: new_id("st"), name: name.into(), region: "local".into(), created_at: now(), settings };
        self.store.insert_stream(&row).map_err(|e| stream_exists(e, name))?;
        let (cred, secret) = auth::new_credential(&row.id, "default");
        self.store.insert_credential(&cred).map_err(KafkaError::stored)?;
        let stream = Arc::new(self.stream_from(row));
        self.streams.write().unwrap().insert(stream.id.clone(), stream.clone());
        info!(stream = %stream.id, name, "stream created");
        Ok((stream, cred, secret))
    }

    /// A legal name for a new stream that no stream has yet.
    pub(crate) fn new_stream_name<'a>(&self, name: &'a str) -> Result<&'a str> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(KafkaError::invalid_request("stream names are 1-64 letters, digits, '-' or '_'"));
        }
        if self.find_stream(name).is_some() {
            return Err(KafkaError::new(ResponseError::DuplicateResource, format!("stream {name} already exists")));
        }
        Ok(name)
    }

    /// Put a stream the catalog just got (with its topics) in memory.
    pub(crate) fn add_stream(&self, row: StreamRow, topics: Vec<TopicRow>) -> Arc<Stream> {
        let stream = Arc::new(self.stream_from(row));
        *stream.topics.write().unwrap() = self.topic_map(topics);
        self.streams.write().unwrap().insert(stream.id.clone(), stream.clone());
        stream
    }

    pub fn update_settings(&self, stream: &Stream, f: impl FnOnce(&mut Settings)) -> Result<Settings> {
        let mut row = stream.row.write().unwrap();
        let mut s = row.settings.clone();
        f(&mut s);
        if s.default_partitions < 1 || s.max_partitions < 1 {
            return Err(KafkaError::invalid_request("partition counts must be positive"));
        }
        self.store.update_settings(&stream.id, &s).map_err(KafkaError::stored)?;
        row.settings = s.clone();
        Ok(s)
    }

    pub async fn delete_stream(&self, id: &str) -> Result<()> {
        let stream = self.stream(id).ok_or_else(|| KafkaError::not_found(format!("stream {id}")))?;
        for t in stream.topics() {
            self.delete_topic(&stream, &t).await?;
        }
        let free = self.store.delete_stream(&stream.id).map_err(KafkaError::stored)?;
        self.groups.drop_stream(&stream.id);
        self.txns.drop_stream(&stream.id);
        self.streams.write().unwrap().remove(&stream.id);
        if let Some(f) = &self.fleet {
            // Nobody owns a deleted stream (the lease goes once this request is done).
            stream.tenure.set_gone();
            f.cluster.retire(&crate::fleet::key(&stream.id));
        }
        self.sweep(config::stream_prefix(&stream.id), free);
        info!(stream = %stream.id, "stream deleted");
        Ok(())
    }

    pub fn create_key(&self, stream: &Stream, label: &str) -> Result<(Credential, String)> {
        let (cred, secret) = auth::new_credential(&stream.id, label);
        self.store.insert_credential(&cred).map_err(KafkaError::stored)?;
        Ok((cred, secret))
    }

    /// Deletes a stream's API key and ends what's open with it. Whether there was one.
    pub fn delete_key(&self, stream: &Stream, username: &str) -> Result<bool> {
        let was = self.store.delete_credential(&stream.id, username).map_err(KafkaError::stored)?;
        if was {
            self.open.key_deleted(&stream.id, username);
        }
        Ok(was)
    }

    /// The key `username` names, and with it the stream it belongs to. An error isn't "no such key":
    /// the catalog can't be asked, and whoever signs in is to try again.
    pub fn credential(&self, username: &str) -> anyhow::Result<Option<Credential>> {
        if !auth::is_key_name(username) {
            return Ok(None);
        }
        self.store.credential(username)
    }

    // ── topics ──

    /// Create a topic (`partitions`/`replication` of -1 mean the defaults).
    pub fn create_topic(
        &self,
        stream: &Stream,
        name: &str,
        partitions: i32,
        replication: i16,
        configs: BTreeMap<String, String>,
        validate_only: bool,
    ) -> Result<Option<Arc<Topic>>> {
        validate_topic_name(name).map_err(|m| KafkaError::new(ResponseError::InvalidTopicException, m))?;
        let settings = stream.settings();
        let partitions = if partitions == -1 { settings.default_partitions } else { partitions };
        if partitions < 1 {
            return Err(KafkaError::new(ResponseError::InvalidPartitions, "Number of partitions must be larger than 0."));
        }
        // Durability comes from fsync and object storage; any replication factor a managed
        // Kafka accepts is fine and reported as a single replica.
        if !(replication == -1 || (1..=3).contains(&replication)) {
            return Err(KafkaError::new(
                ResponseError::InvalidReplicationFactor,
                "Replication factor must be between 1 and 3 (data is replicated by object storage).",
            ));
        }
        let mut configs = topic_config::validate_all(&configs).map_err(|m| KafkaError::new(ResponseError::InvalidConfig, m))?;
        if let Some(ms) = settings.retention_ms
            && !configs.contains_key("retention.ms")
        {
            configs.insert("retention.ms".into(), ms.to_string());
        }
        {
            let m = stream.topics.read().unwrap();
            if m.by_name.contains_key(name) {
                return Err(KafkaError::new(ResponseError::TopicAlreadyExists, format!("Topic '{name}' already exists.")));
            }
            let collides = name.replace('.', "_");
            if let Some(other) = m.by_name.keys().find(|k| k.replace('.', "_") == collides) {
                return Err(KafkaError::new(
                    ResponseError::InvalidTopicException,
                    format!("Topic '{name}' collides with existing topic: {other}"),
                ));
            }
        }
        if stream.partition_total() + partitions > settings.max_partitions {
            return Err(KafkaError::new(
                ResponseError::PolicyViolation,
                format!("the stream is limited to {} partitions", settings.max_partitions),
            ));
        }
        if validate_only {
            return Ok(None);
        }
        let row = TopicRow { id: new_uuid(), stream_id: stream.id.clone(), name: name.into(), partitions, configs, created_at: now() };
        self.store.insert_topic(&row).map_err(KafkaError::stored)?;
        let topic = self.topic_from(row);
        let mut m = stream.topics.write().unwrap();
        // (A takeover may have read it already.)
        if let Some(there) = m.by_id.get(&topic.id) {
            return Ok(Some(there.clone()));
        }
        m.by_id.insert(topic.id, topic.clone());
        m.by_name.insert(topic.name.clone(), topic.clone());
        debug!(stream = %stream.id, topic = name, partitions, "topic created");
        Ok(Some(topic))
    }

    /// Auto-create a topic on first use, if the stream allows it.
    pub fn auto_create(&self, stream: &Stream, name: &str) -> Option<Arc<Topic>> {
        if !stream.settings().auto_create_topics {
            return None;
        }
        match self.create_topic(stream, name, -1, -1, BTreeMap::new(), false) {
            Ok(t) => t,
            Err(_) => stream.topic(name),
        }
    }

    pub async fn delete_topic(&self, stream: &Stream, topic: &Arc<Topic>) -> Result<()> {
        if topic.deleted.load(Ordering::SeqCst) {
            return Ok(());
        }
        let free = self.store.delete_topic(&stream.id, &topic.id, &topic.name).map_err(KafkaError::stored)?;
        if topic.deleted.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        {
            let mut m = stream.topics.write().unwrap();
            m.by_name.remove(&topic.name);
            m.by_id.remove(&topic.id);
        }
        for p in topic.partitions() {
            code_sql::lock(&p.log).take();
        }
        let dir = self.config.topic_dir(&topic.id);
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
        self.sweep(config::topic_prefix(&stream.id, &topic.id), free);
        debug!(stream = %stream.id, topic = %topic.name, "topic deleted");
        Ok(())
    }

    /// Delete the objects of something deleted from the catalog: `free` (its chunks no other
    /// stream references, wherever they are), then whatever is under `prefix` that no chunk row
    /// references (write-ahead log objects, leftovers). A branch may still read chunks under
    /// `prefix`; those stay until their last reference goes.
    fn sweep(&self, prefix: String, free: Vec<String>) {
        let (objects, store) = (self.objects.clone(), self.store.clone());
        tokio::spawn(async move {
            for k in &free {
                if let Err(e) = objects.delete(k).await {
                    warn!(key = %k, error = %e, "deleting a chunk");
                }
            }
            let keys: Vec<String> = match objects.list(&prefix).await {
                Ok(l) => l.into_iter().map(|(k, _)| k).collect(),
                Err(e) => return warn!(%prefix, error = %e, "listing deleted objects"),
            };
            let used = match crate::fleet::blocking({
                let keys = keys.clone();
                move || store.referenced(&keys)
            })
            .await
            {
                Ok(u) => u,
                Err(e) => return warn!(%prefix, error = %e, "checking which deleted objects are still shared"),
            };
            for k in keys.iter().filter(|k| !used.contains(*k)) {
                if let Err(e) = objects.delete(k).await {
                    warn!(key = %k, error = %e, "deleting objects");
                }
            }
        });
    }

    pub fn add_partitions(&self, stream: &Stream, topic: &Topic, count: i32, validate_only: bool) -> Result<()> {
        let current = topic.partition_count();
        if count <= current {
            return Err(KafkaError::new(
                ResponseError::InvalidPartitions,
                format!("Topic currently has {current} partitions, which is higher than the requested {count}."),
            ));
        }
        let max = stream.settings().max_partitions;
        if stream.partition_total() + count - current > max {
            return Err(KafkaError::new(ResponseError::PolicyViolation, format!("the stream is limited to {max} partitions")));
        }
        if validate_only {
            return Ok(());
        }
        self.store.set_partitions(&stream.id, &topic.id, count).map_err(KafkaError::stored)?;
        // (A takeover may have replaced it since.)
        let now = stream.topic_by_id(&topic.id);
        let topic = now.as_deref().unwrap_or(topic);
        let mut parts = topic.partitions.write().unwrap();
        for i in parts.len() as i32..count {
            parts.push(Partition::new(topic, i));
        }
        Ok(())
    }

    /// Replace a topic's config overrides.
    pub fn set_topic_configs(&self, topic: &Topic, configs: BTreeMap<String, String>, validate_only: bool) -> Result<()> {
        let configs = topic_config::validate_all(&configs).map_err(|m| KafkaError::new(ResponseError::InvalidConfig, m))?;
        if validate_only {
            return Ok(());
        }
        self.store.set_configs(&topic.stream_id, &topic.id, &configs).map_err(KafkaError::stored)?;
        let effective = topic_config::effective(&configs, &self.config.topics);
        let log_config = self.log_config(&effective);
        // (A takeover may have replaced it since.)
        let now = self.stream_cached(&topic.stream_id).and_then(|s| s.topic_by_id(&topic.id));
        let topic = now.as_deref().unwrap_or(topic);
        *topic.configs.write().unwrap() = configs;
        *topic.effective.write().unwrap() = effective;
        for p in topic.partitions() {
            // New retention or compaction settings may make a closed partition due now.
            p.next_clean_ms.store(0, Ordering::Relaxed);
            if let Some(log) = p.loaded() {
                log.set_config(log_config.clone());
            }
        }
        Ok(())
    }

    // ── partitions ──

    fn log_config(&self, e: &Effective) -> LogConfig {
        LogConfig {
            segment_bytes: e.segment_bytes,
            segment_ms: e.segment_ms,
            index_interval_bytes: e.index_interval_bytes,
            fsync: self.config.fsync,
            tail_cache_bytes: self.config.tail_cache_bytes,
            tail_budget: Some(self.tail_budget.clone()),
            leader_epoch: 0,
            remote: self.fleet.is_some(),
        }
    }

    /// A partition's log start and end (one past the last offset a `read_committed` reader can
    /// read), without opening it: the open log's when it's open, else the catalog's (its
    /// `log_start`, and one past the last chunk object storage has: a partition closes only once
    /// it's fully uploaded). On the fleet only the stream's owner's are current.
    pub fn offsets(&self, topic: &Topic, p: &Partition) -> anyhow::Result<(i64, i64)> {
        if let Some(log) = p.loaded() {
            let st = log.stats();
            return Ok((st.log_start, st.last_stable));
        }
        let start = self.store.log_start(&topic.id, p.index)?;
        let end = self.store.uploaded_end(&topic.id, p.index)?.unwrap_or(start);
        Ok((start, end.max(start)))
    }

    /// Open a partition's log (recovering it on first use).
    pub fn log(&self, topic: &Topic, p: &Partition) -> Result<Arc<Log>> {
        p.last_used_ms.store(now_ms(), Ordering::Relaxed);
        self.open(topic, p)
    }

    /// [`Broker::log`], to append to it. On the fleet that's for whoever serves the stream, once
    /// everything is replayed: a request from before this node lost it and had it again can come earlier.
    pub fn log_to_write(&self, stream: &Stream, topic: &Topic, p: &Partition) -> Result<Arc<Log>> {
        let log = self.log(topic, p)?;
        match self.fleet.is_none() || (log.tenure().is_some() && log.tenure() == stream.tenure.generation()) {
            true => Ok(log),
            false => Err(KafkaError::code(ResponseError::NotLeaderOrFollower)),
        }
    }

    fn open(&self, topic: &Topic, p: &Partition) -> Result<Arc<Log>> {
        let mut slot = code_sql::lock(&p.log);
        if let Some(log) = &*slot {
            return Ok(log.clone());
        }
        if topic.deleted.load(Ordering::SeqCst) {
            return Err(KafkaError::code(ResponseError::UnknownTopicOrPartition));
        }
        // The fleet: only the stream's owner opens its partitions (another node's copy would be
        // stale), only while it serves it, and only as the stream has them now: one that a request
        // kept while the stream was gone has the same files.
        let served = || self.stream_cached(&topic.stream_id).filter(|s| self.serves(s));
        let now = || served()?.topic_by_id(&topic.id)?.partition(p.index);
        if self.fleet.is_some() && !now().is_some_and(|now| std::ptr::eq(&*now, p)) {
            return Err(KafkaError::code(ResponseError::NotLeaderOrFollower));
        }
        let tenure = self.fleet.as_ref().and_then(|_| self.store.tenure(&topic.stream_id));
        let recovered = (|| -> anyhow::Result<Recovered> {
            Ok(Recovered {
                log_start: self.store.log_start(&topic.id, p.index)?,
                chunks: self.store.chunks(&topic.id, p.index)?,
                aborted: self.store.aborted(&topic.id, p.index)?,
            })
        })()
        .map_err(KafkaError::storage)?;
        let dir = self.config.partition_dir(&topic.id, p.index);
        let cleaned_to = crate::compaction::cleaned_to(&recovered.chunks, recovered.log_start);
        let log = Log::open(dir, self.log_config(&topic.effective()), recovered, now_ms()).map_err(KafkaError::storage)?;
        log.set_cleaned_to(cleaned_to);
        log.set_tenure(tenure);
        // (One that's being taken over isn't all there until it's replayed: `fleet.rs`.)
        if self.fleet.is_none() || served().is_some_and(|s| s.tenure.generation().is_some()) {
            self.settle_aborted(topic, p, &log).map_err(KafkaError::storage)?;
        }
        let log = Arc::new(log);
        *slot = Some(log.clone());
        Ok(log)
    }

    /// A log is read to its end: the catalog gets the aborted transactions as it has them.
    pub(crate) fn settle_aborted(&self, topic: &Topic, p: &Partition, log: &Log) -> anyhow::Result<()> {
        let (gone, new) = log.settle_aborted();
        if gone.is_empty() && new.is_empty() {
            return Ok(());
        }
        info!(topic = %topic.name, partition = p.index, gone = gone.len(), new = new.len(), end = log.log_end(), "recording aborted transactions as the log has them");
        self.store.change_aborted(&topic.stream_id, log.tenure(), &topic.id, p.index, &gone, &new)
    }

    /// Make what was just appended (`bytes` of it) durable: queue a group-commit fsync, or on the
    /// fleet the next write-ahead log object.
    pub fn request_flush(&self, p: &Arc<Partition>, log: &Arc<Log>, bytes: usize) {
        if self.fleet.is_some() {
            if let Some(s) = self.stream_cached(&p.stream_id) {
                s.tenure.appended(p, bytes);
            }
            return;
        }
        if self.config.fsync && !p.flush_queued.swap(true, Ordering::AcqRel) {
            let _ = self.flush_tx.send((p.clone(), log.clone()));
        }
    }

    /// Whether acknowledgements wait for durability (fsync, or object storage on the fleet).
    pub fn acks_wait(&self) -> bool {
        self.config.fsync || self.fleet.is_some()
    }

    /// Bytes of a chunk, from the cache or object storage.
    pub async fn chunk(&self, stream: &Stream, chunk: &Chunk) -> anyhow::Result<Bytes> {
        if let Some(b) = self.remote.get(&chunk.key) {
            return Ok(b);
        }
        let load = Loading::of(self, &chunk.key);
        let cell = load.cell.as_ref().expect("it's there until it's dropped");
        // (Whoever waits hears of an error too, and doesn't try once more behind the others.)
        let loaded = cell.get_or_init(|| async {
            if let Some(b) = self.remote.get(&chunk.key) {
                return Ok(b);
            }
            let size = (chunk.bytes >> 20) as usize + 1;
            let places = async { anyhow::Ok((stream.loads.acquire_many(size.min(OWN_LOADS) as u32).await?, self.loads.acquire_many(size.min(LOADS) as u32).await?)) };
            let _places = places.await.map_err(|e| Some(format!("{e:#}")))?;
            stream.usage.gets.fetch_add(1, Ordering::Relaxed);
            let data = self.objects.get(&chunk.key).await.map_err(|e| Some(format!("{e:#}")))?.ok_or(None)?;
            self.remote.put(&chunk.key, data.clone());
            Ok(data)
        });
        match loaded.await {
            Ok(data) => Ok(data.clone()),
            Err(Some(e)) => Err(anyhow::anyhow!("{e}")),
            Err(None) => Err(MissingChunk(chunk.key.clone()).into()),
        }
    }

    /// Bytes of a chunk for a background scan: from the cache if present, without filling it.
    pub async fn chunk_uncached(&self, stream: &Stream, chunk: &Chunk) -> anyhow::Result<Bytes> {
        if let Some(b) = self.remote.get(&chunk.key) {
            return Ok(b);
        }
        stream.usage.gets.fetch_add(1, Ordering::Relaxed);
        Ok(self.objects.get(&chunk.key).await?.ok_or_else(|| MissingChunk(chunk.key.clone()))?)
    }

    /// Reading `chunk` of `log` failed: whether the log has others in its place by now. The stream's
    /// owner before this one may have recorded a compaction, or retention, while this one was
    /// already reading the catalog. Then the log takes the partition's chunks from there again.
    pub async fn chunk_replaced(&self, topic: &Topic, p: &Partition, log: &Log, chunk: &Chunk, e: &anyhow::Error) -> bool {
        let was = log.chunks();
        if !was.contains(chunk) {
            return true;
        }
        if self.fleet.is_none() || !e.is::<MissingChunk>() {
            return false;
        }
        let (Ok(now), Ok(start)) = (self.store.chunks(&topic.id, p.index), self.store.log_start(&topic.id, p.index)) else { return false };
        if now.contains(chunk) {
            return false;
        }
        info!(topic = %topic.name, partition = p.index, key = %chunk.key, "the stream's last owner replaced a chunk; reading the partition's chunks again");
        log.reread(&was, now, start);
        true
    }

    /// The catalog has other chunks of a partition than `log`: they count.
    pub(crate) fn reread_chunks(&self, topic: &Topic, p: &Partition, log: &Log) -> anyhow::Result<()> {
        let was = log.chunks();
        let (now, start) = (self.store.chunks(&topic.id, p.index)?, self.store.log_start(&topic.id, p.index)?);
        log.reread(&was, now, start);
        Ok(())
    }

    /// Allocate a producer id (in blocks, so the catalog is touched rarely).
    pub fn next_producer_id(&self) -> anyhow::Result<i64> {
        let mut g = code_sql::lock(&self.producer_ids);
        if g.0 >= g.1 {
            let start = self.store.allocate_producer_ids(1000)?;
            *g = (start, start + 1000);
        }
        g.0 += 1;
        Ok(g.0 - 1)
    }

    pub fn retention(&self, e: &Effective) -> Retention {
        Retention {
            retention_ms: if e.delete { e.retention_ms } else { -1 },
            retention_bytes: if e.delete { e.retention_bytes } else { -1 },
            local_retention_ms: e.local_retention_ms,
            local_retention_bytes: e.local_retention_bytes,
        }
    }

    /// Apply retention to one partition, optionally truncating its head (`DeleteRecords`).
    pub async fn clean_partition(&self, stream: &Stream, topic: &Topic, p: &Partition, truncate_to: Option<i64>) -> Result<i64> {
        let log = match truncate_to {
            Some(_) => self.log(topic, p)?,
            None => self.open(topic, p)?,
        };
        let policy = self.retention(&topic.effective());
        let cleaned = log.clean(now_ms(), policy, truncate_to);
        if cleaned.start_moved {
            self.store.set_log_start(&stream.id, log.tenure(), &topic.id, p.index, cleaned.log_start).map_err(KafkaError::storage)?;
        }
        if !cleaned.removed_chunks.is_empty() {
            // A branch may still read some of them: only the ones nobody references go.
            let free = self.store.delete_chunks(&stream.id, log.tenure(), &topic.id, p.index, &cleaned.removed_chunks).map_err(KafkaError::storage)?;
            for key in &free {
                self.remote.remove(key);
                if let Err(e) = self.objects.delete(key).await {
                    warn!(%key, error = %e, "deleting expired chunk");
                }
            }
            debug!(stream = %stream.id, topic = %topic.name, partition = p.index, chunks = cleaned.removed_chunks.len(), "retention removed chunks");
        }
        Ok(cleaned.log_start)
    }

    // ── background work ──

    /// Run the background loops forever.
    pub async fn run(self: Arc<Self>) {
        let rx = self.flush_rx.lock().unwrap().take().expect("run once");
        let ownership = async {
            if self.fleet.is_some() {
                self.clone().follow_ownership().await;
            }
        };
        tokio::join!(
            self.clone().flusher(rx),
            self.clone().uploader(),
            self.clone().cleaner(),
            self.clone().meter(),
            crate::groups::run(self.clone()),
            crate::txn::run(self.clone()),
            ownership,
        );
    }

    async fn flusher(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<(Arc<Partition>, Arc<Log>)>) {
        let sem = Arc::new(Semaphore::new(64));
        while let Some((p, log)) = rx.recv().await {
            let permit = sem.clone().acquire_owned().await.expect("semaphore");
            tokio::spawn(async move {
                // Appends after this point queue a new flush.
                p.flush_queued.store(false, Ordering::Release);
                match tokio::task::spawn_blocking(move || log.flush()).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => warn!(topic = %p.topic_id, partition = p.index, error = %e, "fsync failed"),
                    Err(e) => warn!(error = %e, "flush task panicked"),
                }
                drop(permit);
            });
        }
    }

    fn loaded_partitions(&self) -> Vec<Loaded> {
        let mut out = Vec::new();
        for s in self.streams() {
            for t in s.topics() {
                for p in t.partitions() {
                    if let Some(log) = p.loaded() {
                        out.push((s.clone(), t.clone(), p.clone(), log));
                    }
                }
            }
        }
        out
    }

    async fn uploader(self: Arc<Self>) {
        let cfg = self.config.upload.clone();
        let mut tick = tokio::time::interval(Duration::from_millis(cfg.interval_ms));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let _ = self.upload_once(false).await;
        }
    }

    /// Upload everything that's due (or everything durable, with `force`). Returns chunks written.
    pub async fn upload_once(&self, force: bool) -> usize {
        self.upload_partitions(self.loaded_partitions(), force, self.config.upload.concurrency).await
    }

    /// Upload everything one stream's open partitions hold (a handoff).
    pub async fn upload_stream(&self, s: &Arc<Stream>) -> usize {
        let jobs = self.loaded_partitions().into_iter().filter(|(st, _, _, _)| Arc::ptr_eq(st, s)).collect();
        self.upload_partitions(jobs, true, self.config.upload.concurrency).await
    }

    async fn upload_partitions(&self, jobs: Vec<Loaded>, force: bool, at_once: usize) -> usize {
        let cfg = &self.config.upload;
        let jobs = jobs.into_iter().filter(|(_, _, p, _)| !p.uploading.load(Ordering::Acquire));
        let (min, age) = if force { (1, 0) } else { (cfg.min_bytes, cfg.max_age_ms) };
        let futs = jobs.map(|(s, t, p, log)| async move {
            /// Until it's through, or dropped on the way.
            struct Uploading<'a>(&'a AtomicBool);
            impl Drop for Uploading<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            p.uploading.store(true, Ordering::Release);
            let _uploading = Uploading(&p.uploading);
            let mut n = 0;
            while let Some(plan) = log.upload_plan(min, cfg.max_bytes, age, now_ms()) {
                match self.upload(&s, &t, &p, &log, &plan).await {
                    Ok(true) => n += 1,
                    // Its topic is gone: there is nothing left to upload.
                    Ok(false) => break,
                    Err(e) => {
                        warn!(topic = %t.name, partition = p.index, error = %e, "upload failed; will retry");
                        break;
                    }
                }
            }
            n
        });
        futures::stream::iter(futs).buffer_unordered(at_once.max(1)).collect::<Vec<_>>().await.into_iter().sum()
    }

    /// The fleet: this node still has `s` under `tenure`, the one a partition's log was opened under.
    /// What came of any other isn't recorded any more, so it needn't be stored.
    pub(crate) fn under(&self, s: &Stream, tenure: Option<i64>) -> anyhow::Result<()> {
        match self.fleet.is_none() || (tenure.is_some() && self.store.tenure(&s.id) == tenure) {
            true => Ok(()),
            false => Err(crate::store::Fenced(s.id.clone()).into()),
        }
    }

    /// `false`: its topic was deleted meanwhile, and nothing is kept of it.
    async fn upload(&self, s: &Stream, t: &Topic, p: &Partition, log: &Log, plan: &stream_log::UploadPlan) -> anyhow::Result<bool> {
        let plan_c = plan.clone();
        let data = tokio::task::spawn_blocking(move || Log::read_upload(&plan_c)).await??;
        let span = batch::summarize(&data).ok_or_else(|| anyhow::anyhow!("nothing to upload"))?;
        let key = config::chunk_key(&s.id, &t.id, p.index, span.first, span.last, log.tenure());
        let chunk = Chunk { first: span.first, last: span.last, max_timestamp: span.max_timestamp, bytes: data.len() as u64, key };
        self.under(s, log.tenure())?;
        self.objects.put(&chunk.key, data).await?;
        s.usage.puts.fetch_add(1, Ordering::Relaxed);
        // (Nothing waits from a chunk that is stored to `uploaded`: an upload may be dropped wherever one does, and is planned again.)
        if t.deleted.load(Ordering::SeqCst) || !self.store.insert_chunk(&s.id, log.tenure(), &t.id, p.index, &chunk, now())? {
            // Nor its object, unless something refers to it after all.
            let (store, key) = (self.store.clone(), chunk.key.clone());
            if crate::fleet::blocking(move || store.referenced(&[key])).await?.is_empty() {
                self.objects.delete(&chunk.key).await?;
            }
            return Ok(false);
        }
        log.uploaded(plan, chunk, now_ms());
        Ok(true)
    }

    async fn cleaner(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_millis(self.config.clean_interval_ms));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            self.clean_once().await;
        }
    }

    /// Retention and compaction for every partition with data, then unload idle partitions.
    /// Closed partitions are skipped until something in them can be due, so an idle broker
    /// touches neither disk nor object storage.
    pub async fn clean_once(self: &Arc<Self>) {
        let now = now_ms();
        let cutoff = now - self.config.idle_unload_ms;
        let producer_cutoff = now_ms() - self.config.txn.producer_id_expiration_ms;
        for s in self.served_streams() {
            // (One that's being taken over isn't all there yet.)
            let tenure = s.tenure.serving();
            if self.fleet.is_some() && !matches!(tenure, crate::fleet::Serving::Yes { .. }) {
                continue;
            }
            let ours = || self.fleet.is_none() || s.tenure.serving() == tenure;
            if self.fleet.is_some()
                && let Err(e) = self.gc_wal(&s).await
            {
                debug!(stream = %s.id, error = %e, "deleting write-ahead log objects");
            }
            'stream: for t in s.topics() {
                for p in t.partitions() {
                    if !ours() {
                        break 'stream;
                    }
                    let had = p.loaded().is_some();
                    if !had && now < p.next_clean_ms.load(Ordering::Relaxed) {
                        continue;
                    }
                    let has_data = had || p.remote_data.load(Ordering::Relaxed) || self.config.partition_dir(&t.id, p.index).exists();
                    if !has_data {
                        continue;
                    }
                    if let Err(e) = self.clean_partition(&s, &t, &p, None).await {
                        warn!(topic = %t.name, partition = p.index, error = %e.message(), "retention failed");
                    }
                    // (Asked once it's there: then it's this tenure's log, all replayed.)
                    if let Some(log) = p.loaded().filter(|_| ours()) {
                        log.expire_producers(producer_cutoff);
                        if let Err(e) = self.compact_partition(&s, &t, &p, &log).await {
                            warn!(topic = %t.name, partition = p.index, error = %e, "compaction failed");
                        }
                    }
                    if ours() && (!had || p.last_used_ms.load(Ordering::Relaxed) < cutoff) {
                        self.unload(&t, &p);
                    }
                }
            }
        }
        self.enforce_disk_budget();
    }

    /// Keep open partitions' local data under `local_disk_bytes` by dropping the oldest segments
    /// object storage already has, across all partitions.
    fn enforce_disk_budget(&self) {
        let budget = self.config.local_disk_bytes;
        if budget == 0 {
            return;
        }
        let logs: Vec<Arc<Log>> = self.loaded_partitions().into_iter().map(|(_, _, _, log)| log).collect();
        let mut used: u64 = logs.iter().map(|l| l.stats().local_bytes).sum();
        if used <= budget {
            return;
        }
        // (largest timestamp, log, bytes): segments are evicted per log in order, so pick the
        // globally oldest and count how many to take from each.
        let mut candidates: Vec<(i64, usize, u64)> =
            logs.iter().enumerate().flat_map(|(i, l)| l.evictable().into_iter().map(move |(ts, b)| (ts, i, b))).collect();
        candidates.sort_unstable_by_key(|c| c.0);
        let mut take = vec![0usize; logs.len()];
        for (_, i, bytes) in candidates {
            if used <= budget {
                break;
            }
            take[i] += 1;
            used = used.saturating_sub(bytes);
        }
        for (log, n) in logs.iter().zip(take) {
            if n > 0 {
                log.evict(n);
            }
        }
        if used > budget {
            debug!(used, budget, "local data over budget; the rest isn't in object storage yet");
        }
    }

    /// Close an idle partition once it's durable and fully uploaded. It's marked clean so the
    /// next open skips validation, and remembers when cleanup next has anything to do.
    fn unload(&self, t: &Topic, p: &Partition) {
        let mut slot = code_sql::lock(&p.log);
        if let Some(log) = &*slot
            && Arc::strong_count(log) == 1
            && !log.needs_flush()
            && log.stats().pending_upload_bytes == 0
            && !p.uploading.load(Ordering::Acquire)
            // The fleet: a new owner rebuilds an open transaction from the write-ahead log,
            // which is kept only while the partition is open.
            && (self.fleet.is_none() || log.open_txns().is_empty())
        {
            let e = t.effective();
            let compaction = e.compact.then_some(CompactionPolicy {
                min_lag_ms: e.min_compaction_lag_ms,
                max_lag_ms: e.max_compaction_lag_ms,
                dirty_ratio: e.min_cleanable_dirty_ratio,
            });
            let now = now_ms();
            // Re-check at least hourly, never more often than the cleaner runs.
            let due = log.next_due_ms(self.retention(&e), compaction).min(now + 3_600_000).max(now + self.config.clean_interval_ms as i64);
            p.next_clean_ms.store(due, Ordering::Relaxed);
            if self.config.evict_on_unload
                && let Err(e) = log.evict_all(now)
            {
                debug!(topic = %t.name, partition = p.index, error = %e, "dropping local copies of a closed log");
            }
            if let Err(e) = log.mark_clean() {
                debug!(topic = %t.name, partition = p.index, error = %e, "marking a closed log clean");
            }
            *slot = None;
        }
    }

    async fn meter(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        let mut n = 0u64;
        loop {
            tick.tick().await;
            self.flush_usage();
            if n.is_multiple_of(5) {
                self.sample_storage().await;
            }
            n += 1;
        }
    }

    pub fn flush_usage(&self) {
        for s in self.streams() {
            let u = s.usage.take();
            if (u.bytes_in | u.bytes_out | u.requests | u.puts | u.gets) != 0
                && let Err(e) = self.store.add_usage(&s.id, &u)
            {
                warn!(error = %e, "recording usage");
                if code_sql::unavailable(&e) {
                    s.usage.put_back(&u);
                }
            }
        }
    }

    pub async fn sample_storage(&self) {
        let remote = match self.store.remote_bytes() {
            Ok(r) => r,
            Err(e) => return warn!(error = %e, "reading what is stored"),
        };
        for s in self.served_streams() {
            let dirs: Vec<_> = s.topics().iter().map(|t| self.config.topic_dir(&t.id)).collect();
            let local = tokio::task::spawn_blocking(move || dirs.iter().map(|d| dir_size(d)).sum::<u64>()).await.unwrap_or(0);
            let sample =
                StorageSample { at: now(), local_bytes: local as i64, remote_bytes: remote.get(&s.id).copied().unwrap_or(0) };
            if let Err(e) = self.store.add_storage_sample(&s.id, &sample) {
                warn!(error = %e, "recording storage");
            }
        }
    }

    /// Make everything durable and uploaded (shutdown, tests).
    pub async fn sync_all(self: &Arc<Self>) {
        if self.fleet.is_some() {
            for s in self.served_streams() {
                if let crate::fleet::Serving::Yes { generation, .. } = s.tenure.serving() {
                    let _ = self.flush_wal(&s, generation).await;
                }
            }
        }
        for (_, _, _, log) in self.loaded_partitions() {
            let _ = tokio::task::spawn_blocking(move || {
                log.flush()?;
                log.mark_clean()
            })
            .await;
        }
        // Few at once: each holds its piece in memory, and at shutdown every product stores its rest.
        self.upload_partitions(self.loaded_partitions(), true, self.config.upload.concurrency.min(4)).await;
        self.flush_usage();
    }
}

pub fn dir_size(dir: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}
