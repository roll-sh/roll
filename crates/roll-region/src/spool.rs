//! The spool (docs/secrets/multi-region.md, 4.4): what a read region's reads would write (audit
//! rows, last uses), put as batches in the region's own object store, and merged by the home into
//! the one database.
//!
//! - **Batches.** A node group-commits up to [`BATCH_ROWS`] rows or [`BATCH_WAIT`] into one object,
//!   `<product>/spool/<region>/<node>/<batch, 20 digits>`, put only where nothing is
//!   ([`Store::put_new`]). One batch is in flight at a time, so batch `n + 1` exists only once `n`
//!   was stored: a number missing between two that are there is a batch that went missing.
//! - **A node** is one writer's run ([`Writer::start`]): its name is the node's own plus when it
//!   started, so a restart begins a new run at batch 1 and never continues over what an earlier
//!   run left.
//! - **Integrity.** An object is the batch's JSON, a newline, and the hex HMAC-SHA256 of the JSON
//!   under a key derived from the deployment key (HKDF-SHA256, info `audit:spool:v1`, [`SpoolKeys`]),
//!   which every node of every region holds. The JSON names its product, region, node, number and
//!   the previous batch's hash (SHA-256 of that object), so a batch edited, put under another
//!   batch's key, replayed from another node or another place, or put out of order is seen. A
//!   writer seals with the current key; a reader takes the current, previous and next ones, as the
//!   hop keys rotate ([`crate::Keys`]).
//! - **Merging** ([`merge`]): the home takes each node's batches in order after its cursor, and
//!   hands each good one to the product's [`Sink`], which appends its rows and moves the cursor in
//!   one transaction (a merge that runs again appends nothing twice). A batch that doesn't check
//!   out, a number missing, or a batch that doesn't follow the one merged before it is a [`Break`]:
//!   reported to the sink (health, and a row in the audit chain) and never appended. The next good
//!   batch is appended after it, so one bad object doesn't hide every read after it. A merge says
//!   what it left waiting, and under which keys ([`Waiting`]): what a key rotation waits on before
//!   the previous key can go ([`crate::drain`]).
//!
//! The rows are the product's: JSON this crate never reads. Values never go in one (the products'
//! rows are what their audit logs hold: names, never values). Nothing read back from a batch sizes
//! an allocation: an object is read only up to [`BATCH_MAX`] bytes, and a row's size is bounded
//! when it's submitted ([`ROW_MAX`]).

use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::{Digest, Sha256};
use roll_keyring::{DeploymentKeys, Ring};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Rows in one batch at most.
pub const BATCH_ROWS: usize = 256;
/// How long a batch gathers rows after its first.
pub const BATCH_WAIT: Duration = Duration::from_millis(50);
/// The largest object a reader takes as a batch: [`BATCH_ROWS`] rows of [`ROW_MAX`] fit.
pub const BATCH_MAX: usize = 17 << 20;
/// The largest row a writer takes (an audit row names at most 200 keys).
pub const ROW_MAX: usize = 64 << 10;
/// Rows a writer holds at most while its store refuses them; past this, new rows are refused.
pub const PENDING_MAX: usize = 65_536;
/// How long a writer waits between tries at a batch its store refused: doubling from 100 ms.
const RETRY_MAX: Duration = Duration::from_secs(5);
/// Merged batches are deleted once they're this old.
pub const KEEP_MERGED: Duration = Duration::from_secs(7 * 86_400);

const FORMAT: u64 = 1;
const LABEL: &[u8] = b"roll-region-spool-v1\n";
const INFO: &[u8] = b"audit:spool:v1";
/// A spool key's id: a hash of the derived key under its own label, never the key.
const ID_LABEL: &[u8] = b"roll-region-spool-key-id\n";
/// Waiting batches a merge that stopped opens at most, to say how old they are and which key MACed
/// them; the rest count as unread.
const WAITING_OPENS: u64 = 256;

/// What a store has at a key, read at most `max` bytes.
#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    Missing,
    /// Larger than asked: never read.
    TooLarge,
    Bytes(Vec<u8>),
}

/// An object store as the spool uses it: rolld's `pg_storage::Objects` in the region's own
/// account, or a local directory ([`Dir`]). Blocking: writers run on their own thread and mergers
/// on blocking threads.
pub trait Store: Send + Sync {
    /// Create `key` only if nothing is there (S3 `If-None-Match: *`). `false` when another object
    /// is; a retry that finds its own earlier attempt (the same bytes) counts as created.
    fn put_new(&self, key: &str, bytes: &[u8]) -> Result<bool, String>;
    fn get(&self, key: &str, max: usize) -> Result<Fetched, String>;
    /// Every key under `prefix`.
    fn list(&self, prefix: &str) -> Result<Vec<String>, String>;
    /// Remove `key` (nothing there is fine).
    fn delete(&self, key: &str) -> Result<(), String>;
}

/// A directory as a spool's store: keys are paths under it. A put writes a file beside its key and
/// links it in place, which fails where a file is, so two writers never replace each other's.
pub struct Dir(PathBuf);

