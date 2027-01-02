//! The durable event outbox behind event notifications and replication, the notification and
//! replication configurations, and each version's replication status.
//!
//! - **Atomic.** Every change S3 can notify about records its events in the *same* metadata
//!   transaction as the change ([`emit`]): an event exists if and only if its write committed.
//!   A write that fails or is fenced rolls its events back with it, and a committed one's
//!   events survive restarts and recovery like any other row.
//! - **Free when unused.** [`emit`] looks up the bucket's notification and replication
//!   configurations (one primary-key read) and writes nothing unless one of them matches.
//! - **One row per delivery.** A change matching two destinations is two rows, retried on their
//!   own. Rows share the change's sequencer (S3's `sequencer`: monotonic, never reused, so a
//!   key's events compare in order), and a row is only handed out once every older row for the
//!   same destination and key is gone, so each destination sees a key's events in order.
//! - **Only durable rows go out.** [`Store::due_events`] waits until everything it read is in
//!   object storage, so an event is never delivered for a write that wasn't acknowledged.
//! - **At least once.** Delivered rows are deleted with relaxed writes: a crash may redeliver,
//!   never lose. Rows that keep failing past the retention window are dropped by the dispatcher
//!   (counted and logged).
//! - **Replication** rows are applied by [`Store::replicate`] in one durable transaction that
//!   also deletes the row, so a replica is written exactly once.
//!
//! The dispatcher itself (delivery, retries, the S3 event JSON) is `s3-server`'s.

use crate::error::{Result, StoreError};
use crate::model::*;
use crate::rows::{self, Row};
use crate::store::{BucketRow, Store, find_bucket, find_bucket_id};
use crate::versioning::{self, Mode};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// `bucket_config` kinds owned here.
pub mod kind {
    pub const NOTIFICATION: &str = "notification";
    pub const REPLICATION: &str = "replication";
    pub const WEBHOOK_SECRET: &str = "webhook_secret";
}

/// Outbox row kinds.
pub const NOTIFY: &str = "notify";
pub const REPLICATE: &str = "replicate";
pub const BACKFILL: &str = "backfill";

/// The destination of EventBridge rows (`EventBridgeConfiguration` has no ARN).
pub const EVENT_BRIDGE: &str = "eventbridge";

/// S3's event types, as configurations name them.
pub const EVENT_TYPES: &[&str] = &[
    "s3:TestEvent",
    "s3:ObjectCreated:*",
    "s3:ObjectCreated:Put",
    "s3:ObjectCreated:Post",
    "s3:ObjectCreated:Copy",
    "s3:ObjectCreated:CompleteMultipartUpload",
    "s3:ObjectRemoved:*",
    "s3:ObjectRemoved:Delete",
    "s3:ObjectRemoved:DeleteMarkerCreated",
    "s3:ObjectRestore:*",
    "s3:ObjectRestore:Post",
    "s3:ObjectRestore:Completed",
    "s3:ObjectRestore:Delete",
    "s3:ReducedRedundancyLostObject",
    "s3:Replication:*",
    "s3:Replication:OperationFailedReplication",
    "s3:Replication:OperationNotTracked",
    "s3:Replication:OperationMissedThreshold",
    "s3:Replication:OperationReplicatedAfterThreshold",
    "s3:LifecycleExpiration:*",
    "s3:LifecycleExpiration:Delete",
    "s3:LifecycleExpiration:DeleteMarkerCreated",
    "s3:LifecycleTransition",
    "s3:IntelligentTiering",
    "s3:ObjectTagging:*",
    "s3:ObjectTagging:Put",
    "s3:ObjectTagging:Delete",
    "s3:ObjectAcl:Put",
];

/// Whether a configuration's event type (`s3:ObjectCreated:*`) covers an event
/// (`ObjectCreated:Put`, without the `s3:` prefix, as event records name it).
pub fn event_matches(pattern: &str, name: &str) -> bool {
    let Some(p) = pattern.strip_prefix("s3:") else { return false };
    match p.strip_suffix(":*") {
        Some(family) => name.strip_prefix(family).is_some_and(|rest| rest.starts_with(':')),
        None => p == name,
    }
}

/// The most notification configurations a bucket has, as on S3.
const MAX_NOTIFICATIONS: usize = 100;

/// An event type by its place in [`EVENT_TYPES`], and what it covers, a bit for each of them: two that share a bit can match the
/// same event. `None`: there's no such type.
fn event_type(event: &str) -> Option<(u32, u32)> {
    const _: () = assert!(EVENT_TYPES.len() <= 32);
    let at = EVENT_TYPES.iter().position(|e| *e == event)?;
    let covers = match event.strip_suffix('*') {
        Some(family) => EVENT_TYPES.iter().enumerate().filter(|(_, e)| e.starts_with(family)).fold(0, |bits, (i, _)| bits | 1 << i),
        None => 1 << at,
    };
    Some((1 << at, covers))
}

// ---- Notification configuration ----

/// A bucket's notification configuration (S3's `NotificationConfiguration`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationConfig {
    /// Topic, queue and function configurations, in the order given.
    pub configurations: Vec<NotificationTarget>,
    /// `EventBridgeConfiguration`: every event also goes to EventBridge.
    pub event_bridge: bool,
}

/// One `TopicConfiguration`, `QueueConfiguration` or `CloudFunctionConfiguration`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationTarget {
    /// S3's `Id` (generated when not given).
    pub id: String,
    /// `queue`, `topic` or `function`: the element it's configured as.
    #[serde(rename = "type")]
    pub kind: String,
    /// The destination's ARN (`arn:aws:sqs:…`, `arn:roll:queues:…`, `arn:roll:webhook:…`, …).
    pub destination: String,
    /// Event types (`s3:ObjectCreated:*`, …).
    pub events: Vec<String>,
    /// `FilterRule` `prefix` and `suffix` on the key.
    pub prefix: Option<String>,
    pub suffix: Option<String>,
}

impl NotificationTarget {
    pub fn matches(&self, event: &str, key: &str) -> bool {
        self.events.iter().any(|p| event_matches(p, event))
            && self.prefix.as_deref().is_none_or(|p| key.starts_with(p))
            && self.suffix.as_deref().is_none_or(|s| key.ends_with(s))
    }
}

fn random_id(prefix: &str) -> String {
    let mut b = [0u8; 12];
    roll_crypto::random(&mut b);
    format!("{prefix}{}", hex::encode(b))
}

impl NotificationConfig {
    /// S3's rules: known event types, at least one per configuration, unique ids (missing ones
    /// are generated), filter values up to 1024 bytes, and no two configurations that could
    /// both match one event (a shared event type with overlapping prefix and suffix filters).
    /// An event type named twice in one configuration is kept once.
    pub fn validate(&mut self) -> Result<(), String> {
        if self.configurations.len() > MAX_NOTIFICATIONS {
            return Err(format!("at most {MAX_NOTIFICATIONS} notification configurations per bucket"));
        }
        let mut ids = std::collections::HashSet::new();
        let mut covered = Vec::with_capacity(self.configurations.len());
        for t in &mut self.configurations {
            if t.id.is_empty() {
                t.id = random_id("roll-");
            }
            if t.id.len() > 255 {
                return Err("a configuration Id is at most 255 characters".into());
            }
            if !ids.insert(t.id.clone()) {
                return Err(format!("the configuration Id {} is used twice", t.id));
            }
            if !matches!(t.kind.as_str(), "queue" | "topic" | "function") {
                return Err(format!("unknown configuration type {:?} (queue, topic or function)", t.kind));
            }
            if t.destination.trim().is_empty() {
                return Err("every configuration needs a destination ARN".into());
            }
            if t.events.is_empty() {
                return Err("every configuration needs at least one event".into());
            }
            let (mut named, mut covers) = (0, 0);
            let mut unknown = None;
            t.events.retain(|e| match event_type(e) {
                Some((this, its)) if e != "s3:TestEvent" => {
                    let first = named & this == 0;
                    (named, covers) = (named | this, covers | its);
                    first
                }
                _ => {
                    unknown.get_or_insert_with(|| e.clone());
                    true
                }
            });
            if let Some(e) = unknown {
                return Err(format!("The event is not supported for notifications: {e}"));
            }
            covered.push(covers);
            for v in [&t.prefix, &t.suffix].into_iter().flatten() {
                if v.len() > 1024 {
                    return Err("a filter rule value is at most 1024 bytes".into());
                }
            }
            t.prefix = t.prefix.take().filter(|p| !p.is_empty());
            t.suffix = t.suffix.take().filter(|s| !s.is_empty());
        }
        let cs = &self.configurations;
        for (i, a) in cs.iter().enumerate() {
            for (j, b) in cs.iter().enumerate().skip(i + 1) {
                if covered[i] & covered[j] == 0 {
                    continue;
                }
                let prefixes = match (&a.prefix, &b.prefix) {
                    (Some(x), Some(y)) => x.starts_with(y.as_str()) || y.starts_with(x.as_str()),
                    _ => true,
                };
                let suffixes = match (&a.suffix, &b.suffix) {
                    (Some(x), Some(y)) => x.ends_with(y.as_str()) || y.ends_with(x.as_str()),
                    _ => true,
                };
                if prefixes && suffixes {
                    return Err("Configurations overlap. Configurations on the same bucket cannot share a common event type.".into());
                }
            }
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.configurations.is_empty() && !self.event_bridge
    }
}

// ---- Replication configuration ----

/// A bucket's replication configuration (S3's `ReplicationConfiguration`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplicationConfig {
    /// Accepted and returned; roll needs no role.
    pub role: String,
    pub rules: Vec<ReplicationRule>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplicationRule {
    pub id: String,
    pub priority: Option<i64>,
    pub enabled: bool,
    /// The legacy (V1) form: `<Prefix>` on the rule, no `<Filter>`. Delete markers replicate.
    pub legacy_prefix: Option<String>,
    /// `<Filter>`: a prefix, one tag, or `<And>` of a prefix and tags.
    pub filter: Option<RuleFilter>,
    /// `DeleteMarkerReplication` `Enabled`.
    pub delete_markers: bool,
    /// The destination bucket: a roll bucket, or (with `target`) a bucket of that replication
    /// target, by name.
    pub destination: String,
    /// The replication target (`targets.rs`) the destination bucket is on, for buckets outside
    /// roll; `None`: a roll bucket of this deployment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub storage_class: Option<String>,
    /// `AccessControlTranslation` `Owner=Destination`: replicas are private to the destination.
    pub owner_override: bool,
    pub account: Option<String>,
    /// `ExistingObjectReplication` `Enabled`: versions written before the rule replicate too.
    pub existing_objects: bool,
    /// Elements stored and returned as given but not acted on (`SourceSelectionCriteria`, and
    /// the destination's `EncryptionConfiguration`, `ReplicationTime` and `Metrics`), as XML.
    pub source_selection: Option<String>,
    pub destination_extra: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleFilter {
    pub prefix: Option<String>,
    pub tags: Vec<(String, String)>,
    /// Written as `<And>`.
    pub and: bool,
}

impl ReplicationRule {
    pub fn prefix(&self) -> &str {
        self.legacy_prefix.as_deref().or(self.filter.as_ref().and_then(|f| f.prefix.as_deref())).unwrap_or_default()
    }

    /// Whether a version of `key` with these tags is in scope.
    pub fn matches(&self, key: &str, tags: &BTreeMap<String, String>) -> bool {
        key.starts_with(self.prefix()) && self.filter.as_ref().is_none_or(|f| f.tags.iter().all(|(k, v)| tags.get(k) == Some(v)))
    }

    /// Whether delete markers replicate: V1 rules always, V2 rules when enabled.
    pub fn replicates_markers(&self) -> bool {
        self.delete_markers || self.legacy_prefix.is_some()
    }

    /// Where its replicas go, as outbox rows name it (`replicate:<this>`): the bucket, or
    /// `<bucket>@<target>` for a bucket outside roll.
    pub fn dest_key(&self) -> String {
        dest_key(&self.destination, self.target.as_deref())
    }

    /// Whether it sends only what `was`, the rule of its id before, sent: nothing but its priority
    /// or the form its filter was given in changed, or it was turned off.
    fn sends_as(&self, was: &ReplicationRule) -> bool {
        let tags = |r: &ReplicationRule| r.filter.iter().flat_map(|f| f.tags.clone()).collect::<std::collections::BTreeSet<_>>();
        let alike = |r: &ReplicationRule| ReplicationRule { priority: None, enabled: false, legacy_prefix: None, filter: None, delete_markers: r.replicates_markers(), ..r.clone() };
        (was.enabled || !self.enabled) && alike(self) == alike(was) && self.prefix() == was.prefix() && tags(self) == tags(was)
    }

    /// Replication Time Control (`Destination` `ReplicationTime` `Enabled`).
    pub fn replication_time(&self) -> bool {
        enabled_section(self.destination_extra.as_deref(), "ReplicationTime")
    }

    /// Replication metrics (`Destination` `Metrics` `Enabled`; RTC implies them).
    pub fn metrics(&self) -> bool {
        self.replication_time() || enabled_section(self.destination_extra.as_deref(), "Metrics")
    }

    /// `SourceSelectionCriteria` `ReplicaModifications` `Enabled`: metadata changes made to
    /// replicas in this bucket replicate (two-way replication).
    pub fn replica_modifications(&self) -> bool {
        enabled_section(self.source_selection.as_deref(), "ReplicaModifications")
    }

    /// `SourceSelectionCriteria` `SseKmsEncryptedObjects` `Enabled`: SSE-KMS versions are in
    /// scope.
    pub fn sse_kms_objects(&self) -> bool {
        enabled_section(self.source_selection.as_deref(), "SseKmsEncryptedObjects")
    }

    /// The destination's `EncryptionConfiguration` `ReplicaKmsKeyID`, if any.
    pub fn replica_kms_key(&self) -> Option<String> {
        let enc = xml_section(self.destination_extra.as_deref()?, "EncryptionConfiguration")?;
        xml_section(enc, "ReplicaKmsKeyID").filter(|k| !k.is_empty()).map(str::to_string)
    }
}

/// The content of the first `<tag>…</tag>` in `xml` (stored configuration elements, which are
/// canonical XML without attributes), trimmed.
pub fn xml_section<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim())
}

