//! The store: buckets, objects, uploads, trash, keys and usage over the metadata database and
//! the blob backend. Every write is durable (in object storage) when its method returns.

use crate::backend::{Backend, BlobAttrs, ByteStream, Uploaded};
use crate::error::{Result, StoreError};
use crate::ids;
use crate::log::{LogConfig, LogStats, MetaLog, Recovered};
use crate::meter::Meter;
use crate::model::*;
use crate::rows::{self, Row};
use crate::validate;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Unix milliseconds now (injectable for tests).
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64))
}

#[derive(Clone)]
pub struct StoreConfig {
    /// Local working directory (the metadata database cache).
    pub dir: PathBuf,
    /// The region recorded on new buckets; the same one the S3 API reports.
    pub region: String,
    pub node: String,
    pub recover_days_default: u32,
    /// Unreferenced blobs wait this long before they're deleted from object storage.
    pub quarantine: Duration,
    /// Blobs in object storage without metadata are deleted once this old …
    pub orphan_min_age: Duration,
    /// … and only if younger than this: older ones mean metadata was lost, so they're only
    /// reported.
    pub orphan_max_age: Duration,
    /// Multipart uploads are aborted after this many days (unless a lifecycle rule says less).
    pub upload_expiry_days: u32,
    /// S3's 5 MiB minimum for all parts but the last.
    pub min_part_size: u64,
    pub commit_ms: u64,
    pub snapshot_commits: u64,
    pub snapshot_bytes: u64,
    /// Pages (4 KiB) a snapshot copies at a time; writes pause for one step.
    pub snapshot_step_pages: i32,
    /// How often an idle node checks it's still the metadata log's writer.
    pub fence_check: Duration,
    /// Background jobs; `None` = only when called.
    pub meter_interval: Option<Duration>,
    pub sweep_interval: Option<Duration>,
    pub lifecycle_interval: Option<Duration>,
    pub orphan_interval: Option<Duration>,
    pub scrub_interval: Option<Duration>,
    pub clock: Clock,
    /// Block public access everywhere (`ROLL_S3_BLOCK_PUBLIC_ACCESS`): all four S3 Block Public
    /// Access settings apply to every bucket, on top of the bucket's own.
    pub block_public_access: bool,
    /// SSE-KMS on or off (`ROLL_S3_KMS`); `None`: whatever the backend can pass through (real
    /// AWS S3 without a custom endpoint).
    pub kms: Option<bool>,
    /// The operator vouches that the backing store encrypts every object at rest
    /// (`ROLL_S3_SSE_S3_AT_REST`), so responses report SSE-S3 (`AES256`) for objects without
    /// SSE-C or SSE-KMS, as S3 does. roll doesn't encrypt the bytes itself and can't check this.
    /// `None`: only real AWS S3 (no custom endpoint), which encrypts every object since 2023.
    pub sse_s3_at_rest: Option<bool>,
    /// Copies that need a new blob (encryption changes) go in one backend copy up to this size
    /// (S3's 5 GiB CopyObject limit), part by part beyond it …
    pub max_single_copy: u64,
    /// … in parts of this size (at least `size / 10 000`).
    pub copy_part_size: u64,
    /// Derived images (image transformations) unused for this many days are dropped by the
    /// sweeper (`ROLL_S3_DERIVED_EXPIRY_DAYS`).
    pub derived_expiry_days: u32,
}

impl StoreConfig {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            region: "us-east-1".into(),
            node: "local".into(),
            recover_days_default: 7,
            quarantine: Duration::from_secs(86_400),
            orphan_min_age: Duration::from_secs(86_400),
            orphan_max_age: Duration::from_secs(7 * 86_400),
            upload_expiry_days: 7,
            min_part_size: 5 << 20,
            commit_ms: 20,
            snapshot_commits: 10_000,
            snapshot_bytes: 64 << 20,
            snapshot_step_pages: 256,
            fence_check: Duration::from_secs(5),
            meter_interval: Some(Duration::from_secs(60)),
            sweep_interval: Some(Duration::from_secs(3600)),
            lifecycle_interval: Some(Duration::from_secs(86_400)),
            orphan_interval: Some(Duration::from_secs(86_400)),
            scrub_interval: Some(Duration::from_secs(7 * 86_400)),
            clock: system_clock(),
            block_public_access: false,
            kms: None,
            sse_s3_at_rest: None,
            max_single_copy: 5 << 30,
            copy_part_size: 512 << 20,
            derived_expiry_days: 30,
        }
    }

    /// No background jobs (tests run them by hand).
    pub fn manual(mut self) -> Self {
        self.meter_interval = None;
        self.sweep_interval = None;
        self.lifecycle_interval = None;
        self.orphan_interval = None;
        self.scrub_interval = None;
        self
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct StoreStats {
    pub buckets: u64,
    pub objects: u64,
    pub bytes: u64,
    pub trash_bytes: u64,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub log: LogStats,
    pub scrub: ScrubReport,
    /// Blobs in object storage without metadata, too old to delete automatically.
    pub unexpected_orphans: u64,
}

pub struct Store {
    pub cfg: StoreConfig,
    pub(crate) log: Arc<MetaLog>,
    pub(crate) backend: Arc<dyn Backend>,
    pub meter: Meter,
    /// Blobs being uploaded: not in the metadata yet, but not orphans.
    pub(crate) inflight: Mutex<HashSet<String>>,
    /// One CompleteMultipartUpload at a time per upload (a client's retry waits for the first).
    pub(crate) completing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// When each key's `last_used_at` was last written.
    touched: Mutex<HashMap<String, i64>>,
    pub(crate) last_flush: Mutex<i64>,
    pub(crate) scrub: Mutex<ScrubReport>,
    pub(crate) unexpected_orphans: std::sync::atomic::AtomicU64,
    pub(crate) events: crate::events::EventState,
}

/// A bucket's row.
#[derive(Clone, Debug)]
pub(crate) struct BucketRow {
    pub id: String,
    pub name: String,
    pub region: String,
    pub created_at: i64,
    pub public: bool,
    pub recover_days: u32,
    pub cors: Vec<CorsRule>,
    pub lifecycle: Vec<LifecycleRule>,
    pub parent_id: Option<String>,
    pub parent_at: Option<i64>,
    pub objects: u64,
    pub bytes: u64,
    pub trash_bytes: u64,
    pub versioning: Option<String>,
    pub object_lock: Option<ObjectLockConfig>,
    pub versions: u64,
    pub version_bytes: u64,
    pub account_id: String,
}

const BUCKET_COLS: &str = "id, name, region, created_at, public, recover_days, cors, lifecycle, parent_id, parent_at, objects, bytes, trash_bytes, versioning, object_lock, versions, version_bytes, account_id";

fn bucket_row(r: &rusqlite::Row) -> rusqlite::Result<BucketRow> {
    let parse = |i: usize| -> rusqlite::Result<Option<String>> { r.get(i) };
    let cors: Option<String> = parse(6)?;
    let lifecycle: Option<String> = parse(7)?;
    let object_lock: Option<String> = parse(14)?;
    let bad = |i: usize, e: serde_json::Error| rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e));
    Ok(BucketRow {
        id: r.get(0)?,
        name: r.get(1)?,
        region: r.get(2)?,
        created_at: r.get(3)?,
        public: r.get::<_, i64>(4)? != 0,
        recover_days: r.get::<_, i64>(5)? as u32,
        cors: cors.map(|s| serde_json::from_str(&s)).transpose().map_err(|e| bad(6, e))?.unwrap_or_default(),
        lifecycle: lifecycle.map(|s| serde_json::from_str(&s)).transpose().map_err(|e| bad(7, e))?.unwrap_or_default(),
        parent_id: r.get(8)?,
        parent_at: r.get(9)?,
        objects: r.get::<_, i64>(10)?.max(0) as u64,
        bytes: r.get::<_, i64>(11)?.max(0) as u64,
        trash_bytes: r.get::<_, i64>(12)?.max(0) as u64,
        versioning: r.get(13)?,
        object_lock: object_lock.map(|s| serde_json::from_str(&s)).transpose().map_err(|e| bad(14, e))?,
        versions: r.get::<_, i64>(15)?.max(0) as u64,
        version_bytes: r.get::<_, i64>(16)?.max(0) as u64,
        account_id: r.get(17)?,
    })
}