impl Dir {
    pub fn new(root: impl Into<PathBuf>) -> Result<Dir, String> {
        let root = root.into();
        std::fs::create_dir_all(&root).map_err(|e| format!("making the spool directory: {e}"))?;
        Ok(Dir(root))
    }

    fn path(&self, key: &str) -> Result<PathBuf, String> {
        let ok = !key.is_empty() && key.split('/').all(|s| !s.is_empty() && s != "." && s != ".." && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)));
        if !ok {
            return Err(format!("{key:?} isn't a spool key"));
        }
        Ok(self.0.join(key))
    }
}

impl Store for Dir {
    fn put_new(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        use std::io::Write;
        let path = self.path(key)?;
        let dir = path.parent().unwrap_or(&self.0).to_path_buf();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let rand: [u8; 8] = roll_crypto::random_array();
        let tmp = dir.join(format!(".put-{}", hex::encode(rand)));
        let written = (|| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        let linked = std::fs::hard_link(&tmp, &path);
        let _ = std::fs::remove_file(&tmp);
        match linked {
            Ok(()) => {
                if let Ok(d) = std::fs::File::open(&dir) {
                    let _ = d.sync_all();
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(matches!(self.get(key, bytes.len())?, Fetched::Bytes(b) if b == bytes)),
            Err(e) => Err(e.to_string()),
        }
    }

    fn get(&self, key: &str, max: usize) -> Result<Fetched, String> {
        use std::io::Read;
        let path = self.path(key)?;
        let f = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Fetched::Missing),
            Err(e) => return Err(e.to_string()),
        };
        let mut out = Vec::new();
        f.take(max as u64 + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
        Ok(if out.len() > max { Fetched::TooLarge } else { Fetched::Bytes(out) })
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
            let entries = match std::fs::read_dir(dir) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
            for e in entries {
                let e = e?;
                let name = e.file_name();
                if name.to_string_lossy().starts_with('.') {
                    continue;
                }
                if e.file_type()?.is_dir() {
                    walk(root, &e.path(), out)?;
                } else if let Ok(rel) = e.path().strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"));
                }
            }
            Ok(())
        }
        let base = prefix.trim_end_matches('/');
        let mut out = Vec::new();
        walk(&self.0, &self.path(base)?, &mut out).map_err(|e| e.to_string())?;
        out.retain(|k| k.starts_with(prefix));
        out.sort();
        Ok(out)
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        match std::fs::remove_file(self.path(key)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

/// The keys batches are MACed with, derived from the deployment key. `Debug` names none.
#[derive(Clone, Debug)]
pub struct SpoolKeys(Ring<[u8; 32]>);

impl SpoolKeys {
    /// The spool keys of the deployment key: the current one seals, every one checks.
    pub fn derive(keys: &DeploymentKeys) -> SpoolKeys {
        SpoolKeys(keys.ring(|k| Ok::<_, std::convert::Infallible>(derive(k))).unwrap_or_else(|e| match e {}))
    }

    /// The current (sealing) key's id: what a drain is told under ([`crate::drain`]).
    pub fn id(&self) -> String {
        let mut h = Sha256::new();
        h.update(ID_LABEL);
        h.update(self.0.sealing());
        hex::encode(&h.finalize()[..8])
    }
}

fn derive(key: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    roll_crypto::kdf::hkdf_sha256(None, key.trim().as_bytes(), INFO, &mut out);
    out
}

fn mac(key: &[u8; 32], body: &[u8]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes keys of any length");
    m.update(LABEL);
    m.update(body);
    m
}

/// A batch's object key.
pub fn key(product: &str, region: &str, node: &str, batch: u64) -> String {
    format!("{product}/spool/{region}/{node}/{batch:020}")
}

/// Whether `s` may name a product, region or node in a key.
fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The SHA-256 of an object, hex: what the next batch names as its `prev`.
fn hash(object: &[u8]) -> String {
    hex::encode(Sha256::digest(object))
}

/// Who a batch is: its product, region, node and number.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place<'a> {
    product: &'a str,
    region: &'a str,
    node: &'a str,
    batch: u64,
}

/// A batch's object: its JSON, a newline, its MAC in hex.
fn seal(keys: &SpoolKeys, at: Place<'_>, prev: &str, now: i64, rows: &[&Value]) -> Vec<u8> {
    let body = json!({ "v": FORMAT, "product": at.product, "region": at.region, "node": at.node, "batch": at.batch, "prev": prev, "at": now, "rows": rows });
    let mut out = serde_json::to_vec(&body).expect("JSON");
    let tag = mac(keys.0.sealing(), &out).finalize().into_bytes();
    out.push(b'\n');
    out.extend_from_slice(hex::encode(tag).as_bytes());
    out
}

/// A batch that checked out.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub node: String,
    pub batch: u64,
    /// The hash of the batch before it on its node (empty before the first).
    pub prev: String,
    /// This batch's hash.
    pub hash: String,
    /// When it was sealed (the writer's clock, ms).
    pub at: i64,
    /// MACed under the current key (else under the previous or next one).
    pub current: bool,
    pub rows: Vec<Value>,
}

/// Why a batch isn't appended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A number missing between batches that are there: a batch deleted, or never kept.
    Missing,
    /// Its MAC doesn't check: changed after it was written (or not written by a node with the key).
    Edited,
    /// It checks, but says it's another batch: put under another key, or copied from another node,
    /// region or product.
    Replayed,
    /// It checks, but doesn't follow the batch merged before it on its node.
    Unlinked,
    /// Larger than any batch a writer makes.
    TooLarge,
    /// Not a batch's form at all.
    Malformed,
    /// Not merged when the operator retired its region ([`crate::drain`]): a gap, unless it turns
    /// up later, when it's merged after all.
    Retired,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::Missing => "missing",
            Why::Edited => "edited",
            Why::Replayed => "replayed",
            Why::Unlinked => "unlinked",
            Why::TooLarge => "too_large",
            Why::Malformed => "malformed",
            Why::Retired => "retired",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Why::Missing => "the batch is missing between batches that are there: it was deleted, or never kept",
            Why::Edited => "the batch doesn't carry roll's MAC: it was changed after it was written",
            Why::Replayed => "the batch is another batch's (another number, node, region or product): put where it doesn't belong",
            Why::Unlinked => "the batch doesn't follow the batch merged before it: what came between was changed or removed",
            Why::TooLarge => "the object is larger than any batch roll writes",
            Why::Malformed => "the object isn't a spool batch",
            Why::Retired => "the operator retired the region before this batch (and any after it from its node) merged: a gap, unless it turns up later and is merged then",
        }
    }

    /// Every reason, for reading one back by its name.
    pub const ALL: [Why; 7] = [Why::Missing, Why::Edited, Why::Replayed, Why::Unlinked, Why::TooLarge, Why::Malformed, Why::Retired];

    /// The reason named `s` ([`Why::as_str`]).
    pub fn of(s: &str) -> Option<Why> {
        Why::ALL.into_iter().find(|w| w.as_str() == s)
    }
}