/// Whether `xml` has `<tag>` with `<Status>Enabled</Status>`.
fn enabled_section(xml: Option<&str>, tag: &str) -> bool {
    xml.and_then(|x| xml_section(x, tag)).and_then(|s| xml_section(s, "Status")) == Some("Enabled")
}

/// See [`ReplicationRule::dest_key`].
pub fn dest_key(bucket: &str, target: Option<&str>) -> String {
    match target {
        Some(t) => format!("{bucket}@{t}"),
        None => bucket.to_string(),
    }
}

/// Whether bucket `to` can hold replicas of `source`'s versions: it's there, has versioning, and
/// Object Lock when the source does.
pub(crate) fn can_hold_replicas(c: &Connection, source: &crate::store::BucketRow, to: &str) -> Result<()> {
    let d = match find_bucket(c, to) {
        Ok(d) => d,
        Err(StoreError::NoSuchBucket(_)) => return Err(StoreError::InvalidRequest(format!("Destination bucket must exist: {to}"))),
        Err(e) => return Err(e),
    };
    if Mode::of(&d) != Mode::Enabled {
        return Err(StoreError::InvalidRequest(format!("Destination bucket must have versioning enabled: {to}")));
    }
    // As on S3: a source with Object Lock replicates retention and legal holds, so its
    // destinations need Object Lock too.
    if source.object_lock.is_some() && d.object_lock.is_none() {
        return Err(StoreError::InvalidRequest(format!("Destination bucket must have Object Lock enabled when the source bucket has it: {to}")));
    }
    Ok(())
}

impl ReplicationConfig {
    /// Give a rule without an ID the one of its like in `was`, the configuration before: it's that
    /// rule put again, not a new one.
    pub fn keep_ids(&mut self, was: &ReplicationConfig) {
        for i in 0..self.rules.len() {
            let r = &self.rules[i];
            if !r.id.is_empty() {
                continue;
            }
            let like = |o: &ReplicationRule| (r.target.is_none() || r.target == o.target) && ReplicationRule { id: String::new(), target: r.target.clone(), ..o.clone() } == *r;
            let id = was.rules.iter().find(|o| like(o) && !self.rules.iter().any(|n| n.id == o.id)).map(|o| o.id.clone());
            if let Some(id) = id {
                self.rules[i].id = id;
            }
        }
    }

    /// The rules that send something `was` (the configuration before) didn't: new ones, changed
    /// ones and ones turned on. All of them when the role changed: they send as it.
    pub fn sends_anew<'a>(&'a self, was: Option<&'a ReplicationConfig>) -> impl Iterator<Item = &'a ReplicationRule> {
        let was = was.filter(|w| w.role == self.role);
        self.rules.iter().filter(move |r| !was.is_some_and(|w| w.rules.iter().any(|o| o.id == r.id && r.sends_as(o))))
    }

    pub fn validate(&mut self, source: &str) -> Result<(), String> {
        if self.rules.is_empty() {
            return Err("a replication configuration needs at least one rule".into());
        }
        if self.rules.len() > 1000 {
            return Err("at most 1000 replication rules".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut priorities = std::collections::HashSet::new();
        let v2 = self.rules.iter().any(|r| r.filter.is_some());
        for r in &mut self.rules {
            if r.id.is_empty() {
                r.id = random_id("");
            }
            if r.id.len() > 255 {
                return Err("a rule ID is at most 255 characters".into());
            }
            if !ids.insert(r.id.clone()) {
                return Err("Rule Id must be unique".into());
            }
            if v2 && r.legacy_prefix.is_some() {
                return Err("rules can't mix the Prefix and Filter forms".into());
            }
            if v2 && let Some(p) = r.priority
                && !priorities.insert(p)
            {
                return Err("Found duplicate priority. Priority must be unique among all rules".into());
            }
            if r.destination.is_empty() {
                return Err("every rule needs a destination bucket".into());
            }
            if r.prefix().len() > crate::validate::MAX_KEY_BYTES {
                return Err(format!("a rule's prefix is at most {} bytes, as a key is", crate::validate::MAX_KEY_BYTES));
            }
            if r.destination == source && r.target.is_none() {
                return Err("Destination bucket cannot be the same as the source bucket.".into());
            }
        }
        Ok(())
    }
}

// ---- Who made a change ----

/// Who and what made the change being written, for event records. `s3-server` sets it for each
/// request ([`with_origin`]); changes made outside a request (lifecycle, replication, the
/// control plane) have none.
#[derive(Clone, Debug, Default)]
pub struct Origin {
    /// The requester (`userIdentity.principalId`).
    pub principal: Option<String>,
    pub source_ip: Option<String>,
    pub request_id: Option<String>,
    /// How a plain write arrived: `Put` (default) or `Post`.
    pub create: Option<&'static str>,
    /// The write is a replica from another deployment's replication (roll's authenticated
    /// replication extension): it keeps this version id, Last-Modified and ETag.
    pub replica: Option<ReplicaWrite>,
    /// The change is replication keeping a replica's metadata in sync: it isn't synced on
    /// again (no ping-pong between two-way replicas).
    pub replica_sync: bool,
}

/// What a replica written by another deployment's replication keeps of its source version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplicaWrite {
    /// The source's version id (`null` for its null version).
    pub version_id: String,
    /// The source's Last-Modified (Unix ms).
    pub modified_at: i64,
}

tokio::task_local! {
    static ORIGIN: RefCell<Origin>;
}

/// Run `f` with `origin` describing the changes it makes.
pub async fn with_origin<F: std::future::Future>(origin: Origin, f: F) -> F::Output {
    ORIGIN.scope(RefCell::new(origin), f).await
}

/// Change the current request's origin (once it's authenticated, say). Outside
/// [`with_origin`] this does nothing.
pub fn set_origin(f: impl FnOnce(&mut Origin)) {
    let _ = ORIGIN.try_with(|o| f(&mut o.borrow_mut()));
}

pub(crate) fn origin() -> Origin {
    ORIGIN.try_with(|o| o.borrow().clone()).unwrap_or_default()
}

/// The replica this request writes for another deployment's replication, if any.
pub(crate) fn replica_write() -> Option<ReplicaWrite> {
    ORIGIN.try_with(|o| o.borrow().replica.clone()).ok().flatten()
}

// ---- Event records ----

/// What an outbox row of kind [`NOTIFY`] carries: everything the S3 event JSON needs, captured
/// when the change was made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventRecord {
    /// Without `s3:`: `ObjectCreated:Put`, `TestEvent`, …
    pub name: String,
    /// Unix ms.
    pub time: i64,
    pub bucket: String,
    pub key: String,
    pub size: Option<u64>,
    pub etag: Option<String>,
    /// Only for versioned buckets (as S3).
    pub version_id: Option<String>,
    /// 18 upper-case hex digits; compare as strings within one key.
    pub sequencer: String,
    /// The matching configuration's `Id`.
    pub config_id: String,
    pub principal: Option<String>,
    pub source_ip: Option<String>,
    pub request_id: Option<String>,
    /// For `Replication:*` events: why.
    pub reason: Option<String>,
    /// For replication events: the destination bucket.
    pub replication_destination: Option<String>,
    /// For replication events: the rule (`replicationRuleId`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replication_rule: Option<String>,
}

/// What an outbox row of kind [`REPLICATE`] carries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplicateTask {
    pub rule: String,
    pub destination: String,
    /// S3's version id (`null` for the null version).
    pub version_id: String,
    pub owner_override: bool,
    /// The replication target of a destination outside roll (`s3-server` copies the bytes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The version's size (none for delete markers), for `BytesPendingReplication`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Only the version's metadata (tags, ACL, Object Lock) changed: sync it onto the replica
    /// (`ReplicaModifications`, and metadata changes of replicated source versions).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub metadata: bool,
    /// The rule has Replication Time Control: missing the threshold is reported.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rtc: bool,
    /// `OperationMissedThreshold` was reported for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub missed: bool,
}