/// The bucket `name`: within a request, the one it found by it first ([`crate::named`]).
pub(crate) fn find_bucket(c: &Connection, name: &str) -> Result<BucketRow> {
    c.prepare_cached(&format!("SELECT {BUCKET_COLS} FROM buckets WHERE name = ?1"))?
        .query_row([name], bucket_row)
        .optional()?
        .filter(|b| crate::named::is(name, &b.id))
        .ok_or_else(|| StoreError::NoSuchBucket(name.to_string()))
}

/// S3's rule for deleting a bucket: no objects, no delete markers and no noncurrent versions in
/// its view.
fn bucket_empty(c: &Connection, bucket_id: &str) -> Result<bool> {
    if c.prepare_cached("SELECT 1 FROM versions WHERE bucket_id = ?1 LIMIT 1")?.exists([bucket_id])? {
        return Ok(false);
    }
    let chain = rows::chain(c, bucket_id)?;
    Ok(rows::Merger::current(c, &chain, "", "", true).next_entry()?.is_none())
}

/// Whether any of the bucket's rows (current, noncurrent or trashed) is under Object Lock.
pub(crate) fn holds_locked(c: &Connection, bucket_id: &str, now: i64) -> Result<bool> {
    const LOCKED: &str = "bucket_id = ?1 AND (legal_hold = 1 OR (lock_mode IS NOT NULL AND lock_until > ?2))";
    Ok(c.prepare_cached(&format!(
        "SELECT 1 FROM objects WHERE {LOCKED} UNION ALL SELECT 1 FROM versions WHERE {LOCKED} UNION ALL SELECT 1 FROM trash WHERE {LOCKED} LIMIT 1"
    ))?
    .exists(params![bucket_id, now])?)
}

pub(crate) fn find_bucket_id(c: &Connection, id: &str) -> Result<Option<BucketRow>> {
    Ok(c.prepare_cached(&format!("SELECT {BUCKET_COLS} FROM buckets WHERE id = ?1"))?.query_row([id], bucket_row).optional()?)
}