/// A batch that isn't appended, and why: what the sink reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Break {
    pub region: String,
    pub node: String,
    /// The first batch number it concerns; `through` the last (a run of missing ones).
    pub batch: u64,
    pub through: u64,
    pub why: Why,
}

/// What an object at a batch's key is.
#[derive(Debug)]
enum Opened {
    Good(Batch),
    Broken(Why),
}

fn open(keys: &SpoolKeys, at: &Place<'_>, object: &[u8]) -> Opened {
    // The MAC is the last line: 64 hex digits after the last newline.
    let Some(nl) = object.iter().rposition(|b| *b == b'\n') else { return Opened::Broken(Why::Malformed) };
    let (body, tag) = (&object[..nl], &object[nl + 1..]);
    let Some(tag) = std::str::from_utf8(tag).ok().filter(|t| t.len() == 64).and_then(|t| hex::decode(t).ok()) else { return Opened::Broken(Why::Malformed) };
    let current = mac(keys.0.sealing(), body).verify_slice(&tag).is_ok();
    if !current && !keys.0.iter().skip(1).any(|k| mac(k, body).verify_slice(&tag).is_ok()) {
        return Opened::Broken(Why::Edited);
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else { return Opened::Broken(Why::Malformed) };
    if v["v"].as_u64() != Some(FORMAT) {
        return Opened::Broken(Why::Malformed);
    }
    let said = (v["product"].as_str(), v["region"].as_str(), v["node"].as_str(), v["batch"].as_u64());
    if said != (Some(at.product), Some(at.region), Some(at.node), Some(at.batch)) {
        return Opened::Broken(Why::Replayed);
    }
    let (Some(prev), Some(when)) = (v["prev"].as_str(), v["at"].as_i64()) else { return Opened::Broken(Why::Malformed) };
    let prev = prev.to_string();
    let Value::Object(mut o) = v else { return Opened::Broken(Why::Malformed) };
    let Some(Value::Array(rows)) = o.remove("rows") else { return Opened::Broken(Why::Malformed) };
    Opened::Good(Batch { node: at.node.to_string(), batch: at.batch, prev, hash: hash(object), at: when, current, rows })
}

/// What a writer has done, for health.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriterStatus {
    pub node: String,
    /// The last batch stored.
    pub batches: u64,
    /// Rows waiting to be stored.
    pub pending: u64,
    /// Rows refused: the writer held [`PENDING_MAX`] already, or a waiting read's batch failed.
    pub refused: u64,
    /// Why the last batch that failed did, and when (ms), until one is stored again.
    pub error: Option<(String, i64)>,
}

impl WriterStatus {
    pub fn json(&self) -> Value {
        json!({ "node": self.node, "batches": self.batches, "pending": self.pending, "refused": self.refused, "error": self.error.as_ref().map(|(e, at)| json!({ "error": e, "at": at })) })
    }
}

struct Msg {
    row: Value,
    /// A read waiting for its row to be stored, told how it went.
    done: Option<mpsc::Sender<Result<(), String>>>,
}