impl ReplicateTask {
    fn new(rule: &ReplicationRule, version_id: &str, size: Option<u64>) -> Self {
        Self {
            rule: rule.id.clone(),
            destination: rule.destination.clone(),
            version_id: version_id.to_string(),
            owner_override: rule.owner_override,
            target: rule.target.clone(),
            size,
            metadata: false,
            rtc: rule.replication_time(),
            missed: false,
        }
    }

    pub fn dest_key(&self) -> String {
        dest_key(&self.destination, self.target.as_deref())
    }
}

/// What an outbox row of kind [`BACKFILL`] carries: `ExistingObjectReplication` walking the
/// bucket's versions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackfillTask {
    pub rule: String,
    /// Resume after this version.
    pub key_marker: Option<String>,
    pub version_id_marker: Option<String>,
}

/// A row of the outbox.
#[derive(Clone, Debug)]
pub struct PendingEvent {
    /// The row's id (also its sequencer, for the first row of a change).
    pub seq: i64,
    pub bucket_id: String,
    pub key: String,
    /// The destination ARN ([`NOTIFY`]), `replicate:<bucket>` or `backfill:<rule>`.
    pub dest: String,
    pub kind: String,
    pub body: String,
    pub created_at: i64,
    pub attempts: u32,
    pub error: Option<String>,
}

impl PendingEvent {
    pub fn record(&self) -> Result<EventRecord> {
        Ok(serde_json::from_str(&self.body)?)
    }
}

/// How a replication row ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replicated {
    /// The replica is in the destination (written now, or already there).
    Completed,
    /// It can't be replicated (the source version is now `FAILED`).
    Failed(String),
    /// Nothing to do: the source version or bucket is gone, or the row was handled already.
    Skipped,
}

/// Per-store state of the outbox.
#[derive(Default)]
pub(crate) struct EventState {
    /// Some replication status was ever written (until then reads skip the lookup).
    has_status: AtomicBool,
}

const EVENT_COLS: &str = "seq, bucket_id, key, dest, kind, body, created_at, attempts, error";

fn event_row(r: &rusqlite::Row) -> rusqlite::Result<PendingEvent> {
    Ok(PendingEvent {
        seq: r.get(0)?,
        bucket_id: r.get(1)?,
        key: r.get(2)?,
        dest: r.get(3)?,
        kind: r.get(4)?,
        body: r.get(5)?,
        created_at: r.get(6)?,
        attempts: r.get::<_, i64>(7)?.max(0) as u32,
        error: r.get(8)?,
    })
}

/// The bucket's notification and replication configurations, if it has either.
fn targets(c: &Connection, bucket_id: &str) -> Result<Option<(Option<NotificationConfig>, Option<ReplicationConfig>)>> {
    let (n, r, _) = configs(c, bucket_id)?;
    Ok(if n.is_none() && r.is_none() { None } else { Some((n, r)) })
}