pub(crate) fn bucket_view(c: &Connection, b: BucketRow) -> Result<Bucket> {
    let parent = match (&b.parent_id, b.parent_at) {
        (Some(pid), Some(at)) => {
            let name: String = c.query_row("SELECT name FROM buckets WHERE id = ?1", [pid], |r| r.get(0)).optional()?.unwrap_or_default();
            Some(ParentRef { id: pid.clone(), name, at })
        }
        _ => None,
    };
    let branches = c
        .prepare_cached("SELECT name FROM buckets WHERE parent_id = ?1 ORDER BY name")?
        .query_map([&b.id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(Bucket {
        id: b.id,
        name: b.name,
        account_id: b.account_id,
        region: b.region,
        created_at: b.created_at,
        public: b.public,
        recover_days: b.recover_days,
        cors: b.cors,
        lifecycle: b.lifecycle,
        parent,
        branches,
        objects: b.objects,
        bytes: b.bytes,
        trash_bytes: b.trash_bytes,
        versioning: b.versioning,
        object_lock: b.object_lock,
        versions: b.versions,
        version_bytes: b.version_bytes,
    })
}

pub(crate) fn key_row(r: &rusqlite::Row) -> rusqlite::Result<AccessKey> {
    let perm: String = r.get(3)?;
    let buckets: Option<String> = r.get(4)?;
    let user: Option<String> = r.get(8)?;
    Ok(AccessKey {
        id: r.get(0)?,
        secret: r.get(1)?,
        name: r.get(2)?,
        // A permission that doesn't parse is the least one; a user's key has none of its own.
        permission: Permission::parse(&perm).unwrap_or(Permission::Read),
        // A scope that doesn't parse covers nothing rather than everything.
        buckets: buckets.map(|s| serde_json::from_str(&s).unwrap_or_default()),
        created_at: r.get(5)?,
        last_used_at: r.get(6)?,
        account: r.get(7)?,
        user,
        active: r.get::<_, String>(9)? == "Active",
        session: None,
    })
}

pub(crate) const KEY_COLS: &str = "id, secret, name, permission, buckets, created_at, last_used_at, account_id, user_name, status";

pub(crate) fn insert_key(c: &Connection, k: &AccessKey) -> Result<()> {
    let buckets = k.buckets.as_ref().map(rows::json).transpose()?;
    c.execute(
        &format!("INSERT INTO keys ({KEY_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9)"),
        params![k.id, k.secret, k.name, k.permission.as_str(), buckets, k.created_at, k.account, k.user, if k.active { "Active" } else { "Inactive" }],
    )?;
    Ok(())
}

/// A standby's copy of the metadata: rebuilt from object storage without writing anything, and
/// kept current by following the log the writer commits, so taking over
/// ([`Store::take_over`]) only has to read what's new. It works in `StoreConfig::dir`, as the
/// store it may become does.
pub struct Follower {
    rec: Recovered,
    log: LogConfig,
    backend: Arc<dyn Backend>,
}

impl Follower {
    /// Rebuild the metadata from the newest snapshot and the log after it.
    pub async fn start(cfg: &StoreConfig, backend: Arc<dyn Backend>) -> Result<Follower> {
        std::fs::create_dir_all(&cfg.dir)?;
        let log = log_config(cfg);
        let rec = MetaLog::recover(&backend, &log).await?;
        Ok(Follower { rec, log, backend })
    }

    /// Apply what the writer committed since the last call: one GET when nothing is new.
    /// `check` also looks at the pruned mark, gaps and new snapshots (a few more requests; do it
    /// now and then). Returns how many entries were applied. After an error, start again.
    pub async fn poll(&mut self, check: bool) -> Result<u64> {
        MetaLog::follow(&self.backend, &self.log, &mut self.rec, check).await
    }

    /// The last log entry applied.
    pub fn seq(&self) -> u64 {
        self.rec.last
    }

    /// Read the copy (tests: what a standby has).
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.rec.db.read(f)
    }
}

fn log_config(cfg: &StoreConfig) -> LogConfig {
    LogConfig {
        prefix: "s3/meta".into(),
        dir: cfg.dir.clone(),
        node: cfg.node.clone(),
        commit_ms: cfg.commit_ms,
        snapshot_commits: cfg.snapshot_commits,
        snapshot_bytes: cfg.snapshot_bytes,
        snapshot_step_pages: cfg.snapshot_step_pages,
        fence_check_ms: cfg.fence_check.as_millis() as u64,
    }
}

impl Store {
    /// Rebuild the metadata from object storage, take over writing it, and start the
    /// background jobs.
    pub async fn open(cfg: StoreConfig, backend: Arc<dyn Backend>) -> Result<Arc<Self>> {
        Self::take_over(cfg, backend, None).await
    }

    /// [`Store::open`] from a standby's copy: bring it up to the end of the log (or, if that
    /// fails, rebuild from a snapshot), then take over writing the log. Any previous writer's
    /// next commit fails, and it fences itself.
    pub async fn take_over(cfg: StoreConfig, backend: Arc<dyn Backend>, follower: Option<Follower>) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&cfg.dir)?;
        let log_cfg = log_config(&cfg);
        let rec = match follower {
            Some(mut f) => match MetaLog::follow(&backend, &log_cfg, &mut f.rec, true).await {
                Ok(_) => Some(f.rec),
                Err(e) => {
                    tracing::warn!(error = %e, "the standby's metadata can't be brought up to date; rebuilding it from object storage");
                    None
                }
            },
            None => None,
        };
        let rec = match rec {
            Some(r) => r,
            None => MetaLog::recover(&backend, &log_cfg).await?,
        };
        let log = MetaLog::take_over(backend.clone(), log_cfg, rec).await?;
        let now = (cfg.clock)();
        let scrub = log.db.read(|c| {
            let v: Option<String> = c.query_row("SELECT v FROM state WHERE k = 'scrub'", [], |r| r.get(0)).optional()?;
            Ok(v.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default())
        })?;
        let store = Arc::new(Self {
            cfg,
            log,
            backend,
            meter: Meter::default(),
            inflight: Mutex::new(HashSet::new()),
            completing: Mutex::new(HashMap::new()),
            touched: Mutex::new(HashMap::new()),
            last_flush: Mutex::new(now),
            scrub: Mutex::new(scrub),
            unexpected_orphans: Default::default(),
            events: Default::default(),
        });
        store.ensure_upload_key().await?;
        store.ensure_owner().await?;
        store.ensure_default_account().await?;
        store.load_event_state()?;
        crate::sends::tie_sends(&store).await?;
        store.start_jobs();
        Ok(store)
    }

    pub fn now(&self) -> i64 {
        (self.cfg.clock)()
    }

    pub fn backend(&self) -> &Arc<dyn Backend> {
        &self.backend
    }

    pub fn describe(&self) -> String {
        self.backend.describe()
    }

    /// Flush the meter, commit everything and stop. Every call after this fails.
    pub async fn close(&self) {
        if let Err(e) = self.flush_meter() {
            tracing::warn!(error = %e, "flushing storage usage at close failed");
        }
        self.log.close(false).await;
    }

    /// [`Store::close`] for another node to take over next: the log's last entry from this
    /// writer says so. True if everything written was committed.
    pub async fn hand_off(&self) -> bool {
        if let Err(e) = self.flush_meter() {
            tracing::warn!(error = %e, "flushing storage usage at handoff failed");
        }
        self.log.close(true).await
    }

    /// Whether the store still serves (not closed, fenced or failed).
    pub fn is_open(&self) -> bool {
        self.log.check_open().is_ok()
    }

    /// Take a metadata snapshot now (normally they happen as the log grows).
    pub async fn snapshot_now(&self) -> Result<u64> {
        self.log.snapshot_now().await
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.log.check_open()?;
        self.log.db.read(f)
    }

    /// A durable write: returns once it's in object storage.
    pub(crate) async fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.log.check_open()?;
        let (out, batch) = self.log.db.write(|tx| f(tx))?;
        self.log.wait(batch).await?;
        Ok(out)
    }

    /// A write that may be lost in a crash (metering, key usage times): committed with the
    /// next group, without waiting.
    pub(crate) fn write_relaxed<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.log.check_open()?;
        let (out, _) = self.log.db.write(|tx| f(tx))?;
        self.log.kick();
        Ok(out)
    }

    pub fn stats(&self) -> Result<StoreStats> {
        let (buckets, objects, bytes, trash_bytes, blobs, blob_bytes) = self.read(|c| {
            Ok(c.query_row(
                "SELECT (SELECT count(*) FROM buckets), (SELECT coalesce(sum(objects), 0) FROM buckets), (SELECT coalesce(sum(bytes), 0) FROM buckets),
                        (SELECT coalesce(sum(trash_bytes), 0) FROM buckets), (SELECT count(*) FROM blobs), (SELECT coalesce(sum(size), 0) FROM blobs)",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?)),
            )?)
        })?;
        Ok(StoreStats {
            buckets: buckets as u64,
            objects: objects as u64,
            bytes: bytes as u64,
            trash_bytes: trash_bytes as u64,
            blobs: blobs as u64,
            blob_bytes: blob_bytes as u64,
            log: self.log.stats(),
            scrub: self.scrub.lock().unwrap().clone(),
            unexpected_orphans: self.unexpected_orphans.load(std::sync::atomic::Ordering::Relaxed),
        })
    }

    // ---- Buckets ----

    /// A new bucket of the default account.
    pub async fn create_bucket(&self, name: &str, opts: BucketOptions) -> Result<Bucket> {
        self.create_bucket_in(&self.default_account_id(), name, opts).await
    }

    /// A new bucket owned by `account`. Names are unique across the deployment:
    /// `BucketExists` whoever owns the one there is.
    pub async fn create_bucket_in(&self, account: &str, name: &str, opts: BucketOptions) -> Result<Bucket> {
        // A directory bucket (S3 Express) by its name: no versioning, so no Object Lock.
        let directory = crate::express::is_directory_bucket(name);
        validate::new_bucket_name(name, account == self.default_account_id())?;
        if directory {
            crate::express::validate_name(name)?;
            if opts.object_lock == Some(true) {
                return Err(StoreError::InvalidArgument("directory buckets don't support Object Lock".into()));
            }
        } else {
            validate::bucket_name(name)?;
        }
        let recover_days = opts.recover_days.unwrap_or(self.cfg.recover_days_default);
        validate::recover_days(recover_days)?;
        let now = self.now();
        let id = ids::bucket_id();
        let region = self.cfg.region.clone();
        let public = opts.public.unwrap_or(false);
        if public && self.cfg.block_public_access {
            return Err(StoreError::InvalidArgument(format!("bucket {name} can't be made public: public access is blocked for this deployment")));
        }
        // Object Lock needs versioning, so it turns it on.
        let locked = opts.object_lock.unwrap_or(false);
        let (versioning, lock) = if locked { (Some("Enabled"), Some(rows::json(&ObjectLockConfig::default())?)) } else { (None, None) };
        self.write(|c| {
            if crate::accounts::find(c, account)?.is_none() {
                return Err(StoreError::NotFound(format!("no account {account}")));
            }
            if c.query_row("SELECT 1 FROM buckets WHERE name = ?1", [name], |_| Ok(())).optional()?.is_some() {
                return Err(StoreError::BucketExists(name.to_string()));
            }
            c.execute(
                &format!("INSERT INTO buckets ({BUCKET_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL, NULL, 0, 0, 0, ?7, ?8, 0, 0, ?9)"),
                params![id, name, region, now, public as i64, recover_days as i64, versioning, lock, account],
            )?;
            crate::named::made(name, &id);
            Ok(())
        })
        .await?;
        self.bucket(name)
    }

    pub fn bucket(&self, name: &str) -> Result<Bucket> {
        self.read(|c| bucket_view(c, find_bucket(c, name)?))
    }

    pub fn bucket_by_id(&self, id: &str) -> Result<Option<Bucket>> {
        self.read(|c| find_bucket_id(c, id)?.map(|b| bucket_view(c, b)).transpose())
    }

    /// Every bucket of every account.
    pub fn buckets(&self) -> Result<Vec<Bucket>> {
        self.read(|c| {
            let rows = c.prepare(&format!("SELECT {BUCKET_COLS} FROM buckets ORDER BY name"))?.query_map([], bucket_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(|b| bucket_view(c, b)).collect()
        })
    }

    /// The buckets `account` owns, in name order.
    pub fn buckets_of(&self, account: &str) -> Result<Vec<Bucket>> {
        self.read(|c| {
            let rows = c.prepare(&format!("SELECT {BUCKET_COLS} FROM buckets WHERE account_id = ?1 ORDER BY name"))?.query_map([account], bucket_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(|b| bucket_view(c, b)).collect()
        })
    }

    pub async fn update_bucket(&self, name: &str, mut u: BucketUpdate) -> Result<Bucket> {
        if let Some(d) = u.recover_days {
            validate::recover_days(d)?;
        }
        if let Some(r) = &u.cors {
            validate::cors(r)?;
        }
        if let Some(r) = u.lifecycle.as_mut() {
            validate::lifecycle(r)?;
        }
        if let Some(v) = &u.versioning
            && v != "Enabled"
            && v != "Suspended"
        {
            return Err(StoreError::InvalidArgument("versioning is Enabled or Suspended".into()));
        }
        if u.versioning.is_some() && crate::express::is_directory_bucket(name) {
            return Err(StoreError::InvalidRequest("directory buckets don't support versioning".into()));
        }
        self.write(|c| {
            let b = find_bucket(c, name)?;
            if let Some(v) = &u.versioning {
                if v == "Suspended" && b.object_lock.is_some() {
                    return Err(StoreError::InvalidBucketState("An Object Lock configuration is present on this bucket, so the versioning state cannot be changed.".into()));
                }
                c.execute("UPDATE buckets SET versioning = ?2 WHERE id = ?1", params![b.id, v])?;
            }
            if let Some(p) = u.public {
                if p {
                    crate::config::check_may_be_public(c, &b.id, name, self.cfg.block_public_access)?;
                }
                if b.public && !p {
                    crate::cdn::purge_bucket(c, &b, self.now())?;
                }
                c.execute("UPDATE buckets SET public = ?2 WHERE id = ?1", params![b.id, p as i64])?;
            }
            if let Some(d) = u.recover_days {
                c.execute("UPDATE buckets SET recover_days = ?2 WHERE id = ?1", params![b.id, d as i64])?;
            }
            if let Some(r) = &u.cors {
                let v = if r.is_empty() { None } else { Some(rows::json(r)?) };
                c.execute("UPDATE buckets SET cors = ?2 WHERE id = ?1", params![b.id, v])?;
            }
            if let Some(r) = &u.lifecycle {
                let v = if r.is_empty() { None } else { Some(rows::json(r)?) };
                c.execute("UPDATE buckets SET lifecycle = ?2 WHERE id = ?1", params![b.id, v])?;
            }
            Ok(())
        })
        .await?;
        self.bucket(name)
    }

    /// A new bucket that sees `parent`'s objects as of now (copy-on-write; nothing is copied). A
    /// parent with a policy is refused: what that denies has to hold for the branch too
    /// ([`Store::branch_bucket_as`]).
    pub async fn branch_bucket(&self, parent: &str, name: &str) -> Result<Bucket> {
        self.branch_bucket_as(parent, name, &|_| Err(format!("bucket {parent} has a policy, and nobody said what of it holds for a branch"))).await
    }

    /// [`Store::branch_bucket`], of a parent that may have a policy: `denies` answers what that
    /// denies, written for the branch (`None`: nothing), which is the branch's policy. Such a
    /// branch starts private, also when its parent is public.
    pub async fn branch_bucket_as(&self, parent: &str, name: &str, denies: &(dyn Fn(&str) -> std::result::Result<Option<String>, String> + Sync)) -> Result<Bucket> {
        // A branch is its parent's account's.
        validate::new_bucket_name(name, self.bucket(parent)?.account_id == self.default_account_id())?;
        // A branch of a directory bucket is a directory bucket, and only theirs are.
        match (crate::express::is_directory_bucket(parent), crate::express::is_directory_bucket(name)) {
            (true, true) => crate::express::validate_name(name)?,
            (false, false) => validate::bucket_name(name)?,
            (true, false) => return Err(StoreError::InvalidBucketName(format!("{name:?}: a branch of a directory bucket is named like one (<base>--<zone id>--x-s3)"))),
            (false, true) => return Err(StoreError::InvalidBucketName(format!("{name:?}: only a directory bucket's branches have directory bucket names"))),
        }
        let now = self.now();
        let id = ids::bucket_id();
        self.write(|c| {
            let p = find_bucket(c, parent)?;
            if c.query_row("SELECT 1 FROM buckets WHERE name = ?1", [name], |_| Ok(())).optional()?.is_some() {
                return Err(StoreError::BucketExists(name.to_string()));
            }
            let policy = crate::config::bucket_config_row(c, &p.id, crate::config::kind::POLICY, "")?;
            let denied = policy.as_deref().map(denies).transpose().map_err(StoreError::InvalidRequest)?.flatten();
            c.execute(
                &format!(
                    "INSERT INTO buckets ({BUCKET_COLS}) SELECT ?1, ?2, region, ?3, public AND ?5, recover_days, cors, lifecycle, id, ?3, 0, 0, 0, versioning, object_lock, 0, 0, account_id FROM buckets WHERE id = ?4"
                ),
                params![id, name, now, p.id, policy.is_none()],
            )?;
            crate::config::copy_bucket_config(c, &p.id, &id, denied.as_deref())?;
            crate::named::made(name, &id);
            Ok(())
        })
        .await?;
        self.bucket(name)
    }

    /// Delete a bucket. Without `force` its view must be empty (S3's rule); with it, every
    /// object (and the trash) goes. Buckets with branches can't be deleted.
    pub async fn delete_bucket(&self, name: &str, force: bool) -> Result<()> {
        self.delete_bucket_with(name, force, &[]).await.map(drop)
    }

    /// [`Store::delete_bucket`], and its own account's access points that `with` names, in the same write as the bucket. Any other
    /// keeps it. Says which went.
    pub async fn delete_bucket_with(&self, name: &str, force: bool, with: &[crate::Attached]) -> Result<Vec<crate::Attached>> {
        let b = self.read(|c| find_bucket(c, name))?;
        if !self.read(|c| rows::children(c, &b.id))?.is_empty() {
            return Err(StoreError::BucketHasBranches(name.to_string()));
        }
        if !force && !self.read(|c| bucket_empty(c, &b.id))? {
            return Err(StoreError::BucketNotEmpty(name.to_string()));
        }
        // Versions under Object Lock (retention or legal hold) are never deleted, so neither is
        // their bucket. Checked up front, and again for every row deleted below.
        let now = self.now();
        if self.read(|c| holds_locked(c, &b.id, now))? {
            return Err(StoreError::ObjectLocked(format!("bucket {name} holds versions under Object Lock")));
        }
        self.read(|c| crate::access_points::going(c, &b.account_id, &b.name, with))?;
        // Uploads first (each aborts its backend upload), then rows in batches, then the bucket.
        loop {
            let uploads: Vec<String> = self.read(|c| {
                Ok(c.prepare("SELECT id FROM uploads WHERE bucket_id = ?1 LIMIT 1000")?.query_map([&b.id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
            })?;
            if uploads.is_empty() {
                break;
            }
            for u in uploads {
                match self.abort_upload(&u).await {
                    Ok(()) | Err(StoreError::NoSuchUpload(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        // Without `force` everything goes in one transaction that checks the view is empty
        // first: a write may have landed since the check above, and it must not be deleted
        // along with the bucket. (Its own rows are then only tombstones, which are small.)
        let batch: i64 = if force { 1000 } else { i64::MAX };
        let locked = || StoreError::ObjectLocked(format!("bucket {name} holds versions under Object Lock"));
        loop {
            let done = self
                .write(|c| {
                    if !rows::children(c, &b.id)?.is_empty() {
                        return Err(StoreError::BucketHasBranches(name.to_string()));
                    }
                    if !force && !bucket_empty(c, &b.id)? {
                        return Err(StoreError::BucketNotEmpty(name.to_string()));
                    }
                    let points = crate::access_points::going(c, &b.account_id, &b.name, with)?;
                    let own = c
                        .prepare(&format!("SELECT {} FROM objects WHERE bucket_id = ?1 LIMIT ?2", rows::COLS))?
                        .query_map(params![&b.id, batch], |r| rows::row_at(r, 0))?
                        .collect::<rusqlite::Result<Vec<Row>>>()?;
                    for r in &own {
                        if r.lock.locked(now) {
                            return Err(locked());
                        }
                        rows::delete_own_row(c, &b.id, &r.key)?;
                        if let Some(blob) = &r.blob_id {
                            rows::add_ref(c, blob, -1, now)?;
                        }
                    }
                    let versions = c
                        .prepare(&format!("SELECT {} FROM versions WHERE bucket_id = ?1 LIMIT ?2", rows::COLS))?
                        .query_map(params![&b.id, batch], |r| rows::row_at(r, 0))?
                        .collect::<rusqlite::Result<Vec<Row>>>()?;
                    for r in &versions {
                        if r.lock.locked(now) {
                            return Err(locked());
                        }
                        rows::version_delete(c, &b.id, r)?;
                        if let Some(blob) = &r.blob_id {
                            rows::add_ref(c, blob, -1, now)?;
                        }
                    }
                    let trash = c
                        .prepare("SELECT key, deleted_at, blob_id, size, legal_hold, lock_mode, lock_until FROM trash WHERE bucket_id = ?1 LIMIT ?2")?
                        .query_map(params![&b.id, batch], |r| {
                            let lock = ObjectLock { legal_hold: r.get::<_, Option<i64>>(4)?.map(|v| v != 0), mode: r.get(5)?, retain_until: r.get(6)? };
                            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, lock))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for (key, at, blob, size, lock) in &trash {
                        if lock.locked(now) {
                            return Err(locked());
                        }
                        rows::trash_delete(c, &b.id, key, *at, *size as u64)?;
                        rows::add_ref(c, blob, -1, now)?;
                    }
                    if (own.is_empty() && versions.is_empty() && trash.is_empty()) || !force {
                        let uploads: i64 = c.query_row("SELECT count(*) FROM uploads WHERE bucket_id = ?1", [&b.id], |r| r.get(0))?;
                        if uploads > 0 {
                            return Err(StoreError::Unavailable("uploads started while the bucket was being deleted; retry".into()));
                        }
                        crate::cdn::purge_bucket(c, &b, now)?;
                        crate::config::drop_bucket_config(c, &b.id)?;
                        crate::access_points::delete(c, &b.account_id, &points)?;
                        c.execute("DELETE FROM buckets WHERE id = ?1", [&b.id])?;
                        return Ok(Some(points));
                    }
                    Ok(None)
                })
                .await?;
            if let Some(points) = done {
                return Ok(points);
            }
        }
    }

    // ---- Keys ----

    /// A new access key of the default account; the secret is only ever returned here.
    pub async fn create_key(&self, name: &str, permission: Permission, buckets: Option<Vec<String>>) -> Result<AccessKey> {
        self.create_key_in(&self.default_account_id(), name, permission, buckets).await
    }

    /// A new account key (a roll permission level, optionally scoped to buckets) of `account`.
    pub async fn create_key_in(&self, account: &str, name: &str, permission: Permission, buckets: Option<Vec<String>>) -> Result<AccessKey> {
        if name.is_empty() || name.len() > 128 {
            return Err(StoreError::InvalidArgument("key names are 1-128 characters".into()));
        }
        let key = AccessKey {
            id: ids::access_key_id(),
            secret: ids::secret_key(),
            name: name.to_string(),
            permission,
            buckets,
            created_at: self.now(),
            last_used_at: None,
            account: account.to_string(),
            user: None,
            active: true,
            session: None,
        };
        let k = key.clone();
        self.write(move |c| {
            if crate::accounts::find(c, &k.account)?.is_none() {
                return Err(StoreError::NotFound(format!("no account {}", k.account)));
            }
            insert_key(c, &k)
        })
        .await?;
        Ok(key)
    }

    /// Make sure an admin key with this id and secret exists in the default account
    /// (`ROLL_S3_ACCESS_KEY`).
    pub async fn ensure_key(&self, id: &str, secret: &str, name: &str) -> Result<AccessKey> {
        self.ensure_key_in(&self.default_account_id(), id, secret, name).await
    }

    /// Make sure `account` has an admin key (its root) with this id and secret.
    pub async fn ensure_key_in(&self, account: &str, id: &str, secret: &str, name: &str) -> Result<AccessKey> {
        if id.len() < 3 || id.len() > 128 || secret.len() < 8 {
            return Err(StoreError::InvalidArgument("access key ids are 3-128 characters, secrets at least 8".into()));
        }
        let now = self.now();
        self.write(|c| {
            if crate::accounts::find(c, account)?.is_none() {
                return Err(StoreError::NotFound(format!("no account {account}")));
            }
            if let Some(other) = c.prepare_cached("SELECT account_id FROM keys WHERE id = ?1")?.query_row([id], |r| r.get::<_, String>(0)).optional()?
                && other != account
            {
                return Err(StoreError::Conflict(format!("access key {id} belongs to another account")));
            }
            c.execute(
                &format!(
                    "INSERT INTO keys ({KEY_COLS}) VALUES (?1, ?2, ?3, 'admin', NULL, ?4, NULL, ?5, NULL, 'Active')
                     ON CONFLICT (id) DO UPDATE SET secret = excluded.secret, permission = 'admin', buckets = NULL, user_name = NULL, status = 'Active'"
                ),
                params![id, secret, name, now, account],
            )?;
            Ok(())
        })
        .await?;
        self.access_key(id)?.ok_or_else(|| StoreError::internal("key vanished"))
    }

    /// Every key of every account.
    pub fn keys(&self) -> Result<Vec<AccessKey>> {
        self.read(|c| Ok(c.prepare(&format!("SELECT {KEY_COLS} FROM keys ORDER BY created_at, id"))?.query_map([], key_row)?.collect::<rusqlite::Result<Vec<_>>>()?))
    }

    /// The keys of `account` (account keys and its IAM users' keys).
    pub fn keys_of(&self, account: &str) -> Result<Vec<AccessKey>> {
        self.read(|c| Ok(c.prepare(&format!("SELECT {KEY_COLS} FROM keys WHERE account_id = ?1 ORDER BY created_at, id"))?.query_map([account], key_row)?.collect::<rusqlite::Result<Vec<_>>>()?))
    }

    /// The key (with its secret) for request signing.
    pub fn access_key(&self, id: &str) -> Result<Option<AccessKey>> {
        self.read(|c| Ok(c.prepare_cached(&format!("SELECT {KEY_COLS} FROM keys WHERE id = ?1"))?.query_row([id], key_row).optional()?))
    }

    /// Activate or deactivate a key (IAM's `UpdateAccessKey`). An inactive key doesn't
    /// authenticate.
    pub async fn set_key_active(&self, id: &str, active: bool) -> Result<()> {
        let n = self.write(|c| Ok(c.execute("UPDATE keys SET status = ?2 WHERE id = ?1", params![id, if active { "Active" } else { "Inactive" }])?)).await?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("no access key {id}")));
        }
        Ok(())
    }

    pub async fn delete_key(&self, id: &str) -> Result<()> {
        let n = self.write(|c| Ok(c.execute("DELETE FROM keys WHERE id = ?1", [id])?)).await?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("no access key {id}")));
        }
        Ok(())
    }

    /// Note that a key was used (written at most hourly per key, not waited for).
    pub fn touch_key(&self, id: &str) {
        let now = self.now();
        {
            let mut t = self.touched.lock().unwrap();
            if t.get(id).is_some_and(|at| now - at < 3_600_000) {
                return;
            }
            t.insert(id.to_string(), now);
        }
        if let Err(e) = self.write_relaxed(|c| Ok(c.execute("UPDATE keys SET last_used_at = ?2 WHERE id = ?1", params![id, now])?)) {
            tracing::debug!(error = %e, "recording key use failed");
        }
    }

    // ---- Usage ----

    /// Move the meter's counters into `usage`, and add stored bytes × elapsed time for every
    /// bucket.
    pub fn flush_meter(&self) -> Result<()> {
        let now = self.now();
        let taken = self.meter.take();
        let paid = self.meter.take_paid();
        let elapsed = {
            let mut last = self.last_flush.lock().unwrap();
            let e = (now - *last).max(0);
            *last = now;
            e
        };
        let day = ids::day_of(now);
        let result = self.write_relaxed(|c| {
            let sizes: Vec<(String, i64)> =
                c.prepare("SELECT id, bytes + trash_bytes + version_bytes FROM buckets")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let known: HashSet<&str> = sizes.iter().map(|(id, _)| id.as_str()).collect();
            let mut st = c.prepare_cached(
                "INSERT INTO usage (bucket_id, day, class_a, class_b, bytes_in, egress_internet, egress_internal, byte_ms, egress_cdn_origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (bucket_id, day) DO UPDATE SET class_a = class_a + excluded.class_a, class_b = class_b + excluded.class_b,
                   bytes_in = bytes_in + excluded.bytes_in, egress_internet = egress_internet + excluded.egress_internet,
                   egress_internal = egress_internal + excluded.egress_internal, byte_ms = byte_ms + excluded.byte_ms,
                   egress_cdn_origin = egress_cdn_origin + excluded.egress_cdn_origin",
            )?;
            for (id, bytes) in &sizes {
                let t = taken.get(id).cloned().unwrap_or_default();
                let byte_ms = *bytes as f64 * elapsed as f64;
                if byte_ms == 0.0 && t == Default::default() {
                    continue;
                }
                st.execute(params![id, day, t.class_a as i64, t.class_b as i64, t.bytes_in as i64, t.egress_internet as i64, t.egress_internal as i64, byte_ms, t.egress_cdn_origin as i64])?;
            }
            // Requests to buckets deleted meanwhile still count.
            for (id, t) in &taken {
                if !known.contains(id.as_str()) {
                    st.execute(params![id, day, t.class_a as i64, t.class_b as i64, t.bytes_in as i64, t.egress_internet as i64, t.egress_internal as i64, 0.0, t.egress_cdn_origin as i64])?;
                }
            }
            let mut st = c.prepare_cached(
                "INSERT INTO usage_payer (account_id, bucket_id, day, class_a, class_b, egress_internet, egress_internal) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (account_id, bucket_id, day) DO UPDATE SET class_a = class_a + excluded.class_a, class_b = class_b + excluded.class_b,
                   egress_internet = egress_internet + excluded.egress_internet, egress_internal = egress_internal + excluded.egress_internal",
            )?;
            for ((payer, bucket), t) in &paid {
                st.execute(params![payer, bucket, day, t.class_a as i64, t.class_b as i64, t.egress_internet as i64, t.egress_internal as i64])?;
            }
            Ok(())
        });
        if let Err(e) = result {
            self.meter.restore(taken);
            self.meter.restore_paid(paid);
            return Err(e);
        }
        Ok(())
    }

    /// Requests and egress billed to requesters (Requester Pays) from `since_day` on: what
    /// `payer` was charged (on any account's buckets), or what was charged to others on
    /// `bucket_id`, or everything.
    pub fn usage_paid(&self, payer: Option<&str>, bucket_id: Option<&str>, since_day: &str) -> Result<Vec<PaidUsageDay>> {
        self.read(|c| {
            let rows = c
                .prepare_cached(
                    "SELECT account_id, bucket_id, day, class_a, class_b, egress_internet, egress_internal FROM usage_payer
                     WHERE day >= ?1 AND (?2 IS NULL OR account_id = ?2) AND (?3 IS NULL OR bucket_id = ?3) ORDER BY day, account_id, bucket_id",
                )?
                .query_map(params![since_day, payer, bucket_id], |r| {
                    Ok(PaidUsageDay {
                        payer: r.get(0)?,
                        bucket_id: r.get(1)?,
                        day: r.get(2)?,
                        class_a: r.get::<_, i64>(3)? as u64,
                        class_b: r.get::<_, i64>(4)? as u64,
                        egress_internet: r.get::<_, i64>(5)? as u64,
                        egress_internal: r.get::<_, i64>(6)? as u64,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Metered days from `since_day` (`YYYY-MM-DD`) on, of one bucket or all.
    pub fn usage(&self, bucket_id: Option<&str>, since_day: &str) -> Result<Vec<UsageDay>> {
        self.read(|c| {
            let map = |r: &rusqlite::Row| {
                Ok(UsageDay {
                    bucket_id: r.get(0)?,
                    day: r.get(1)?,
                    class_a: r.get::<_, i64>(2)? as u64,
                    class_b: r.get::<_, i64>(3)? as u64,
                    bytes_in: r.get::<_, i64>(4)? as u64,
                    egress_internet: r.get::<_, i64>(5)? as u64,
                    egress_internal: r.get::<_, i64>(6)? as u64,
                    byte_ms: r.get(7)?,
                    egress_cached: r.get::<_, i64>(8)? as u64,
                    egress_cdn_origin: r.get::<_, i64>(9)? as u64,
                })
            };
            const Q: &str = "SELECT bucket_id, day, class_a, class_b, bytes_in, egress_internet, egress_internal, byte_ms, egress_cached, egress_cdn_origin FROM usage";
            let rows = match bucket_id {
                Some(b) => c.prepare(&format!("{Q} WHERE bucket_id = ?1 AND day >= ?2 ORDER BY day"))?.query_map(params![b, since_day], map)?.collect::<rusqlite::Result<Vec<_>>>()?,
                None => c.prepare(&format!("{Q} WHERE day >= ?1 ORDER BY day, bucket_id"))?.query_map([since_day], map)?.collect::<rusqlite::Result<Vec<_>>>()?,
            };
            Ok(rows)
        })
    }

    // ---- Blobs ----

    /// A fresh blob id, registered as in flight until [`Self::release_blob`] (commits do it).
    pub fn new_blob(&self) -> String {
        let id = ids::blob_id();
        self.inflight.lock().unwrap().insert(id.clone());
        id
    }

    /// The blob is committed (or discarded): it's no longer in flight.
    pub fn release_blob(&self, blob: &str) {
        self.inflight.lock().unwrap().remove(blob);
    }

    /// Mark `blob` in flight until the guard drops, whichever way the caller exits (an error,
    /// or its future dropped by a client that went away). Releasing never deletes anything:
    /// a blob that didn't get committed is left to the orphan scan.
    pub(crate) fn inflight_guard(&self, blob: &str) -> Inflight<'_> {
        self.inflight.lock().unwrap().insert(blob.to_string());
        Inflight { store: self, blob: blob.to_string() }
    }

    /// Whether the metadata knows `blob` (committed, in the trash, or quarantined).
    pub(crate) fn blob_committed(&self, blob: &str) -> Result<bool> {
        self.log.db.read(|c| Ok(c.query_row("SELECT 1 FROM blobs WHERE id = ?1", [blob], |_| Ok(())).optional()?.is_some()))
    }

    /// Upload a new object's bytes (the blob from [`Self::new_blob`]); commit it with
    /// [`Self::commit_put`].
    pub async fn put_blob(&self, blob: &str, bucket_id: &str, key: &str, body: ByteStream, len: u64, content_type: Option<&str>) -> Result<Uploaded> {
        self.put_blob_sse(blob, bucket_id, key, body, len, content_type, None).await
    }

    /// [`Self::put_blob`] with server-side encryption; commit it with
    /// [`Self::commit_put_sse`]. Reads the metadata before its first wait only: it may move while the bytes arrive.
    #[allow(clippy::too_many_arguments)]
    pub async fn put_blob_sse(&self, blob: &str, bucket_id: &str, key: &str, body: ByteStream, len: u64, content_type: Option<&str>, sse: Option<&crate::backend::BlobSse>) -> Result<Uploaded> {
        if let Err(e) = self.check_sse_supported(sse) {
            self.release_blob(blob);
            return Err(e);
        }
        let attrs = BlobAttrs { bucket_id: bucket_id.to_string(), key: key.to_string(), content_type: content_type.map(str::to_string), sse: sse.cloned() };
        match self.backend.put(&ids::blob_key(blob), body, len, &attrs).await {
            Ok(u) => Ok(u),
            Err(e) => {
                self.release_blob(blob);
                Err(e.into())
            }
        }
    }

    /// Delete an uploaded blob that was never committed. A blob the metadata knows (an object,
    /// the trash, quarantine or an upload references it) is never deleted here, whatever the
    /// caller thinks: it's left to the sweeper and the orphan scan.
    pub async fn discard_blob(&self, blob: &str) {
        let known = self.log.db.read(|c| {
            Ok(c.query_row("SELECT 1 FROM blobs WHERE id = ?1 UNION ALL SELECT 1 FROM uploads WHERE blob_id = ?1 LIMIT 1", [blob], |_| Ok(())).optional()?.is_some())
        });
        if !matches!(known, Ok(false)) {
            tracing::error!(blob, "not discarding a blob the metadata references");
            self.release_blob(blob);
            return;
        }
        if let Err(e) = self.backend.delete(&ids::blob_key(blob)).await {
            tracing::warn!(error = %e, blob, "discarding an uncommitted blob failed; the orphan scan will");
        }
        self.release_blob(blob);
    }

    /// An object's bytes (or `range` of them, clamped to its size), and how many there are.
    pub async fn open_blob(&self, meta: &ObjectMeta, range: Option<std::ops::Range<u64>>) -> Result<(u64, ByteStream)> {
        self.open_blob_sse(meta, range, None).await
    }

    /// [`Self::open_blob`] with the request's SSE-C key: an SSE-C object can only be read with
    /// its own key (`InvalidArgument` otherwise).
    pub async fn open_blob_sse(&self, meta: &ObjectMeta, range: Option<std::ops::Range<u64>>, sse: Option<&crate::backend::BlobSse>) -> Result<(u64, ByteStream)> {
        self.blob_reader(meta, self.blob_encryption(&meta.blob_id)?.as_ref(), sse)?.open(range).await
    }

    /// What an answer reads an object's bytes with, as often as it needs to. `enc`: how its blob is encrypted
    /// ([`Self::get_version_encryption`]); `sse`: the request's SSE-C key, as [`Self::open_blob_sse`] takes it.
    pub fn blob_reader(&self, meta: &ObjectMeta, enc: Option<&crate::sse::Encryption>, sse: Option<&crate::backend::BlobSse>) -> Result<BlobReader> {
        let sse = crate::sse::key_for(enc, sse, &meta.key)?;
        Ok(BlobReader { backend: self.backend.clone(), blob: meta.blob_id.clone(), key: meta.key.clone(), sse })
    }
}

/// An object's bytes, read from object storage alone: everything the metadata says of them is in here. A blob never
/// changes, and one that nothing references any more stays for [`StoreConfig::quarantine`].
#[derive(Clone)]
pub struct BlobReader {
    backend: Arc<dyn Backend>,
    blob: String,
    /// The object's (for errors).
    key: String,
    sse: Option<crate::backend::BlobSse>,
}

impl BlobReader {
    /// The bytes (or `range` of them, clamped to the blob's size), and how many there are.
    pub async fn open(&self, range: Option<std::ops::Range<u64>>) -> Result<(u64, ByteStream)> {
        match self.backend.get_blob(&ids::blob_key(&self.blob), range, self.sse.as_ref()).await? {
            Some(x) => Ok(x),
            None => {
                tracing::error!(blob = self.blob, key = self.key, "blob missing from object storage");
                Err(StoreError::internal(format!("the data of {} is missing from object storage", self.key)))
            }
        }
    }
}

/// See [`Store::inflight_guard`].
pub(crate) struct Inflight<'a> {
    store: &'a Store,
    blob: String,
}

impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        self.store.release_blob(&self.blob);
    }
}

/// Run `f` every `every` while the store is alive.
pub(crate) fn every<F, Fut>(store: &Arc<Store>, every: Option<Duration>, what: &'static str, f: F)
where
    F: Fn(Arc<Store>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<()>> + Send,
{
    let Some(every) = every else { return };
    let weak = Arc::downgrade(store);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let Some(store) = weak.upgrade() else { return };
            if store.log.check_open().is_err() {
                return;
            }
            if let Err(e) = f(store).await {
                tracing::warn!(error = %e, job = what, "storage background job failed");
            }
        }
    });
}