/// A spool's writer on one node: rows in, batches out, one at a time, on its own thread.
pub struct Writer {
    tx: Mutex<Option<mpsc::Sender<Msg>>>,
    status: Arc<Mutex<WriterStatus>>,
    pending: Arc<AtomicU64>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer").field("status", &self.status()).finish()
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Writer {
    /// Start writing `product`'s rows for this node. `node`: the node's own name; the run's is
    /// that plus when it started ([`Writer::node`]).
    pub fn start(store: Arc<dyn Store>, keys: SpoolKeys, product: &str, region: &str, node: &str) -> Result<Writer, String> {
        let run = format!("{node}.{:x}", now_ms());
        for (what, s) in [("product", product), ("region", region), ("node", run.as_str())] {
            if !name_ok(s) {
                return Err(format!("the spool's {what} {s:?} has a character a key can't (letters, digits, '.', '_' and '-')"));
            }
        }
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(WriterStatus { node: run.clone(), ..WriterStatus::default() }));
        let pending = Arc::new(AtomicU64::new(0));
        let w = Run { store, keys, product: product.to_string(), region: region.to_string(), node: run, status: status.clone(), pending: pending.clone(), next: 1, prev: String::new() };
        let thread = std::thread::Builder::new().name(format!("roll-spool-{product}")).spawn(move || w.run(rx)).map_err(|e| e.to_string())?;
        Ok(Writer { tx: Mutex::new(Some(tx)), status, pending, thread: Mutex::new(Some(thread)) })
    }

    /// This run's node name in keys.
    pub fn node(&self) -> String {
        self.status().node
    }

    pub fn status(&self) -> WriterStatus {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        s.pending = self.pending.load(Ordering::SeqCst);
        s
    }

    fn send(&self, row: Value, done: Option<mpsc::Sender<Result<(), String>>>) -> Result<(), String> {
        let size = serde_json::to_vec(&row).map_or(usize::MAX, |b| b.len());
        let refuse = |why: String| {
            self.status.lock().unwrap_or_else(|e| e.into_inner()).refused += 1;
            Err(why)
        };
        if size > ROW_MAX {
            return refuse(format!("a spool row of {size} bytes is over {ROW_MAX}"));
        }
        if self.pending.load(Ordering::SeqCst) >= PENDING_MAX as u64 {
            return refuse(format!("the spool holds {PENDING_MAX} rows its store hasn't taken yet"));
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        match tx.as_ref().map(|tx| tx.send(Msg { row, done })) {
            Some(Ok(())) => Ok(()),
            _ => {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                drop(tx);
                refuse("the spool's writer has stopped".into())
            }
        }
    }

    /// Queue a row; it's stored with the next batch. An error: it was refused (logged by the caller).
    pub fn submit(&self, row: Value) -> Result<(), String> {
        self.send(row, None)
    }

    /// Queue a row and wait (at most `max`) until the batch holding it is stored: a read that
    /// answers only once it's audited. An error: it isn't stored, and won't be.
    pub fn submit_wait(&self, row: Value, max: Duration) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.send(row, Some(tx))?;
        match rx.recv_timeout(max) {
            Ok(r) => r,
            // Not told in time: the row may still be stored, but the read doesn't answer.
            Err(_) => Err(format!("the spool didn't store the batch within {} ms", max.as_millis())),
        }
    }