/// The bucket's notification and replication configurations, and whether it has the CDN on
/// (one read).
fn configs(c: &Connection, bucket_id: &str) -> Result<(Option<NotificationConfig>, Option<ReplicationConfig>, bool)> {
    let rows = c
        .prepare_cached("SELECT kind, value FROM bucket_config WHERE bucket_id = ?1 AND id = '' AND kind IN ('notification', 'replication', 'cdn')")?
        .query_map([bucket_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut n, mut r, mut cdn) = (None, None, false);
    for (k, v) in rows {
        if k == kind::NOTIFICATION {
            n = Some(serde_json::from_str(&v)?);
        } else if k == kind::REPLICATION {
            r = Some(serde_json::from_str(&v)?);
        } else {
            cdn = crate::cdn::is_on(&v);
        }
    }
    Ok((n, r, cdn))
}

/// Take `n` sequence numbers (never reused: the counter lives in `state`, not in the table).
fn take_seqs(c: &Connection, n: i64) -> Result<i64> {
    let cur: i64 = c.query_row("SELECT v FROM state WHERE k = 'event_seq'", [], |r| r.get::<_, String>(0)).optional()?.and_then(|v| v.parse().ok()).unwrap_or(0);
    c.execute("INSERT INTO state (k, v) VALUES ('event_seq', ?1) ON CONFLICT (k) DO UPDATE SET v = excluded.v", [(cur + n).to_string()])?;
    Ok(cur + 1)
}

pub fn sequencer(seq: i64) -> String {
    format!("{seq:018X}")
}

/// `next_at` of a row queued behind an older row for the same destination and key: it isn't due
/// until that one is gone ([`remove_event`] makes it due), so a backlog behind a failing
/// destination costs the dispatcher nothing.
const WAITING: i64 = i64::MAX;

#[allow(clippy::too_many_arguments)]
fn insert_event(c: &Connection, seq: i64, bucket_id: &str, key: &str, dest: &str, kind: &str, body: &str, now: i64) -> Result<()> {
    let behind = c.prepare_cached("SELECT 1 FROM events WHERE dest = ?1 AND key = ?2 LIMIT 1")?.exists(params![dest, key])?;
    let next_at = if behind { WAITING } else { now };
    c.prepare_cached("INSERT INTO events (seq, bucket_id, key, dest, kind, body, created_at, attempts, next_at, error) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL)")?
        .execute(params![seq, bucket_id, key, dest, kind, body, now, next_at])?;
    Ok(())
}

/// Whether a [`REPLICATE`] row goes to a bucket outside roll (its destination is
/// `<bucket>@<target>`; bucket names have no `@`).
pub fn is_external(ev: &PendingEvent) -> bool {
    ev.kind == REPLICATE && ev.dest.contains('@')
}

/// Delete an outbox row; the next one for its destination and key becomes due. `false`: it was
/// gone already.
fn remove_event(c: &Connection, seq: i64, now: i64) -> Result<bool> {
    let Some((dest, key)) = c.prepare_cached("SELECT dest, key FROM events WHERE seq = ?1")?.query_row([seq], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? else {
        return Ok(false);
    };
    c.prepare_cached("DELETE FROM events WHERE seq = ?1")?.execute([seq])?;
    c.prepare_cached("UPDATE events SET next_at = ?3 WHERE seq = (SELECT seq FROM events WHERE dest = ?1 AND key = ?2 ORDER BY seq LIMIT 1) AND next_at = ?4")?
        .execute(params![dest, key, now, WAITING])?;
    Ok(true)
}

fn set_status(c: &Connection, bucket_id: &str, key: &str, version_id: &str, status: Option<&str>) -> Result<()> {
    match status {
        Some(s) => c
            .prepare_cached("INSERT INTO replication_status (bucket_id, key, version_id, status) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (bucket_id, key, version_id) DO UPDATE SET status = excluded.status")?
            .execute(params![bucket_id, key, version_id, s])?,
        None => c.prepare_cached("DELETE FROM replication_status WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3")?.execute(params![bucket_id, key, version_id])?,
    };
    Ok(())
}

/// A source version is `COMPLETED` once no other destination still waits for it (and it isn't
/// `FAILED` for one).
fn complete_if_last(c: &Connection, bucket_id: &str, key: &str, version_id: &str) -> Result<()> {
    let others = c
        .prepare_cached("SELECT body FROM events WHERE bucket_id = ?1 AND key = ?2 AND kind = 'replicate'")?
        .query_map(params![bucket_id, key], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|b| serde_json::from_str::<ReplicateTask>(&b).ok())
        .any(|t| t.version_id == version_id);
    if !others {
        let cur: Option<String> = c.prepare_cached("SELECT status FROM replication_status WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3")?.query_row(params![bucket_id, key, version_id], |r| r.get(0)).optional()?;
        if cur.as_deref() != Some("FAILED") {
            set_status(c, bucket_id, key, version_id, Some("COMPLETED"))?;
        }
    }
    Ok(())
}

/// A metadata-only row ended (however it went): its version's data has replicated to that
/// destination (the row waited behind it), so a version still `PENDING` only for it is
/// `COMPLETED` now. A failed metadata change doesn't make the version `FAILED`.
fn metadata_done(c: &Connection, bucket_id: &str, key: &str, version_id: &str) -> Result<()> {
    if status_of(c, bucket_id, key, version_id)?.as_deref() == Some("PENDING") {
        complete_if_last(c, bucket_id, key, version_id)?;
    }
    Ok(())
}

/// A change to report.
pub(crate) struct Change<'a> {
    /// Without `s3:`: `ObjectCreated:Put`, …
    pub name: &'a str,
    pub key: &'a str,
    /// S3's version id of the version concerned (`null` for the null version).
    pub version_id: Option<String>,
    pub size: Option<u64>,
    pub etag: Option<&'a str>,
    /// The version's tags if the change replicates (new versions, user delete markers,
    /// restores); `None` if it doesn't.
    pub replicate: Option<&'a BTreeMap<String, String>>,
    /// Overrides the request's principal.
    pub principal: Option<&'a str>,
    pub reason: Option<&'a str>,
    pub replication_destination: Option<&'a str>,
    pub replication_rule: Option<&'a str>,
}

impl<'a> Change<'a> {
    pub fn new(name: &'a str, key: &'a str) -> Self {
        Self { name, key, version_id: None, size: None, etag: None, replicate: None, principal: None, reason: None, replication_destination: None, replication_rule: None }
    }

    /// A new version (or a restored one): its id, size and ETag, and it replicates.
    pub fn version(name: &'a str, r: &'a Row) -> Self {
        let data = r.blob_id.is_some();
        Self { version_id: Some(r.version_id()), size: data.then_some(r.size), etag: data.then_some(r.etag.as_str()), replicate: Some(&r.headers.tags), ..Self::new(name, &r.key) }
    }
}

/// Record `ch`'s events (and replication) for bucket `b`, inside the transaction making the
/// change. Writes nothing unless a configuration matches.
pub(crate) fn emit(c: &Connection, b: &BucketRow, ch: Change<'_>, now: i64) -> Result<()> {
    let (notify, replicate, cdn) = configs(c, &b.id)?;
    if notify.is_none() && replicate.is_none() && !cdn {
        return Ok(());
    }
    // A bucket with the CDN on: what the edge has of the key goes (after this commits).
    let purge = cdn && crate::cdn::purges(ch.name);
    let mut rows: Vec<(String, &'static str, String)> = Vec::new(); // (dest, kind, body)
    let o = origin();
    let mut record = EventRecord {
        name: ch.name.to_string(),
        time: now,
        bucket: b.name.clone(),
        key: ch.key.to_string(),
        size: ch.size,
        etag: ch.etag.map(str::to_string),
        version_id: if b.versioning.is_some() { ch.version_id.clone() } else { None },
        sequencer: String::new(),
        config_id: String::new(),
        principal: ch.principal.map(str::to_string).or(o.principal),
        source_ip: o.source_ip,
        request_id: o.request_id,
        reason: ch.reason.map(str::to_string),
        replication_destination: ch.replication_destination.map(str::to_string),
        replication_rule: ch.replication_rule.map(str::to_string),
    };
    let mut notify_hits: Vec<(String, String)> = Vec::new(); // (dest, config id)
    if let Some(n) = &notify {
        for t in n.configurations.iter().filter(|t| t.matches(ch.name, ch.key)) {
            notify_hits.push((t.destination.clone(), t.id.clone()));
        }
        if n.event_bridge {
            notify_hits.push((EVENT_BRIDGE.to_string(), String::new()));
        }
    }
    // Replication: per destination bucket, the highest-priority enabled rule in scope.
    let mut replicas: BTreeMap<String, &ReplicationRule> = BTreeMap::new();
    if let (Some(cfg), Some(tags), Some(vid)) = (&replicate, ch.replicate, &ch.version_id) {
        let marker = ch.size.is_none();
        for r in cfg.rules.iter().filter(|r| r.enabled && r.matches(ch.key, tags) && (!marker || r.replicates_markers())) {
            let dest = r.dest_key();
            let better = replicas.get(&dest).is_none_or(|cur| r.priority.unwrap_or(0) > cur.priority.unwrap_or(0));
            if better {
                replicas.insert(dest, r);
            }
        }
        if replicas.is_empty() {
            // A new version out of scope: no status (a replaced null version's goes).
            set_status(c, &b.id, ch.key, vid, None)?;
        }
    }
    if notify_hits.is_empty() && replicas.is_empty() && !purge {
        return Ok(());
    }
    let first = take_seqs(c, (notify_hits.len() + replicas.len() + usize::from(purge)) as i64)?;
    record.sequencer = sequencer(first);
    for (dest, id) in notify_hits {
        record.config_id = id;
        rows.push((dest, NOTIFY, serde_json::to_string(&record)?));
    }
    if let Some(vid) = &ch.version_id {
        for (dest, rule) in &replicas {
            let task = ReplicateTask::new(rule, vid, ch.size);
            rows.push((format!("replicate:{dest}"), REPLICATE, serde_json::to_string(&task)?));
        }
        if !replicas.is_empty() {
            set_status(c, &b.id, ch.key, vid, Some("PENDING"))?;
        }
    }
    if purge {
        rows.push((crate::cdn::dest(&b.id), crate::cdn::PURGE, serde_json::to_string(&crate::cdn::PurgeTask { bucket: b.name.clone(), all: false })?));
    }
    for (i, (dest, kind, body)) in rows.iter().enumerate() {
        insert_event(c, first + i as i64, &b.id, ch.key, dest, kind, body, now)?;
    }
    Ok(())
}

/// Queue a CDN purge of `key` (or, with `all`, of the whole bucket; `key` is then empty), inside
/// the transaction making the change.
pub(crate) fn emit_cdn_purge(c: &Connection, b: &BucketRow, key: &str, all: bool, now: i64) -> Result<()> {
    let body = serde_json::to_string(&crate::cdn::PurgeTask { bucket: b.name.clone(), all })?;
    let seq = take_seqs(c, 1)?;
    insert_event(c, seq, &b.id, key, &crate::cdn::dest(&b.id), crate::cdn::PURGE, &body, now)
}

/// `ObjectCreated:Put`, or `ObjectCreated:Post` for a browser form upload.
pub(crate) fn created() -> String {
    format!("ObjectCreated:{}", origin().create.unwrap_or("Put"))
}

/// A version's metadata changed (`ObjectTagging:*`, `ObjectAcl:Put`): its event, and the
/// change replicates ([`sync_metadata`]).
pub(crate) fn emit_update(c: &Connection, b: &BucketRow, name: &str, r: &Row, now: i64) -> Result<()> {
    let mut ch = Change::new(name, &r.key);
    ch.version_id = Some(r.version_id());
    emit(c, b, ch, now)?;
    sync_metadata(c, b, r, now)
}

fn status_of(c: &Connection, bucket_id: &str, key: &str, version_id: &str) -> Result<Option<String>> {
    Ok(c.prepare_cached("SELECT status FROM replication_status WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3")?.query_row(params![bucket_id, key, version_id], |r| r.get(0)).optional()?)
}

/// A version's metadata (tags, ACL, Object Lock retention and legal hold) changed: as on S3,
/// the change replicates to the replicas of a replicated version, and a change made to a
/// replica replicates back through a rule with `ReplicaModifications` (two-way replication).
/// Queued as metadata-only rows behind the version's own (the outbox keeps a destination's
/// rows of one key in order). Changes made by replication itself aren't synced on again.
pub(crate) fn sync_metadata(c: &Connection, b: &BucketRow, r: &Row, now: i64) -> Result<()> {
    if r.delete_marker || origin().replica_sync {
        return Ok(());
    }
    let Some((_, Some(cfg))) = targets(c, &b.id)? else { return Ok(()) };
    let vid = r.version_id();
    let replica = match status_of(c, &b.id, &r.key, &vid)?.as_deref() {
        Some("COMPLETED" | "PENDING") => false,
        Some("REPLICA") => true,
        _ => return Ok(()),
    };
    let mut dests: BTreeMap<String, &ReplicationRule> = BTreeMap::new();
    for rule in cfg.rules.iter().filter(|x| x.enabled && x.matches(&r.key, &r.headers.tags) && (!replica || x.replica_modifications())) {
        let dest = rule.dest_key();
        if dests.get(&dest).is_none_or(|cur| rule.priority.unwrap_or(0) > cur.priority.unwrap_or(0)) {
            dests.insert(dest, rule);
        }
    }
    for (dest, rule) in dests {
        let mut task = ReplicateTask::new(rule, &vid, None);
        task.metadata = true;
        let seq = take_seqs(c, 1)?;
        insert_event(c, seq, &b.id, &r.key, &format!("replicate:{dest}"), REPLICATE, &rows::json(&task)?, now)?;
    }
    Ok(())
}

/// Replication Time Control's threshold: 15 minutes (the only value S3 takes).
pub const RTC_THRESHOLD_MS: i64 = 15 * 60_000;

/// What a replication event says about the version and where it was going.
fn replication_change<'a>(name: &'a str, key: &'a str, task: &'a ReplicateTask, row: Option<&'a Row>) -> Change<'a> {
    let mut ch = Change::new(name, key);
    ch.version_id = Some(task.version_id.clone());
    ch.size = row.filter(|r| r.blob_id.is_some()).map(|r| r.size).or(task.size);
    ch.etag = row.filter(|r| r.blob_id.is_some()).map(|r| r.etag.as_str());
    ch.replication_destination = Some(&task.destination);
    ch.replication_rule = Some(&task.rule);
    ch
}

/// A replication row ended at `now`: with Replication Time Control, one that took longer than
/// the threshold reports `OperationMissedThreshold` (unless the scan did already) and
/// `OperationReplicatedAfterThreshold` when it completed.
fn rtc_finished(c: &Connection, src: &BucketRow, ev: &PendingEvent, task: &ReplicateTask, row: Option<&Row>, completed: bool, now: i64) -> Result<()> {
    if !task.rtc || now - ev.created_at <= RTC_THRESHOLD_MS {
        return Ok(());
    }
    if !task.missed {
        emit(c, src, replication_change("Replication:OperationMissedThreshold", &ev.key, task, row), now)?;
    }
    if completed {
        emit(c, src, replication_change("Replication:OperationReplicatedAfterThreshold", &ev.key, task, row), now)?;
    }
    Ok(())
}

/// Where a replica written by another deployment's replication goes, if it's there already
/// (a retry after a lost answer): the same version id with the same content (size and CRC32C)
/// or both delete markers. A version with that id and other content is a conflict, refused.
/// A null version with other content is replaced (as replication between roll buckets does).
pub(crate) fn existing_replica(c: &Connection, chain: &[String], key: &str, rw: &ReplicaWrite, content: Option<(u64, u32)>) -> Result<Option<Row>> {
    let Some((r, _)) = versioning::find_version(c, chain, key, &rw.version_id)? else { return Ok(None) };
    let same = match (&r.blob_id, content) {
        (None, None) => r.delete_marker,
        (Some(blob), Some((size, crc))) => {
            let have: Option<(i64, i64)> = c.prepare_cached("SELECT size, crc32c FROM blobs WHERE id = ?1")?.query_row([blob], |x| Ok((x.get(0)?, x.get(1)?))).optional()?;
            have == Some((size as i64, crc as i64))
        }
        _ => false,
    };
    match (same, rw.version_id == "null") {
        (true, _) => Ok(Some(r)),
        (false, true) => Ok(None),
        (false, false) => Err(StoreError::InvalidRequest(format!("version {} of {key} already exists with other content; a replica can't replace it", rw.version_id))),
    }
}

/// Write `row` as a replica with the source's version id and Last-Modified, at its place in
/// the key's history by version id (versioning must be enabled). It's a `REPLICA`, and it
/// doesn't replicate on.
pub(crate) fn place_replica(c: &Connection, b: &BucketRow, chain: &[String], mut row: Row, rw: &ReplicaWrite, now: i64) -> Result<Row> {
    if Mode::of(b) != Mode::Enabled {
        return Err(StoreError::InvalidRequest("A replica can only be written to a bucket with versioning enabled".into()));
    }
    let valid = rw.version_id.len() == 32 && rw.version_id.bytes().all(|x| x.is_ascii_lowercase() || x.is_ascii_digit());
    if rw.version_id != "null" && !valid {
        return Err(StoreError::InvalidArgument(format!("Invalid replica version id {}", rw.version_id)));
    }
    if row.delete_marker {
        row.lock = ObjectLock::default();
    } else {
        versioning::apply_lock(b, &mut row.lock, now)?;
    }
    row.modified_at = rw.modified_at;
    row.is_null = rw.version_id == "null";
    row.vid = if row.is_null { String::new() } else { rw.version_id.clone() };
    let key = row.key.clone();
    let stored = versioning::restore(c, b, chain, &key, row, now)?;
    let name = if stored.delete_marker { "ObjectRemoved:DeleteMarkerCreated".to_string() } else { created() };
    let mut ch = Change::version(&name, &stored);
    ch.replicate = None;
    emit(c, b, ch, now)?;
    set_status(c, &b.id, &key, &stored.version_id(), Some("REPLICA"))?;
    Ok(stored)
}

/// The outcome of a delete (`DeleteObject`, lifecycle) as its event: `removed` is the family
/// (`ObjectRemoved` or `LifecycleExpiration`). User-made delete markers replicate.
pub(crate) fn emit_delete(c: &Connection, b: &BucketRow, key: &str, o: &DeleteOutcome, by_version: bool, removed: &str, now: i64) -> Result<()> {
    if !o.existed && !o.delete_marker {
        return Ok(());
    }
    if by_version && !o.existed {
        return Ok(());
    }
    let none = BTreeMap::new();
    let marker_created = o.delete_marker && !by_version;
    let name = if marker_created { format!("{removed}:DeleteMarkerCreated") } else { format!("{removed}:Delete") };
    let mut ch = Change::new(&name, key);
    ch.version_id = o.version_id.clone();
    if marker_created && removed == "ObjectRemoved" {
        ch.replicate = Some(&none);
    }
    emit(c, b, ch, now)
}

impl Store {
    // ---- Configuration ----

    /// The bucket's notification configuration (`None`: none).
    pub fn notifications(&self, bucket: &str) -> Result<Option<NotificationConfig>> {
        self.bucket_config(bucket, kind::NOTIFICATION, "")?.map(|v| Ok(serde_json::from_str(&v)?)).transpose()
    }

    /// Replace the bucket's notification configuration (`None` or an empty one removes it).
    /// The caller validated it ([`NotificationConfig::validate`]) and its destinations.
    pub async fn set_notifications(&self, bucket: &str, cfg: Option<&NotificationConfig>) -> Result<()> {
        let v = cfg.filter(|c| !c.is_empty()).map(rows::json).transpose()?;
        self.set_bucket_config(bucket, kind::NOTIFICATION, "", v.as_deref(), None).await
    }

    /// The bucket's replication configuration (`None`: none).
    pub fn replication(&self, bucket: &str) -> Result<Option<ReplicationConfig>> {
        self.bucket_config(bucket, kind::REPLICATION, "")?.map(|v| Ok(serde_json::from_str(&v)?)).transpose()
    }

    /// Set (`Some`) or remove (`None`) the bucket's replication configuration. Like S3, the
    /// bucket and every destination must have versioning enabled (checked in the same
    /// transaction). Rules with `ExistingObjectReplication` start a backfill of the versions
    /// already there.
    pub async fn set_replication(&self, bucket: &str, cfg: Option<&ReplicationConfig>) -> Result<()> {
        self.put_replication(bucket, cfg, None).await
    }

    /// [`Store::set_replication`], keeping who set the rules that send something new
    /// ([`ReplicationConfig::sends_anew`]).
    pub async fn set_replication_by(&self, bucket: &str, cfg: &ReplicationConfig, by: &crate::Setter) -> Result<()> {
        self.put_replication(bucket, Some(cfg), Some(by)).await
    }

    async fn put_replication(&self, bucket: &str, cfg: Option<&ReplicationConfig>, by: Option<&crate::Setter>) -> Result<()> {
        let now = self.now();
        self.write(|c| {
            let b = find_bucket(c, bucket)?;
            let stored = crate::config::bucket_config_row(c, &b.id, kind::REPLICATION, "")?;
            if let Some(by) = by {
                crate::setters::unmoved(by, &stored)?;
            }
            // One that no longer parses counts as none.
            let was: Option<ReplicationConfig> = stored.and_then(|v| serde_json::from_str(&v).ok());
            crate::setters::save_rules(c, &b.id, was.as_ref(), cfg, by, now)?;
            let Some(cfg) = cfg else {
                crate::sends::save(c, &b.id, kind::REPLICATION, "", None)?;
                c.execute("DELETE FROM bucket_config WHERE bucket_id = ?1 AND kind = ?2 AND id = ''", params![b.id, kind::REPLICATION])?;
                return Ok(());
            };
            if Mode::of(&b) != Mode::Enabled {
                return Err(StoreError::InvalidRequest("Versioning must be 'Enabled' on the bucket to apply a replication configuration".into()));
            }
            for r in &cfg.rules {
                // A bucket outside roll: its target must exist; its versioning was checked
                // (over the network) by the caller.
                if let Some(t) = &r.target {
                    if !crate::targets::exists(c, t)? {
                        return Err(StoreError::InvalidRequest(format!("no replication target {t}")));
                    }
                    continue;
                }
                can_hold_replicas(c, &b, &r.destination)?;
            }
            crate::sends::save(c, &b.id, kind::REPLICATION, "", Some(&rows::json(cfg)?))?;
            c.execute(
                "INSERT INTO bucket_config (bucket_id, kind, id, value) VALUES (?1, ?2, '', ?3) ON CONFLICT (bucket_id, kind, id) DO UPDATE SET value = excluded.value",
                params![b.id, kind::REPLICATION, rows::json(cfg)?],
            )?;
            self.events.has_status.store(true, Ordering::Relaxed);
            let fills: Vec<&ReplicationRule> = cfg.rules.iter().filter(|r| r.enabled && r.existing_objects).collect();
            if !fills.is_empty() {
                let first = take_seqs(c, fills.len() as i64)?;
                for (i, r) in fills.iter().enumerate() {
                    let task = BackfillTask { rule: r.id.clone(), ..Default::default() };
                    insert_event(c, first + i as i64, &b.id, "", &format!("backfill:{}", r.id), BACKFILL, &rows::json(&task)?, now)?;
                }
            }
            Ok(())
        })
        .await
    }

    /// Every bucket with a replication configuration: `(bucket id, name, configuration)`.
    pub fn replication_configs(&self) -> Result<Vec<(String, String, ReplicationConfig)>> {
        self.read(|c| {
            let rows = c
                .prepare("SELECT b.id, b.name, bc.value FROM bucket_config bc JOIN buckets b ON b.id = bc.bucket_id WHERE bc.kind = 'replication' AND bc.id = '' ORDER BY b.name")?
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(|(id, name, v)| Ok((id, name, serde_json::from_str(&v)?))).collect()
        })
    }

    /// The bucket's webhook signing secret, created on first use (`rotate`: replaced).
    pub async fn webhook_secret(&self, bucket: &str, rotate: bool) -> Result<String> {
        if !rotate && let Some(s) = self.bucket_config(bucket, kind::WEBHOOK_SECRET, "")? {
            return Ok(s);
        }
        let fresh = random_id("whsec_") + &random_id("");
        self.write(|c| {
            let b = find_bucket(c, bucket)?;
            if !rotate && let Some(s) = crate::config::bucket_config_row(c, &b.id, kind::WEBHOOK_SECRET, "")? {
                return Ok(s);
            }
            c.execute(
                "INSERT INTO bucket_config (bucket_id, kind, id, value) VALUES (?1, ?2, '', ?3) ON CONFLICT (bucket_id, kind, id) DO UPDATE SET value = excluded.value",
                params![b.id, kind::WEBHOOK_SECRET, fresh],
            )?;
            Ok(fresh.clone())
        })
        .await
    }

    /// The bucket's webhook secret, if it has one (by bucket id: deliveries outlive renames
    /// and deletes).
    pub fn webhook_secret_of(&self, bucket_id: &str) -> Result<Option<String>> {
        self.read(|c| crate::config::bucket_config_row(c, bucket_id, kind::WEBHOOK_SECRET, ""))
    }

    // ---- The outbox ----

    /// Up to `limit` rows ready to go (due, and the oldest of their destination and key), in
    /// sequence order. Returns once everything read is durable, so nothing returned belongs to
    /// a write that may still fail.
    pub async fn due_events(&self, limit: usize) -> Result<Vec<PendingEvent>> {
        self.log.check_open()?;
        let now = self.now();
        let (rows, batch) = self.log.db.read_seen(|c| {
            Ok(c.prepare_cached(&format!(
                "SELECT {EVENT_COLS} FROM events e WHERE next_at <= ?1
                   AND NOT EXISTS (SELECT 1 FROM events p WHERE p.dest = e.dest AND p.key = e.key AND p.seq < e.seq)
                 ORDER BY next_at, seq LIMIT ?2"
            ))?
            .query_map(params![now, limit as i64], event_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        self.log.wait(batch).await?;
        Ok(rows)
    }

    /// Every row in the outbox (of one bucket, by id), oldest first, at most `limit`.
    pub fn pending_events(&self, bucket_id: Option<&str>, limit: usize) -> Result<Vec<PendingEvent>> {
        self.read(|c| {
            let rows = match bucket_id {
                Some(b) => c
                    .prepare(&format!("SELECT {EVENT_COLS} FROM events WHERE bucket_id = ?1 ORDER BY seq LIMIT ?2"))?
                    .query_map(params![b, limit as i64], event_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
                None => c.prepare(&format!("SELECT {EVENT_COLS} FROM events ORDER BY seq LIMIT ?1"))?.query_map([limit as i64], event_row)?.collect::<rusqlite::Result<Vec<_>>>()?,
            };
            Ok(rows)
        })
    }

    /// How many rows the outbox holds.
    pub fn events_backlog(&self) -> Result<u64> {
        self.read(|c| Ok(c.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))? as u64))
    }

    /// Rows that were delivered (or are dropped for good) go. A relaxed write: if it's lost in
    /// a crash, they're delivered again (at least once).
    pub fn events_done(&self, seqs: &[i64]) -> Result<()> {
        if seqs.is_empty() {
            return Ok(());
        }
        let now = self.now();
        self.write_relaxed(|c| {
            for s in seqs {
                remove_event(c, *s, now)?;
            }
            Ok(())
        })
    }

    /// A delivery failed: try again at `next_at` (a relaxed write).
    pub fn event_retry(&self, seq: i64, next_at: i64, error: &str) -> Result<()> {
        let error: String = error.chars().take(512).collect();
        self.write_relaxed(|c| {
            c.prepare_cached("UPDATE events SET attempts = attempts + 1, next_at = ?2, error = ?3 WHERE seq = ?1")?.execute(params![seq, next_at, error])?;
            Ok(())
        })
    }

    // ---- Replication ----

    /// The replication status S3 shows for a version (`PENDING`, `COMPLETED`, `FAILED` or
    /// `REPLICA`), if any.
    pub fn replication_status(&self, bucket_id: &str, key: &str, version_id: &str) -> Result<Option<String>> {
        if !self.events.has_status.load(Ordering::Relaxed) {
            return Ok(None);
        }
        self.read(|c| {
            Ok(c.prepare_cached("SELECT status FROM replication_status WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3")?
                .query_row(params![bucket_id, key, version_id], |r| r.get(0))
                .optional()?)
        })
    }

    /// Some replication status was written outside the outbox (a replica from another
    /// deployment): reads look them up from now on.
    pub(crate) fn mark_replication_status(&self) {
        self.events.has_status.store(true, Ordering::Relaxed);
    }

    pub(crate) fn load_event_state(&self) -> Result<()> {
        let any = self.read(|c| {
            Ok(c.prepare("SELECT 1 FROM replication_status LIMIT 1")?.exists([])? || c.prepare("SELECT 1 FROM bucket_config WHERE kind = 'replication' LIMIT 1")?.exists([])?)
        })?;
        self.events.has_status.store(any, Ordering::Relaxed);
        Ok(())
    }

    /// Apply a [`REPLICATE`] row: the replica shares the source version's blob (a new
    /// reference, no bytes copied) and keeps its version id, at its place in the destination's
    /// history. One durable transaction also sets both statuses and deletes the row, so a
    /// replica is written once however often this runs. An error means "try again".
    ///
    /// `asked`: the id of the bucket that was asked and takes it (`None`: there was none). If
    /// another has the name by now, that's an error too, and it's asked the next time.
    pub async fn replicate(&self, ev: &PendingEvent, asked: Option<&str>) -> Result<Replicated> {
        self.apply_replica(ev, Ok(asked)).await
    }

    /// End a [`REPLICATE`] row whose destination doesn't take the replica: nothing is written
    /// there, and the version is `FAILED` for `why`.
    pub async fn refuse_replica(&self, ev: &PendingEvent, why: &str) -> Result<Replicated> {
        self.apply_replica(ev, Err(why)).await
    }

    /// `asked`: the bucket that takes it, or why none does.
    async fn apply_replica(&self, ev: &PendingEvent, asked: std::result::Result<Option<&str>, &str>) -> Result<Replicated> {
        let task: ReplicateTask = serde_json::from_str(&ev.body)?;
        if task.target.is_some() {
            // Its bytes have to move: `s3-server` copies them, then calls
            // `finish_external_replication`.
            return Err(StoreError::internal("a replication row for a bucket outside roll can't be applied by the store alone"));
        }
        let now = self.now();
        let out = self
            .write(|c| {
                if !remove_event(c, ev.seq, now)? {
                    return Ok(Replicated::Skipped);
                }
                let Some(src) = find_bucket_id(c, &ev.bucket_id)? else { return Ok(Replicated::Skipped) };
                let chain = rows::chain(c, &src.id)?;
                let Some((row, _)) = versioning::find_version(c, &chain, &ev.key, &task.version_id)? else {
                    set_status(c, &src.id, &ev.key, &task.version_id, None)?;
                    return Ok(Replicated::Skipped);
                };
                let failed = |why: String| -> Result<Replicated> {
                    // A metadata sync that fails leaves the version's status as it was.
                    if !task.metadata {
                        set_status(c, &src.id, &ev.key, &task.version_id, Some("FAILED"))?;
                    } else {
                        metadata_done(c, &src.id, &ev.key, &task.version_id)?;
                    }
                    let mut ch = replication_change("Replication:OperationFailedReplication", &ev.key, &task, Some(&row));
                    ch.reason = Some(&why);
                    emit(c, &src, ch, now)?;
                    rtc_finished(c, &src, ev, &task, Some(&row), false, now)?;
                    Ok(Replicated::Failed(why))
                };
                let asked = match asked {
                    Ok(id) => id,
                    Err(why) => return failed(why.to_string()),
                };
                let dest = match find_bucket(c, &task.destination) {
                    Ok(d) => d,
                    Err(StoreError::NoSuchBucket(_)) => return failed(format!("DstBucketNotFound: the destination bucket {} doesn't exist", task.destination)),
                    Err(e) => return Err(e),
                };
                if let Some(why) = crate::sends::refused(c, &src.id, kind::REPLICATION, "", (&dest.name, &dest.id, dest.created_at), ev.created_at)? {
                    return failed(format!("DstBucketNotFound: {}", why.says(&dest.name)));
                }
                if asked != Some(dest.id.as_str()) {
                    return Err(StoreError::Conflict(format!("another bucket is called {} since it was asked", task.destination)));
                }
                if Mode::of(&dest) != Mode::Enabled {
                    return failed(format!("DstBucketUnversioned: versioning isn't enabled on the destination bucket {}", task.destination));
                }
                let dchain = rows::chain(c, &dest.id)?;
                if task.metadata {
                    return self.sync_replica_metadata(c, &src, &dest, &dchain, ev, &task, &row, now, failed);
                }
                // SSE-KMS versions are only in scope with `SseKmsEncryptedObjects`, as on S3.
                if let Some(blob) = &row.blob_id
                    && matches!(crate::sse::load(c, blob)?, Some(crate::sse::Encryption::Kms(_)))
                {
                    let rule = targets(c, &src.id)?.and_then(|(_, r)| r).and_then(|r| r.rules.into_iter().find(|x| x.id == task.rule));
                    if !rule.is_some_and(|r| r.sse_kms_objects()) {
                        set_status(c, &src.id, &ev.key, &task.version_id, None)?;
                        return Ok(Replicated::Skipped);
                    }
                }
                if versioning::find_version(c, &dchain, &ev.key, &task.version_id)?.is_none() {
                    // Refusals first, before anything changes: a new null version replaces the
                    // destination's, which must be deletable.
                    if row.is_null
                        && let Some((old, _)) = versioning::find_version(c, &dchain, &ev.key, "null")?
                        && let Err(e) = versioning::check_deletable(&old, now, false)
                    {
                        return failed(e.to_string());
                    }
                    let mut replica = row.clone();
                    if dest.object_lock.is_none() {
                        replica.lock = ObjectLock::default();
                    }
                    if task.owner_override {
                        replica.headers.acl = None;
                    }
                    if let Some(blob) = &replica.blob_id {
                        rows::add_ref(c, blob, 1, now)?;
                    }
                    let stored = versioning::restore(c, &dest, &dchain, &ev.key, replica, now)?;
                    let name = if stored.delete_marker { "ObjectRemoved:DeleteMarkerCreated" } else { "ObjectCreated:Put" };
                    let mut ch = Change::version(name, &stored);
                    ch.replicate = None; // replicas never replicate on (no chains, no loops)
                    ch.principal = Some("roll:replication");
                    emit(c, &dest, ch, now)?;
                }
                set_status(c, &dest.id, &ev.key, &task.version_id, Some("REPLICA"))?;
                complete_if_last(c, &src.id, &ev.key, &task.version_id)?;
                rtc_finished(c, &src, ev, &task, Some(&row), true, now)?;
                Ok(Replicated::Completed)
            })
            .await?;
        self.events.has_status.store(true, Ordering::Relaxed);
        Ok(out)
    }

    /// A metadata-only row between roll buckets: the replica (the same version id in the
    /// destination) takes the version's tags, ACL (unless the rule makes replicas the
    /// destination's) and, in a bucket with Object Lock, its retention and legal hold. A
    /// retention change that Object Lock forbids on the replica (shortening a COMPLIANCE one)
    /// fails. The row is already removed.
    #[allow(clippy::too_many_arguments)]
    fn sync_replica_metadata(
        &self,
        c: &Connection,
        src: &BucketRow,
        dest: &BucketRow,
        dchain: &[String],
        ev: &PendingEvent,
        task: &ReplicateTask,
        row: &Row,
        now: i64,
        failed: impl FnOnce(String) -> Result<Replicated>,
    ) -> Result<Replicated> {
        if versioning::find_version(c, dchain, &ev.key, &task.version_id)?.is_none() {
            return failed(format!("DstVersionNotFound: version {} of {} isn't in {}", task.version_id, ev.key, task.destination));
        }
        let lock = dest.object_lock.is_some();
        let applied = versioning::update_version(c, dest, dchain, &ev.key, Some(&task.version_id), now, |d| {
            d.headers.tags = row.headers.tags.clone();
            if !task.owner_override {
                d.headers.acl = row.headers.acl.clone();
            }
            if lock {
                versioning::check_retention_change(&d.lock, row.lock.mode.as_deref().zip(row.lock.retain_until), now, true)?;
                d.lock.mode = row.lock.mode.clone();
                d.lock.retain_until = row.lock.retain_until;
                if row.lock.legal_hold.is_some() {
                    d.lock.legal_hold = row.lock.legal_hold;
                }
            }
            Ok(())
        });
        match applied {
            Ok(_) => {}
            Err(StoreError::ObjectLocked(why)) => return failed(format!("DstPutRetentionNotPermitted: {why}")),
            Err(e) => return Err(e),
        }
        metadata_done(c, &src.id, &ev.key, &task.version_id)?;
        rtc_finished(c, src, ev, task, Some(row), true, now)?;
        Ok(Replicated::Completed)
    }

    /// Replication Time Control: rows queued longer than the threshold ago that haven't
    /// reported it yet report `OperationMissedThreshold` now (once: the row remembers), in one
    /// durable write. Returns how many.
    pub async fn replication_missed_threshold(&self) -> Result<usize> {
        let now = self.now();
        let due: Vec<PendingEvent> = self.read(|c| {
            Ok(c.prepare_cached(&format!(
                "SELECT {EVENT_COLS} FROM events WHERE kind = 'replicate' AND created_at < ?1
                   AND json_extract(body, '$.rtc') = 1 AND json_extract(body, '$.missed') IS NULL ORDER BY seq LIMIT 500"
            ))?
            .query_map([now - RTC_THRESHOLD_MS], event_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        if due.is_empty() {
            return Ok(0);
        }
        self.write(|c| {
            let mut n = 0;
            for ev in &due {
                let Ok(mut task) = serde_json::from_str::<ReplicateTask>(&ev.body) else { continue };
                // Still there (and not reported) inside this transaction.
                if !c.prepare_cached("SELECT 1 FROM events WHERE seq = ?1 AND json_extract(body, '$.missed') IS NULL")?.exists([ev.seq])? {
                    continue;
                }
                let Some(src) = find_bucket_id(c, &ev.bucket_id)? else { continue };
                let chain = rows::chain(c, &src.id)?;
                let row = versioning::find_version(c, &chain, &ev.key, &task.version_id)?.map(|(r, _)| r);
                emit(c, &src, replication_change("Replication:OperationMissedThreshold", &ev.key, &task, row.as_ref()), now)?;
                task.missed = true;
                c.prepare_cached("UPDATE events SET body = ?2 WHERE seq = ?1")?.execute(params![ev.seq, rows::json(&task)?])?;
                n += 1;
            }
            Ok(n)
        })
        .await
    }

    /// Give up on a [`REPLICATE`] row (it kept failing past the retention window): the source
    /// version is `FAILED`, and the row goes, in one durable write.
    pub async fn abandon_replication(&self, ev: &PendingEvent, why: &str) -> Result<()> {
        let task: ReplicateTask = serde_json::from_str(&ev.body)?;
        let now = self.now();
        self.write(|c| {
            if !remove_event(c, ev.seq, now)? {
                return Ok(());
            }
            if !task.metadata {
                set_status(c, &ev.bucket_id, &ev.key, &task.version_id, Some("FAILED"))?;
            } else {
                metadata_done(c, &ev.bucket_id, &ev.key, &task.version_id)?;
            }
            if let Some(src) = find_bucket_id(c, &ev.bucket_id)? {
                let mut ch = replication_change("Replication:OperationFailedReplication", &ev.key, &task, None);
                ch.reason = Some(why);
                emit(c, &src, ch, now)?;
                rtc_finished(c, &src, ev, &task, None, false, now)?;
            }
            Ok(())
        })
        .await
    }

    /// One step of a [`BACKFILL`] row: queue replication of up to 500 more versions already in
    /// the bucket (those without a replication status), then move its cursor on, or delete it
    /// when done. Returns whether it's done.
    pub async fn backfill(&self, ev: &PendingEvent) -> Result<bool> {
        let mut task: BackfillTask = serde_json::from_str(&ev.body)?;
        let now = self.now();
        let done = self
            .write(|c| {
                if !c.prepare_cached("SELECT 1 FROM events WHERE seq = ?1")?.exists([ev.seq])? {
                    return Ok(true);
                }
                let Some(b) = find_bucket_id(c, &ev.bucket_id)? else {
                    remove_event(c, ev.seq, now)?;
                    return Ok(true);
                };
                let rule = targets(c, &b.id)?.and_then(|(_, r)| r).and_then(|r| r.rules.into_iter().find(|x| x.id == task.rule && x.enabled && x.existing_objects));
                let Some(rule) = rule else {
                    remove_event(c, ev.seq, now)?;
                    return Ok(true);
                };
                let chain = rows::chain(c, &b.id)?;
                let q = VersionsQuery { prefix: rule.prefix().to_string(), key_marker: task.key_marker.clone(), version_id_marker: task.version_id_marker.clone(), max_keys: 500, ..Default::default() };
                let page = versioning::list_versions(c, &chain, &q)?;
                for v in &page.versions {
                    let has: bool = c.prepare_cached("SELECT 1 FROM replication_status WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3")?.exists(params![b.id, v.key, v.version_id])?;
                    if has {
                        continue;
                    }
                    let Some((row, _)) = versioning::find_version(c, &chain, &v.key, &v.version_id)? else { continue };
                    if !rule.matches(&v.key, &row.headers.tags) || (row.delete_marker && !rule.replicates_markers()) {
                        continue;
                    }
                    let seq = take_seqs(c, 1)?;
                    let t = ReplicateTask::new(&rule, &v.version_id, row.blob_id.is_some().then_some(row.size));
                    insert_event(c, seq, &b.id, &v.key, &format!("replicate:{}", rule.dest_key()), REPLICATE, &rows::json(&t)?, now)?;
                    set_status(c, &b.id, &v.key, &v.version_id, Some("PENDING"))?;
                }
                if !page.truncated {
                    remove_event(c, ev.seq, now)?;
                    return Ok(true);
                }
                task.key_marker = page.next_key_marker.clone();
                task.version_id_marker = page.next_version_id_marker.clone();
                c.execute("UPDATE events SET body = ?2 WHERE seq = ?1", params![ev.seq, rows::json(&task)?])?;
                Ok(false)
            })
            .await?;
        self.events.has_status.store(true, Ordering::Relaxed);
        Ok(done)
    }

    // ---- Inventory ----

    /// One page of an inventory report: the bucket's current versions (or, with
    /// `all_versions`, every version and delete marker) under `prefix`, after `after`
    /// (`(key, version id)` of the previous page's last entry). Returns the entries and where
    /// to resume (`None`: done).
    pub fn inventory_page(&self, bucket: &str, all_versions: bool, prefix: &str, after: Option<InventoryCursor>, limit: usize) -> Result<(Vec<InventoryEntry>, Option<InventoryCursor>)> {
        self.read(|c| {
            let b = find_bucket(c, bucket)?;
            let chain = rows::chain(c, &b.id)?;
            let status = |key: &str, vid: &str| -> Result<Option<String>> {
                Ok(c.prepare_cached("SELECT status FROM replication_status WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3")?
                    .query_row(params![b.id, key, vid], |r| r.get(0))
                    .optional()?)
            };
            let at_rest = self.sse_s3_at_rest();
            let entry = |r: &Row, latest: bool| -> Result<InventoryEntry> {
                let enc = match &r.blob_id {
                    Some(blob) => crate::sse::load(c, blob)?,
                    None => None,
                };
                let (encryption_status, bucket_key) = match &enc {
                    Some(crate::sse::Encryption::Customer { .. }) => ("SSE-C", false),
                    Some(crate::sse::Encryption::Kms(p)) => (if p.dsse { "DSSE-KMS" } else { "SSE-KMS" }, p.bucket_key == Some(true)),
                    None if at_rest => ("SSE-S3", false),
                    None => ("NOT-SSE", false),
                };
                Ok(InventoryEntry {
                    encryption_status: encryption_status.to_string(),
                    bucket_key,
                    key: r.key.clone(),
                    version_id: r.version_id(),
                    is_latest: latest,
                    delete_marker: r.delete_marker,
                    size: r.size,
                    modified_at: r.modified_at,
                    etag: r.etag.clone(),
                    multipart: r.parts > 0,
                    checksum_algorithm: r.checksum.as_ref().map(|x| x.algorithm.clone()),
                    lock: r.lock.clone(),
                    replication_status: status(&r.key, &r.version_id())?,
                })
            };
            let mut out = Vec::new();
            if !all_versions {
                let start = after.as_ref().map(|(k, _)| k.as_str());
                let mut m = rows::Merger::new(c, &chain, prefix, None, start);
                while out.len() < limit {
                    match m.next_entry()? {
                        Some(rows::Entry::Object(r)) => out.push(entry(&r, true)?),
                        Some(rows::Entry::Prefix(_)) => {}
                        None => return Ok((out, None)),
                    }
                }
                let next = out.last().map(|e| (e.key.clone(), e.version_id.clone()));
                return Ok((out, next));
            }
            let (km, vm) = after.map_or((None, None), |(k, v)| (Some(k), Some(v)));
            let q = VersionsQuery { prefix: prefix.to_string(), key_marker: km, version_id_marker: vm, max_keys: limit, ..Default::default() };
            let page = versioning::list_versions(c, &chain, &q)?;
            for v in &page.versions {
                if let Some((r, _)) = versioning::find_version(c, &chain, &v.key, &v.version_id)? {
                    out.push(entry(&r, v.is_latest)?);
                }
            }
            let next = if page.truncated { page.next_key_marker.zip(page.next_version_id_marker) } else { None };
            Ok((out, next))
        })
    }

    // ---- Job state ----

    /// A value kept for a background job (when it last ran, say).
    pub fn job_state(&self, name: &str) -> Result<Option<String>> {
        self.read(|c| Ok(c.query_row("SELECT v FROM state WHERE k = ?1", [format!("job:{name}")], |r| r.get(0)).optional()?))
    }

    /// Keep a value for a background job, durably.
    pub async fn set_job_state(&self, name: &str, value: &str) -> Result<()> {
        self.write(|c| {
            c.execute("INSERT INTO state (k, v) VALUES (?1, ?2) ON CONFLICT (k) DO UPDATE SET v = excluded.v", params![format!("job:{name}"), value])?;
            Ok(())
        })
        .await
    }
}

/// What an external replication (a destination outside roll) copies: the source version as it
/// is now.
#[derive(Clone, Debug)]
pub struct ReplicaSource {
    pub bucket: Bucket,
    pub task: ReplicateTask,
    /// The version; `blob_id` is empty for a delete marker.
    pub meta: ObjectMeta,
    pub delete_marker: bool,
    /// The blob's CRC32C, as S3 verified it when it was written.
    pub crc32c: u32,
    pub encryption: Option<crate::sse::Encryption>,
    /// The bucket's replication rule the row was queued for (`None`: it's gone since).
    pub rule: Option<ReplicationRule>,
    /// The version the target made of it earlier, if it was replicated already (metadata
    /// rows).
    pub target_version_id: Option<String>,
    /// Whether the source bucket has Object Lock (the version's retention and legal hold go
    /// with it).
    pub object_lock: bool,
}

/// Where a version was replicated to outside roll (`replica_versions`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReplicaVersion {
    /// The destination bucket.
    pub bucket: String,
    /// The replication target it's on.
    pub target: String,
    /// The replica's version id there (the source's own on another roll deployment; the
    /// target's own on AWS S3 and other services). `None`: the target didn't say (an
    /// unversioned answer).
    pub version_id: Option<String>,
    pub replicated_at: i64,
}

/// One destination's replication backlog (Replication Time Control's metrics).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReplicationBacklog {
    /// `OperationsPendingReplication`.
    pub operations: u64,
    /// `BytesPendingReplication`.
    pub bytes: u64,
    /// When the oldest pending version was queued (Unix ms).
    pub oldest_at: Option<i64>,
}

impl Store {
    /// The source of a [`REPLICATE`] row for a destination outside roll, read (not changed):
    /// `None` if there's nothing to replicate any more (the row, bucket or version is gone).
    pub fn replica_source(&self, ev: &PendingEvent) -> Result<Option<ReplicaSource>> {
        let task: ReplicateTask = serde_json::from_str(&ev.body)?;
        self.read(|c| {
            if !c.prepare_cached("SELECT 1 FROM events WHERE seq = ?1")?.exists([ev.seq])? {
                return Ok(None);
            }
            let Some(src) = find_bucket_id(c, &ev.bucket_id)? else { return Ok(None) };
            let chain = rows::chain(c, &src.id)?;
            let Some((row, _)) = versioning::find_version(c, &chain, &ev.key, &task.version_id)? else { return Ok(None) };
            let (crc32c, encryption) = match &row.blob_id {
                Some(blob) => {
                    let crc: i64 = c.query_row("SELECT crc32c FROM blobs WHERE id = ?1", [blob], |r| r.get(0))?;
                    (crc as u32, crate::sse::load(c, blob)?)
                }
                None => (0, None),
            };
            let rule = targets(c, &src.id)?.and_then(|(_, r)| r).and_then(|r| r.rules.into_iter().find(|x| x.id == task.rule));
            let delete_marker = row.delete_marker;
            let mut meta = if delete_marker {
                ObjectMeta {
                    key: row.key.clone(),
                    blob_id: String::new(),
                    size: 0,
                    etag: String::new(),
                    headers: ObjectHeaders::default(),
                    checksum: None,
                    parts: 0,
                    part_sizes: Vec::new(),
                    part_checksums: Vec::new(),
                    modified_at: row.modified_at,
                    version_id: row.version_id(),
                    lock: ObjectLock::default(),
                }
            } else {
                row.meta()?
            };
            meta.version_id = row.version_id();
            let target_version_id: Option<String> = c
                .prepare_cached("SELECT target_version_id FROM replica_versions WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3 AND dest = ?4")?
                .query_row(params![src.id, ev.key, task.version_id, task.dest_key()], |r| r.get(0))
                .optional()?
                .flatten();
            let object_lock = src.object_lock.is_some();
            let bucket = crate::store::bucket_view(c, src)?;
            Ok(Some(ReplicaSource { bucket, task: task.clone(), meta, delete_marker, crc32c, encryption, rule, target_version_id, object_lock }))
        })
    }

    /// Where a version was replicated to outside roll, and which version it became there.
    pub fn replica_versions(&self, bucket_id: &str, key: &str, version_id: &str) -> Result<Vec<ReplicaVersion>> {
        self.read(|c| {
            let rows = c
                .prepare_cached("SELECT dest, target_version_id, replicated_at FROM replica_versions WHERE bucket_id = ?1 AND key = ?2 AND version_id = ?3 ORDER BY dest")?
                .query_map(params![bucket_id, key, version_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .map(|(dest, version_id, replicated_at)| {
                    let (bucket, target) = dest.split_once('@').unwrap_or((dest.as_str(), ""));
                    ReplicaVersion { bucket: bucket.to_string(), target: target.to_string(), version_id, replicated_at }
                })
                .collect())
        })
    }

    /// End a [`REPLICATE`] row for a destination outside roll, in one durable write: `Ok`
    /// (the target has the version) makes the source `COMPLETED` once no other destination
    /// waits; `Err(why)` makes it `FAILED` with an `OperationFailedReplication` event. `None`:
    /// out of the rule's scope after all (an SSE-KMS version without `SseKmsEncryptedObjects`),
    /// no status. Returns how it ended (`Skipped` if the row was gone already).
    pub async fn finish_external_replication(&self, ev: &PendingEvent, outcome: Option<std::result::Result<Option<String>, String>>) -> Result<Replicated> {
        let task: ReplicateTask = serde_json::from_str(&ev.body)?;
        let now = self.now();
        let out = self
            .write(|c| {
                if !remove_event(c, ev.seq, now)? {
                    return Ok(Replicated::Skipped);
                }
                let src = find_bucket_id(c, &ev.bucket_id)?;
                match outcome {
                    None => {
                        if !task.metadata {
                            set_status(c, &ev.bucket_id, &ev.key, &task.version_id, None)?;
                        } else {
                            metadata_done(c, &ev.bucket_id, &ev.key, &task.version_id)?;
                        }
                        Ok(Replicated::Skipped)
                    }
                    Some(Ok(target_vid)) => {
                        if !task.metadata {
                            // Which version the target made of it: how the replica is found
                            // from its source (and kept in sync).
                            c.prepare_cached(
                                "INSERT INTO replica_versions (bucket_id, key, version_id, dest, target_version_id, replicated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                                 ON CONFLICT (bucket_id, key, version_id, dest) DO UPDATE SET target_version_id = excluded.target_version_id, replicated_at = excluded.replicated_at",
                            )?
                            .execute(params![ev.bucket_id, ev.key, task.version_id, task.dest_key(), target_vid, now])?;
                        }
                        if task.metadata {
                            metadata_done(c, &ev.bucket_id, &ev.key, &task.version_id)?;
                        } else {
                            complete_if_last(c, &ev.bucket_id, &ev.key, &task.version_id)?;
                        }
                        if let Some(src) = &src {
                            rtc_finished(c, src, ev, &task, None, true, now)?;
                        }
                        Ok(Replicated::Completed)
                    }
                    Some(Err(why)) => {
                        if !task.metadata {
                            set_status(c, &ev.bucket_id, &ev.key, &task.version_id, Some("FAILED"))?;
                        } else {
                            metadata_done(c, &ev.bucket_id, &ev.key, &task.version_id)?;
                        }
                        if let Some(src) = &src {
                            let mut ch = replication_change("Replication:OperationFailedReplication", &ev.key, &task, None);
                            ch.reason = Some(&why);
                            emit(c, src, ch, now)?;
                            rtc_finished(c, src, ev, &task, None, false, now)?;
                        }
                        Ok(Replicated::Failed(why))
                    }
                }
            })
            .await?;
        self.events.has_status.store(true, Ordering::Relaxed);
        Ok(out)
    }

    /// A bucket's pending replication by rule id: what S3's replication metrics report
    /// (`OperationsPendingReplication` counts metadata operations too; `BytesPendingReplication`
    /// the versions' sizes).
    pub fn replication_backlog(&self, bucket_id: &str) -> Result<BTreeMap<String, ReplicationBacklog>> {
        self.read(|c| {
            let rows = c
                .prepare_cached(
                    "SELECT coalesce(json_extract(body, '$.rule'), ''), count(*), coalesce(sum(json_extract(body, '$.size')), 0), min(created_at) FROM events
                     WHERE bucket_id = ?1 AND kind = 'replicate' GROUP BY 1",
                )?
                .query_map([bucket_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows.into_iter().map(|(rule, n, b, at)| (rule, ReplicationBacklog { operations: n.max(0) as u64, bytes: b.max(0) as u64, oldest_at: at })).collect())
        })
    }
}

/// A deleted bucket's replication statuses and replica mappings go with it (its outbox rows
/// are still delivered).
pub(crate) fn drop_bucket(c: &Connection, bucket_id: &str) -> Result<()> {
    c.execute("DELETE FROM replication_status WHERE bucket_id = ?1", [bucket_id])?;
    c.execute("DELETE FROM replica_versions WHERE bucket_id = ?1", [bucket_id])?;
    Ok(())
}

/// Where an inventory listing resumes: `(key, version id)` of the last entry.
pub type InventoryCursor = (String, String);

/// One line of an inventory report.
#[derive(Clone, Debug)]
pub struct InventoryEntry {
    pub key: String,
    pub version_id: String,
    pub is_latest: bool,
    pub delete_marker: bool,
    pub size: u64,
    pub modified_at: i64,
    pub etag: String,
    pub multipart: bool,
    pub checksum_algorithm: Option<String>,
    pub lock: ObjectLock,
    pub replication_status: Option<String>,
    /// S3 inventory's `EncryptionStatus`: `SSE-S3`, `SSE-C`, `SSE-KMS`, `DSSE-KMS`, or `NOT-SSE`
    /// on a backing store that doesn't encrypt at rest.
    pub encryption_status: String,
    /// `BucketKeyStatus`: `ENABLED` for SSE-KMS with a bucket key.
    pub bucket_key: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_patterns() {
        assert!(event_matches("s3:ObjectCreated:*", "ObjectCreated:Put"));
        assert!(event_matches("s3:ObjectCreated:*", "ObjectCreated:CompleteMultipartUpload"));
        assert!(!event_matches("s3:ObjectCreated:*", "ObjectCreatedX:Put"));
        assert!(event_matches("s3:ObjectRemoved:DeleteMarkerCreated", "ObjectRemoved:DeleteMarkerCreated"));
        assert!(!event_matches("s3:ObjectRemoved:Delete", "ObjectRemoved:DeleteMarkerCreated"));
        assert!(!event_matches("ObjectCreated:*", "ObjectCreated:Put"));
        assert!(event_matches("s3:LifecycleTransition", "LifecycleTransition"));
        let overlap = |a, b| event_type(a).unwrap().1 & event_type(b).unwrap().1 != 0;
        // Two types share an event if they're the same, or of one family and one of them is all of it.
        for a in EVENT_TYPES {
            for b in EVENT_TYPES {
                let family = |e: &str| e.split(':').nth(1).unwrap().to_string();
                assert_eq!(overlap(a, b), a == b || (family(a) == family(b) && (a.ends_with(":*") || b.ends_with(":*"))), "{a} {b}");
            }
        }
        assert!(event_type("s3:ObjectCreated:").is_none() && event_type("s3:Nope:*").is_none());
    }

    fn target(id: &str, events: &[&str], prefix: Option<&str>, suffix: Option<&str>) -> NotificationTarget {
        NotificationTarget {
            id: id.into(),
            kind: "queue".into(),
            destination: "arn:roll:queues:/:q".into(),
            events: events.iter().map(|e| e.to_string()).collect(),
            prefix: prefix.map(Into::into),
            suffix: suffix.map(Into::into),
        }
    }

    #[test]
    fn notification_rules() {
        let check = |ts: Vec<NotificationTarget>| NotificationConfig { configurations: ts, event_bridge: false }.validate();
        assert!(check(vec![target("a", &["s3:ObjectCreated:*"], Some("img/"), None), target("b", &["s3:ObjectCreated:*"], Some("doc/"), None)]).is_ok());
        assert!(check(vec![target("a", &["s3:ObjectCreated:*"], Some("img/"), None), target("b", &["s3:ObjectCreated:Put"], Some("img/x"), None)]).unwrap_err().contains("overlap"));
        assert!(check(vec![target("a", &["s3:ObjectCreated:*"], None, Some(".jpg")), target("b", &["s3:ObjectCreated:*"], None, Some(".png"))]).is_ok());
        assert!(check(vec![target("a", &["s3:ObjectCreated:*"], None, None), target("b", &["s3:ObjectRemoved:*"], None, None)]).is_ok());
        assert!(check(vec![target("a", &["s3:Nope"], None, None)]).unwrap_err().contains("not supported"));
        assert!(check(vec![target("a", &["s3:TestEvent"], None, None)]).unwrap_err().contains("not supported"));
        // As many as S3 takes, and a type named again is kept once, in its first place.
        let many = |n: usize| (0..n).map(|i| target(&format!("t{i}"), &["s3:ObjectCreated:*"], Some(&format!("{i:03}/")), None)).collect::<Vec<_>>();
        assert!(check(many(100)).is_ok());
        assert!(check(many(101)).unwrap_err().contains("at most 100 "));
        let again = ["s3:ObjectRemoved:*", "s3:ObjectCreated:Put", "s3:ObjectRemoved:*", "s3:ObjectCreated:Put"];
        let mut c = NotificationConfig { configurations: vec![target("a", &again, None, None)], event_bridge: false };
        c.validate().unwrap();
        assert_eq!(c.configurations[0].events, again[..2]);
        assert!(check(vec![target("a", &[], None, None)]).is_err());
        assert!(check(vec![target("a", &["s3:ObjectCreated:*"], None, None), target("a", &["s3:ObjectRemoved:*"], None, None)]).is_err());
        let mut c = NotificationConfig { configurations: vec![target("", &["s3:ObjectCreated:*"], Some(""), None)], event_bridge: false };
        c.validate().unwrap();
        assert!(!c.configurations[0].id.is_empty(), "ids are generated");
        assert_eq!(c.configurations[0].prefix, None, "empty filters are no filter");
        let t = target("a", &["s3:ObjectCreated:*"], Some("img/"), Some(".jpg"));
        assert!(t.matches("ObjectCreated:Put", "img/a.jpg"));
        assert!(!t.matches("ObjectCreated:Put", "img/a.png"));
        assert!(!t.matches("ObjectRemoved:Delete", "img/a.jpg"));
    }

    #[test]
    fn replication_rules() {
        let rule = |id: &str, p: Option<i64>| ReplicationRule { id: id.into(), priority: p, enabled: true, filter: Some(RuleFilter::default()), destination: "dst".into(), ..Default::default() };
        let mut c = ReplicationConfig { role: String::new(), rules: vec![rule("a", Some(1)), rule("b", Some(1))] };
        assert!(c.validate("src").unwrap_err().contains("priority"));
        c.rules[1].priority = Some(2);
        c.validate("src").unwrap();
        assert!(c.validate("dst").unwrap_err().contains("same as the source"));
        c.rules[0].filter = Some(RuleFilter { prefix: Some("x".repeat(1025)), ..Default::default() });
        assert!(c.validate("src").unwrap_err().contains("at most 1024 bytes"));
        c.rules[0].filter = Some(RuleFilter { prefix: Some("x".repeat(1024)), ..Default::default() });
        c.validate("src").unwrap();
        let mut tags = BTreeMap::new();
        let r = ReplicationRule { filter: Some(RuleFilter { prefix: Some("a/".into()), tags: vec![("k".into(), "v".into())], and: true }), ..rule("x", None) };
        assert!(!r.matches("a/1", &tags));
        tags.insert("k".into(), "v".into());
        assert!(r.matches("a/1", &tags));
        assert!(!r.matches("b/1", &tags));
        assert!(!r.replicates_markers());
        assert!(ReplicationRule { legacy_prefix: Some(String::new()), ..Default::default() }.replicates_markers());
        assert_eq!(sequencer(255), "0000000000000000FF");
        let r = ReplicationRule {
            source_selection: Some("<SourceSelectionCriteria><SseKmsEncryptedObjects><Status>Enabled</Status></SseKmsEncryptedObjects><ReplicaModifications><Status>Disabled</Status></ReplicaModifications></SourceSelectionCriteria>".into()),
            destination_extra: Some("<EncryptionConfiguration><ReplicaKmsKeyID> arn:k </ReplicaKmsKeyID></EncryptionConfiguration><Metrics><Status>Enabled</Status></Metrics>".into()),
            ..Default::default()
        };
        assert!(r.sse_kms_objects() && !r.replica_modifications());
        assert!(r.metrics() && !r.replication_time());
        assert_eq!(r.replica_kms_key().as_deref(), Some("arn:k"));
        assert!(!ReplicationRule::default().metrics());
        assert_eq!(xml_section("<A><B>x</B></A>", "B"), Some("x"));
        assert_eq!(xml_section("<A/>", "B"), None);
    }
}