    /// Wait (at most `max`) until every queued row is stored: tests, and a clean shutdown.
    pub fn flush(&self, max: Duration) -> bool {
        let until = Instant::now() + max;
        while self.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Closing the queue ends the thread once it has stored (or given up on) what it holds.
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

/// The writer's thread.
struct Run {
    store: Arc<dyn Store>,
    keys: SpoolKeys,
    product: String,
    region: String,
    node: String,
    status: Arc<Mutex<WriterStatus>>,
    pending: Arc<AtomicU64>,
    next: u64,
    prev: String,
}

impl Run {
    fn run(mut self, rx: mpsc::Receiver<Msg>) {
        let mut held: Vec<Msg> = Vec::new();
        let mut wait = Duration::from_millis(100);
        let mut closed = false;
        loop {
            if held.is_empty() {
                if closed {
                    return;
                }
                match rx.recv() {
                    Ok(m) => held.push(m),
                    Err(_) => return,
                }
            }
            // Gather for a batch: up to its size, or its wait after the first row.
            let until = Instant::now() + BATCH_WAIT;
            while held.len() < BATCH_ROWS && !closed {
                match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(m) => held.push(m),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => closed = true,
                }
            }
            let take = held.len().min(BATCH_ROWS);
            match self.put(&held[..take]) {
                Ok(()) => {
                    wait = Duration::from_millis(100);
                    for m in held.drain(..take) {
                        if let Some(d) = m.done {
                            let _ = d.send(Ok(()));
                        }
                    }
                    self.pending.fetch_sub(take as u64, Ordering::SeqCst);
                }
                Err(e) => {
                    tracing::warn!(product = %self.product, region = %self.region, node = %self.node, batch = self.next, error = %e, "the spool's store refused a batch: kept and tried again");
                    // A read waiting on its row is refused now (it doesn't answer); a row whose
                    // read already answered is kept for the next try.
                    let before = held.len();
                    held.retain(|m| match &m.done {
                        Some(d) => {
                            let _ = d.send(Err(format!("the spool's store refused the batch: {e}")));
                            false
                        }
                        None => true,
                    });
                    let refused = (before - held.len()) as u64;
                    self.pending.fetch_sub(refused, Ordering::SeqCst);
                    {
                        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
                        s.refused += refused;
                        s.error = Some((e, now_ms()));
                    }
                    if closed && held.is_empty() {
                        return;
                    }
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(RETRY_MAX);
                    // A writer told to stop gives up on what its store won't take.
                    if closed {
                        let n = held.len() as u64;
                        tracing::error!(product = %self.product, node = %self.node, rows = n, "the spool's writer stopped with rows its store didn't take");
                        self.pending.fetch_sub(n, Ordering::SeqCst);
                        return;
                    }
                }
            }
        }
    }

    /// Seal `rows` as the next batch and store it.
    fn put(&mut self, rows: &[Msg]) -> Result<(), String> {
        let rows: Vec<&Value> = rows.iter().map(|m| &m.row).collect();
        let at = Place { product: &self.product, region: &self.region, node: &self.node, batch: self.next };
        let object = seal(&self.keys, at, &self.prev, now_ms(), &rows);
        let k = key(&self.product, &self.region, &self.node, self.next);
        if !self.store.put_new(&k, &object)? {
            // Something else at this run's next key (its name is new each start, so only a hand
            // that isn't roll's put it there): skip the number, and follow what's there, so the
            // merger reports that object and still takes this run's next batch.
            let theirs = match self.store.get(&k, BATCH_MAX)? {
                Fetched::Bytes(b) => hash(&b),
                _ => String::new(),
            };
            tracing::error!(product = %self.product, node = %self.node, batch = self.next, "the spool's next key already held an object roll didn't write there: skipped");
            self.next += 1;
            self.prev = theirs;
            return Err("the spool's next key held another object (skipped it)".into());
        }
        self.prev = hash(&object);
        self.status.lock().unwrap_or_else(|e| e.into_inner()).batches = self.next;
        self.status.lock().unwrap_or_else(|e| e.into_inner()).error = None;
        self.next += 1;
        Ok(())
    }
}

/// Where a node's batches were merged up to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub batch: u64,
    pub hash: String,
}

/// A product's side of merging: where it's at, and what to do with a batch or a break. Each
/// method is one transaction of the product's.
pub trait Sink {
    /// Each node's cursor for `region`.
    fn cursors(&self, region: &str) -> Result<BTreeMap<String, Cursor>, String>;
    /// Append `batch`'s rows and move the node's cursor from `from` (`None`: the node is new) to
    /// the batch, in one transaction; refuse (an error) when the cursor isn't at `from` any more.
    fn append(&self, region: &str, from: Option<&Cursor>, batch: &Batch) -> Result<(), String>;
    /// Report a break once (a second report of the same is nothing).
    fn broken(&self, b: &Break) -> Result<(), String>;
}

/// One region's batches of one product, as the home reads them.
pub struct Reader {
    pub store: Arc<dyn Store>,
    pub keys: SpoolKeys,
    pub product: String,
    pub region: String,
}

/// What one merge did, and what it left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// Batches appended, and their rows.
    pub batches: u64,
    pub rows: u64,
    /// Breaks found this time (reported to the sink).
    pub breaks: Vec<Break>,
    /// Merged batches deleted.
    pub deleted: u64,
    /// Each node whose batches it appended, and whether the last one appended was MACed under the
    /// current key.
    pub appended: BTreeMap<String, bool>,
    /// What it found and didn't take (appended or reported); `None` when it couldn't read where
    /// the nodes are (the store's listing or the sink's cursors failed).
    pub waiting: Option<Waiting>,
    /// Why it stopped before taking everything it found (nothing's lost: the next merge starts
    /// from the cursors).
    pub error: Option<String>,
}

/// Batches a merge found after their nodes' cursors and left: everything when it stopped early,
/// nothing when it took all it found.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Waiting {
    pub batches: u64,
    /// When the oldest of those opened was sealed (the writer's clock, ms).
    pub oldest_at: Option<i64>,
    /// Of those opened, how many are MACed under a key other than the current one: what dropping
    /// the previous key would make breaks of.
    pub not_current: u64,
    /// How many weren't opened (the store stopped answering, or past [`WAITING_OPENS`]): their key
    /// and age are unknown.
    pub unread: u64,
    /// Each node's first and last batch waiting.
    pub nodes: BTreeMap<String, (u64, u64)>,
}

impl Reader {
    /// Each node's batch numbers, ascending. Keys that aren't a batch's are left alone.
    fn nodes(&self) -> Result<BTreeMap<String, Vec<u64>>, String> {
        let prefix = format!("{}/spool/{}/", self.product, self.region);
        let mut out: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for k in self.store.list(&prefix)? {
            let Some((node, n)) = k.strip_prefix(&prefix).and_then(|r| r.split_once('/')) else { continue };
            if name_ok(node)
                && n.len() == 20
                && n.bytes().all(|b| b.is_ascii_digit())
                && let Ok(n) = n.parse::<u64>()
            {
                out.entry(node.to_string()).or_default().push(n);
            }
        }
        for v in out.values_mut() {
            v.sort_unstable();
        }
        Ok(out)
    }

    /// What `left` (each node's batches not taken) holds: each opened while the store answers, up
    /// to [`WAITING_OPENS`].
    fn waiting(&self, left: &BTreeMap<String, VecDeque<u64>>) -> Waiting {
        let mut w = Waiting::default();
        let mut reading = true;
        for (node, numbers) in left {
            if let (Some(first), Some(last)) = (numbers.front(), numbers.back()) {
                w.nodes.insert(node.clone(), (*first, *last));
            }
            for &n in numbers {
                w.batches += 1;
                if !reading || w.batches > WAITING_OPENS {
                    w.unread += 1;
                    continue;
                }
                match self.open(node, n) {
                    Ok(Some(Opened::Good(b))) => {
                        w.oldest_at = Some(w.oldest_at.map_or(b.at, |o| o.min(b.at)));
                        w.not_current += u64::from(!b.current);
                    }
                    // A break the next merge reports, or gone since the listing.
                    Ok(_) => {}
                    Err(_) => {
                        reading = false;
                        w.unread += 1;
                    }
                }
            }
        }
        w
    }

    fn open(&self, node: &str, batch: u64) -> Result<Option<Opened>, String> {
        let at = Place { product: &self.product, region: &self.region, node, batch };
        Ok(match self.store.get(&key(&self.product, &self.region, node, batch), BATCH_MAX)? {
            Fetched::Missing => None,
            Fetched::TooLarge => Some(Opened::Broken(Why::TooLarge)),
            Fetched::Bytes(b) => Some(open(&self.keys, &at, &b)),
        })
    }
}

/// Merge every new batch of `reader`'s region into `sink`, node by node in batch order. A store or
/// sink error stops the merge (`error`; nothing's lost: the next one starts from the cursors); a
/// break is reported and passed over. With `older_than`, merged batches sealed before then (ms)
/// are deleted. Either way it says what it left ([`Merged::waiting`]).
pub fn merge(reader: &Reader, sink: &dyn Sink, older_than: Option<i64>) -> Merged {
    let mut out = Merged::default();
    let mut left = None;
    if let Err(e) = merge_into(reader, sink, older_than, &mut out, &mut left) {
        out.error = Some(e);
    }
    out.waiting = left.map(|l| reader.waiting(&l));
    out
}

/// A batch of `node` was taken (appended, or reported): it no longer waits.
fn taken(left: &mut Option<BTreeMap<String, VecDeque<u64>>>, node: &str) {
    if let Some(q) = left.as_mut().and_then(|l| l.get_mut(node)) {
        q.pop_front();
    }
}

fn merge_into(reader: &Reader, sink: &dyn Sink, older_than: Option<i64>, out: &mut Merged, left: &mut Option<BTreeMap<String, VecDeque<u64>>>) -> Result<(), String> {
    let cursors = sink.cursors(&reader.region)?;
    let nodes = reader.nodes()?;
    *left = Some(
        nodes
            .iter()
            .map(|(node, numbers)| {
                let to = cursors.get(node).map_or(0, |c| c.batch);
                (node.clone(), numbers.iter().copied().filter(|n| *n > to).collect())
            })
            .collect(),
    );
    for (node, numbers) in nodes {
        let mut cursor = cursors.get(&node).cloned();
        let merged_to = cursor.as_ref().map_or(0, |c| c.batch);
        let report = |out: &mut Merged, batch: u64, through: u64, why: Why| -> Result<(), String> {
            let b = Break { region: reader.region.clone(), node: node.clone(), batch, through, why };
            sink.broken(&b)?;
            out.breaks.push(b);
            Ok(())
        };
        // What was looked at last: the number, and whether it broke the line.
        let mut expect = merged_to + 1;
        let mut after_break = false;
        for &n in numbers.iter().filter(|n| **n > merged_to) {
            if n > expect {
                report(out, expect, n - 1, Why::Missing)?;
                after_break = true;
            }
            expect = n + 1;
            let batch = match reader.open(&node, n)? {
                // Deleted between the listing and now: the next merge reports it if it stays gone.
                None => break,
                Some(Opened::Broken(why)) => {
                    report(out, n, n, why)?;
                    taken(left, &node);
                    after_break = true;
                    continue;
                }
                Some(Opened::Good(b)) => b,
            };
            let follows = batch.prev == cursor.as_ref().map_or("", |c| c.hash.as_str());
            if !follows && !after_break {
                report(out, n, n, Why::Unlinked)?;
            }
            sink.append(&reader.region, cursor.as_ref(), &batch)?;
            taken(left, &node);
            out.appended.insert(node.clone(), batch.current);
            out.batches += 1;
            out.rows += batch.rows.len() as u64;
            cursor = Some(Cursor { batch: n, hash: batch.hash });
            after_break = false;
        }
        // Merged batches past their keeping: never the cursor's own (the next batch follows it).
        if let (Some(before), Some(c)) = (older_than, &cursor) {
            for &n in numbers.iter().filter(|n| **n < c.batch) {
                let k = key(&reader.product, &reader.region, &node, n);
                if let Some(Opened::Good(b)) = reader.open(&node, n)?
                    && b.at < before
                {
                    reader.store.delete(&k)?;
                    out.deleted += 1;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(current: &str, previous: Option<&str>) -> SpoolKeys {
        SpoolKeys::derive(&DeploymentKeys::new(current.to_string().into(), previous.map(|p| p.to_string().into()), None).unwrap())
    }

    /// A sink in memory: cursors, appended rows, breaks.
    #[derive(Default)]
    struct Mem {
        cursors: Mutex<BTreeMap<String, Cursor>>,
        rows: Mutex<Vec<Value>>,
        breaks: Mutex<Vec<Break>>,
    }

    impl Sink for Mem {
        fn cursors(&self, _: &str) -> Result<BTreeMap<String, Cursor>, String> {
            Ok(self.cursors.lock().unwrap().clone())
        }
        fn append(&self, _: &str, from: Option<&Cursor>, b: &Batch) -> Result<(), String> {
            let mut c = self.cursors.lock().unwrap();
            assert_eq!(c.get(&b.node), from);
            c.insert(b.node.clone(), Cursor { batch: b.batch, hash: b.hash.clone() });
            self.rows.lock().unwrap().extend(b.rows.iter().cloned());
            Ok(())
        }
        fn broken(&self, b: &Break) -> Result<(), String> {
            let mut all = self.breaks.lock().unwrap();
            if !all.contains(b) {
                all.push(b.clone());
            }
            Ok(())
        }
    }

    fn reader(store: Arc<dyn Store>, k: SpoolKeys) -> Reader {
        Reader { store, keys: k, product: "secrets".into(), region: "us-west-2".into() }
    }

    #[test]
    fn batches_merge_in_order_once_and_a_store_that_refuses_keeps_answered_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(Dir::new(dir.path()).unwrap());
        let k = keys(&"k".repeat(32), None);
        let w = Writer::start(store.clone(), k.clone(), "secrets", "us-west-2", "node-a").unwrap();
        for i in 0..300 {
            w.submit(json!({ "i": i })).unwrap();
        }
        w.submit_wait(json!({ "i": 300 }), Duration::from_secs(10)).unwrap();
        assert!(w.flush(Duration::from_secs(10)));
        assert!(w.status().batches >= 2, "{:?}", w.status());
        let sink = Mem::default();
        let m = merge(&reader(store.clone(), k.clone()), &sink, None);
        assert_eq!((m.rows, m.breaks.len(), m.waiting.unwrap().batches), (301, 0, 0));
        let got: Vec<i64> = sink.rows.lock().unwrap().iter().map(|r| r["i"].as_i64().unwrap()).collect();
        assert_eq!(got, (0..=300).collect::<Vec<_>>(), "in order");
        assert_eq!(merge(&reader(store.clone(), k.clone()), &sink, None), Merged { waiting: Some(Waiting::default()), ..Merged::default() }, "nothing twice");
        // Old merged batches go; the cursor's own stays, so the next one still follows it.
        let m = merge(&reader(store.clone(), k), &sink, Some(i64::MAX));
        assert_eq!(m.deleted, w.status().batches - 1);
        assert_eq!(store.list("secrets/spool/").unwrap().len(), 1);
    }

    #[test]
    fn a_batch_edited_replayed_or_missing_is_reported_never_appended_and_the_next_follows() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(Dir::new(dir.path()).unwrap());
        let k = keys(&"k".repeat(32), None);
        let w = Writer::start(store.clone(), k.clone(), "secrets", "us-west-2", "n").unwrap();
        let node = w.node();
        for i in 1..=6 {
            w.submit_wait(json!({ "i": i }), Duration::from_secs(10)).unwrap();
        }
        let path = |n: u64| dir.path().join(key("secrets", "us-west-2", &node, n));
        // Batch 2 edited, batch 4 replaced with batch 1 (replayed), batch 5 deleted.
        let two = std::fs::read(path(2)).unwrap();
        std::fs::write(path(2), String::from_utf8(two).unwrap().replace("{\"i\":2}", "{\"i\":20}")).unwrap();
        std::fs::copy(path(1), path(4)).unwrap();
        std::fs::remove_file(path(5)).unwrap();
        let sink = Mem::default();
        let m = merge(&reader(store.clone(), k.clone()), &sink, None);
        let got: Vec<i64> = sink.rows.lock().unwrap().iter().map(|r| r["i"].as_i64().unwrap()).collect();
        assert_eq!(got, [1, 3, 6], "only batches that check out");
        let whys: Vec<(u64, Why)> = m.breaks.iter().map(|b| (b.batch, b.why)).collect();
        assert_eq!(whys, [(2, Why::Edited), (4, Why::Replayed), (5, Why::Missing)]);
        assert_eq!(merge(&reader(store.clone(), k.clone()), &sink, None).batches, 0, "nothing again");
        // Another deployment's key opens nothing.
        let other = Mem::default();
        let m = merge(&reader(store, keys(&"o".repeat(32), None)), &other, None);
        assert!(other.rows.lock().unwrap().is_empty() && m.breaks.iter().all(|b| matches!(b.why, Why::Edited | Why::Missing)), "{:?}", m.breaks);
    }

    #[test]
    fn a_batch_sealed_before_a_key_rotation_opens_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(Dir::new(dir.path()).unwrap());
        let (old, new) = ("o".repeat(32), "n".repeat(32));
        let w = Writer::start(store.clone(), keys(&old, None), "access", "eu-west-1", "n").unwrap();
        w.submit_wait(json!({ "i": 1 }), Duration::from_secs(10)).unwrap();
        let sink = Mem::default();
        let r = Reader { store: store.clone(), keys: keys(&new, Some(&old)), product: "access".into(), region: "eu-west-1".into() };
        assert_ne!(keys(&new, Some(&old)).id(), keys(&old, None).id());
        assert_eq!(keys(&new, Some(&old)).id(), keys(&new, None).id(), "the id is the sealing key's");
        let m = merge(&r, &sink, None);
        assert_eq!((m.rows, m.appended.get(&w.node()).copied()), (1, Some(false)), "merged, and MACed under a key that isn't current");
        let r = Reader { store, keys: keys(&new, None), product: "access".into(), region: "eu-west-1".into() };
        assert_eq!(merge(&r, &Mem::default(), None).breaks[0].why, Why::Edited, "the old key retired");
        assert_eq!(format!("{:?}", keys(&old, None)), "SpoolKeys(Ring(..))", "Debug names no key");
    }

    /// A store that refuses every put while `down`.
    struct Flaky(Dir, std::sync::atomic::AtomicBool);
    impl Store for Flaky {
        fn put_new(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
            if self.1.load(Ordering::SeqCst) {
                return Err("down".into());
            }
            self.0.put_new(key, bytes)
        }
        fn get(&self, key: &str, max: usize) -> Result<Fetched, String> {
            self.0.get(key, max)
        }
        fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
            self.0.list(prefix)
        }
        fn delete(&self, key: &str) -> Result<(), String> {
            self.0.delete(key)
        }
    }

    /// A sink that refuses every append: the merge stops, and says what it left.
    struct Refusing;
    impl Sink for Refusing {
        fn cursors(&self, _: &str) -> Result<BTreeMap<String, Cursor>, String> {
            Ok(BTreeMap::new())
        }
        fn append(&self, _: &str, _: Option<&Cursor>, _: &Batch) -> Result<(), String> {
            Err("refused".into())
        }
        fn broken(&self, _: &Break) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_merge_that_stops_says_what_waits_how_old_and_under_which_key() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(Dir::new(dir.path()).unwrap());
        let (old, new) = ("o".repeat(32), "n".repeat(32));
        let w = Writer::start(store.clone(), keys(&old, None), "secrets", "us-west-2", "n").unwrap();
        for i in 0..2 {
            w.submit_wait(json!({ "i": i }), Duration::from_secs(10)).unwrap();
        }
        let m = merge(&reader(store, keys(&new, Some(&old))), &Refusing, None);
        assert_eq!(m.error.as_deref(), Some("refused"));
        let waiting = m.waiting.unwrap();
        assert_eq!((waiting.batches, waiting.not_current, waiting.unread, waiting.nodes.get(&w.node()).copied()), (2, 2, 0, Some((1, 2))));
        assert!(waiting.oldest_at.is_some());
    }

    #[test]
    fn a_read_waiting_on_a_store_that_refuses_is_refused_and_an_answered_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let flaky = Arc::new(Flaky(Dir::new(dir.path()).unwrap(), true.into()));
        let k = keys(&"k".repeat(32), None);
        let w = Writer::start(flaky.clone(), k.clone(), "secrets", "us-west-2", "n").unwrap();
        w.submit(json!({ "answered": 1 })).unwrap();
        assert!(w.submit_wait(json!({ "waiting": 1 }), Duration::from_secs(10)).is_err());
        assert!(w.status().error.is_some());
        flaky.1.store(false, Ordering::SeqCst);
        assert!(w.flush(Duration::from_secs(20)));
        let sink = Mem::default();
        assert_eq!(merge(&reader(flaky, k), &sink, None).error, None);
        assert_eq!(*sink.rows.lock().unwrap(), [json!({ "answered": 1 })]);
        assert!(w.submit(json!({ "big": "x".repeat(ROW_MAX) })).is_err(), "a row past ROW_MAX");
        assert_eq!(w.status().error, None);
    }
}
