//! Which bucket another bucket's access logs, replicas and inventory reports go to.
//!
//! Their settings name it. Once that bucket is deleted, the next of its name can be somebody else's. So
//! the id of the bucket there was when the setting was made is kept, and nothing goes to another one.
//! Changing the setting doesn't change that while it names the same bucket (a form sends every rule when
//! one changes): to send to the next bucket, its owner says so ([`Store::send_to_new`]), or takes the
//! setting out and sets it again.
//!
//! The ids are rows of `state` (`ties:sends:<source's id>:<kind>:<config id>`: `{name: id or null}`), not a
//! column: a server from before them can still read the log, and leaves them alone. What it saved gets one
//! when a node next takes the log over ([`tie_sends`]).

use crate::config::kind;
use crate::error::{Result, StoreError};
use crate::events::{ReplicationConfig, xml_section};
use crate::model::Bucket;
use crate::rows;
use crate::setters::{self, Setter};
use crate::store::{Store, find_bucket};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const SENDS: &str = "ties:sends:";
const KINDS: [&str; 3] = [kind::LOGGING, kind::REPLICATION, kind::INVENTORY];
/// Lines logged at a takeover. The rest is a number.
const LISTED: usize = 20;

/// Each name and the id of the bucket that was meant; `None`: there was none of that name.
type Ties = BTreeMap<String, Option<String>>;

/// Why a setting sends nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unsent {
    /// The bucket was deleted.
    Gone,
    /// It was deleted, and another has the name now.
    Replaced,
    /// There was none of that name when the setting was made. Somebody made it since.
    Later,
    /// There was none, and there's none now.
    Missing,
    /// It's there, and its bucket policy doesn't take what's sent (`s3-server` asks it, never the store).
    NotAllowed,
}

impl Unsent {
    /// For the source's owner, about the bucket `name`.
    pub fn says(self, name: &str) -> String {
        match self {
            Self::Gone => format!("the bucket {name} was deleted"),
            Self::Replaced => format!("the bucket {name} was deleted, and another has its name now. To send to that one, take the setting out and set it again"),
            Self::Later => format!("the bucket {name} was made after the setting. To send to it, take the setting out and set it again"),
            Self::Missing => format!("there's no bucket {name}"),
            Self::NotAllowed => format!("the bucket policy of {name} doesn't allow it. Whoever runs that bucket can change that"),
        }
    }
}

/// A setting that sends nothing, because the bucket it was made for isn't there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotSent {
    /// `logging`, `replication` or `inventory`.
    pub kind: String,
    /// Which one, of those a bucket can have several of (inventory).
    pub id: String,
    /// The bucket it names.
    pub bucket: String,
    pub why: Unsent,
    /// The id of the bucket that has the name now, if there's one it could be sent to instead.
    pub now: Option<String>,
}

/// Why nothing goes to the bucket `now`, the one that has the name, when `tied` was meant.
fn unsent(tied: &Option<String>, now: &Option<String>) -> Option<Unsent> {
    match (tied, now) {
        (Some(tied), Some(now)) if tied == now => None,
        (Some(_), Some(_)) => Some(Unsent::Replaced),
        (Some(_), None) => Some(Unsent::Gone),
        (None, Some(_)) => Some(Unsent::Later),
        (None, None) => Some(Unsent::Missing),
    }
}

fn row(source: &str, kind: &str, id: &str) -> String {
    format!("{SENDS}{source}:{kind}:{id}")
}

/// The buckets of this deployment that a setting sends to.
fn names(kind: &str, value: &str) -> BTreeSet<String> {
    match kind {
        kind::LOGGING => serde_json::from_str::<serde_json::Value>(value).ok().and_then(|v| v["target_bucket"].as_str().map(String::from)).into_iter().collect(),
        kind::REPLICATION => serde_json::from_str::<ReplicationConfig>(value).unwrap_or_default().rules.into_iter().filter(|r| r.target.is_none()).map(|r| r.destination).collect(),
        kind::INVENTORY => xml_section(value, "S3BucketDestination").and_then(|d| xml_section(d, "Bucket")).and_then(|b| b.strip_prefix("arn:aws:s3:::")).map(String::from).into_iter().collect(),
        _ => BTreeSet::new(),
    }
}

fn parse(ties: Option<&str>) -> Ties {
    ties.and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default()
}

fn put(c: &Connection, row: &str, ties: &Ties) -> Result<()> {
    c.execute("INSERT INTO state (k, v) VALUES (?1, ?2) ON CONFLICT (k) DO UPDATE SET v = excluded.v", params![row, rows::json(ties)?])?;
    Ok(())
}

/// The id of the bucket that has the name now, if it's this request's by that name ([`crate::named`]).
fn bucket_id(c: &Connection, name: &str) -> Result<Option<String>> {
    let id: Option<String> = c.prepare_cached("SELECT id FROM buckets WHERE name = ?1")?.query_row([name], |r| r.get(0)).optional()?;
    Ok(id.filter(|id| crate::named::is(name, id)))
}

fn ties(c: &Connection, row: &str) -> Result<Ties> {
    let v: Option<String> = c.prepare_cached("SELECT v FROM state WHERE k = ?1")?.query_row([row], |r| r.get(0)).optional()?;
    Ok(parse(v.as_deref()))
}

/// Keep which buckets a setting is for, in the write that saves it.
pub(crate) fn save(c: &Connection, source: &str, kind: &str, id: &str, value: Option<&str>) -> Result<()> {
    if !KINDS.contains(&kind) {
        return Ok(());
    }
    let row = row(source, kind, id);
    let Some(value) = value else {
        c.execute("DELETE FROM state WHERE k = ?1", [&row])?;
        return Ok(());
    };
    let before = ties(c, &row)?;
    let mut now = Ties::new();
    for n in names(kind, value) {
        let id = match before.get(&n) {
            Some(id) => id.clone(),
            None => bucket_id(c, &n)?,
        };
        now.insert(n, id);
    }
    put(c, &row, &now)
}

/// A new branch has its parent's settings, but for replication, and sends where they do.
pub(crate) fn copy(c: &Connection, from: &str, to: &str) -> Result<()> {
    for kind in [kind::LOGGING, kind::INVENTORY] {
        let (a, b) = (format!("{SENDS}{from}:{kind}:"), format!("{SENDS}{to}:{kind}:"));
        c.execute("INSERT INTO state (k, v) SELECT ?2 || substr(k, length(?1) + 1), v FROM state WHERE k >= ?1 AND k < ?3", params![a, b, format!("{SENDS}{from}:{kind};")])?;
    }
    Ok(())
}

/// The bucket and its settings are gone.
pub(crate) fn forget(c: &Connection, source: &str) -> Result<()> {
    c.execute("DELETE FROM state WHERE k >= ?1 AND k < ?2", [format!("{SENDS}{source}:"), format!("{SENDS}{source};")])?;
    Ok(())
}

/// Why what `source`'s setting sends to `name` isn't for the bucket `id`, made at `made`. `None`: it is.
/// Something from before the setting changed (`at`) may name a bucket that isn't in it any more: that's for
/// one there was.
pub(crate) fn refused(c: &Connection, source: &str, kind: &str, config: &str, (name, id, made): (&str, &str, i64), at: i64) -> Result<Option<Unsent>> {
    Ok(match ties(c, &row(source, kind, config))?.get(name) {
        Some(Some(tied)) => (tied != id).then_some(Unsent::Replaced),
        Some(None) => Some(Unsent::Later),
        None => (made > at).then_some(Unsent::Replaced),
    })
}

/// Settings without an id (from before there were any, or saved by an older server since) are for the
/// bucket that has the name now, or for none. Runs when a node takes the log over, before it serves.
pub(crate) async fn tie_sends(s: &Store) -> Result<()> {
    type Rows = Vec<(String, Option<Ties>)>;
    let find = |c: &Connection| -> Result<(Rows, Vec<(String, String)>)> {
        let mut there: BTreeMap<String, Ties> = c
            .prepare("SELECT k, v FROM state WHERE k >= 'ties:sends:' AND k < 'ties:sends;'")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, parse(r.get::<_, Option<String>>(1)?.as_deref()))))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut change, mut other) = (Rows::new(), Vec::new());
        let mut q = c.prepare("SELECT bucket_id, kind, id, value FROM bucket_config WHERE kind IN (?1, ?2, ?3)")?;
        let mut all = q.query(KINDS)?;
        while let Some(r) = all.next()? {
            let (source, kind, id, value): (String, String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let row = row(&source, &kind, &id);
            let had = there.remove(&row);
            let mut ties = had.clone().unwrap_or_default();
            let names = names(&kind, &value);
            ties.retain(|n, _| names.contains(n));
            for n in names {
                let now = bucket_id(c, &n)?;
                if let Some(Some(was)) = ties.get(&n) {
                    if now.as_ref().is_some_and(|now| now != was) {
                        other.push((source.clone(), format!("{kind} to {n}")));
                    }
                } else {
                    ties.entry(n).or_insert(now);
                }
            }
            if had.as_ref() != Some(&ties) {
                change.push((row, Some(ties)));
            }
        }
        // Those of settings an older server took out.
        change.extend(there.into_keys().map(|row| (row, None)));
        Ok((change, other))
    };
    let (change, mut other) = s.read(find)?;
    if !change.is_empty() {
        other = s
            .write(|c| {
                let (change, other) = find(c)?;
                for (row, ties) in &change {
                    match ties {
                        Some(t) => put(c, row, t)?,
                        None => drop(c.execute("DELETE FROM state WHERE k = ?1", [row])?),
                    }
                }
                Ok(other)
            })
            .await?;
    }
    for (bucket, what) in other.iter().take(LISTED) {
        tracing::warn!(bucket, what, "storage: nothing is sent: the bucket it was for is gone, and another has its name now");
    }
    if other.len() > LISTED {
        tracing::warn!(all = other.len(), more = other.len() - LISTED, "storage: more settings like the last {LISTED} send nothing");
    }
    Ok(())
}

impl Store {
    /// The bucket called `name` that `source`'s setting sends to. Fails when there's none, and when it
    /// isn't the one the setting was made for. `at`: when what's sent was made.
    pub fn sent_to(&self, source: &str, kind: &str, config: &str, name: &str, at: i64) -> Result<Bucket> {
        let b = self.bucket(name)?;
        let source = self.bucket(source).map(|s| s.id).unwrap_or_default();
        if let Some(why) = self.read(|c| refused(c, &source, kind, config, (name, &b.id, b.created_at), at))? {
            return Err(StoreError::InvalidRequest(why.says(name)));
        }
        Ok(b)
    }

    /// The bucket's settings that send nothing, and why.
    pub fn not_sent(&self, source: &Bucket) -> Result<Vec<NotSent>> {
        self.read(|c| {
            let prefix = format!("{SENDS}{}:", source.id);
            let rows = c
                .prepare_cached("SELECT k, v FROM state WHERE k >= ?1 AND k < ?2")?
                .query_map([&prefix, &format!("{SENDS}{};", source.id)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut out = Vec::new();
            for (row, v) in rows {
                let Some((kind, id)) = row[prefix.len()..].split_once(':') else { continue };
                for (name, tied) in parse(Some(&v)) {
                    let now = bucket_id(c, &name)?;
                    let Some(why) = unsent(&tied, &now) else { continue };
                    out.push(NotSent { kind: kind.into(), id: id.into(), bucket: name, why, now });
                }
            }
            Ok(out)
        })
    }

    /// Why what the setting `config` of bucket `source` (its id) sends to `name` goes nowhere, as far as
    /// the store knows.
    pub fn unsent(&self, source: &str, kind: &str, config: &str, name: &str) -> Result<Option<Unsent>> {
        self.read(|c| Ok(match ties(c, &row(source, kind, config))?.get(name) {
            Some(tied) => unsent(tied, &bucket_id(c, name)?),
            None => None,
        }))
    }

    /// Send to the bucket `to` (its id), which has the name `name` now, what `source`'s setting `config`
    /// sent to an earlier one. The setting stays as it is, and `by` is who set what goes there. What was
    /// written in between isn't sent.
    pub async fn send_to_new(&self, source: &str, kind: &str, config: &str, name: &str, to: &str, by: &Setter) -> Result<()> {
        let now = self.now();
        self.write(|c| {
            let b = find_bucket(c, source)?;
            let stored = crate::config::bucket_config_row(c, &b.id, kind, config)?;
            setters::unmoved(by, &stored)?;
            let row = row(&b.id, kind, config);
            let mut ties = ties(c, &row)?;
            let (Some(stored), Some(tied)) = (stored, ties.get_mut(name)) else {
                return Err(StoreError::InvalidRequest(format!("bucket {source} has no such setting that sends to {name}")));
            };
            if bucket_id(c, name)?.as_deref() != Some(to) {
                return Err(StoreError::Conflict(format!("the bucket {name} isn't the one it was when you looked. Look again")));
            }
            *tied = Some(to.into());
            put(c, &row, &ties)?;
            match kind {
                kind::REPLICATION => {
                    crate::events::can_hold_replicas(c, &b, name)?;
                    let cfg: ReplicationConfig = serde_json::from_str(&stored)?;
                    for r in cfg.rules.iter().filter(|r| r.target.is_none() && r.destination == name) {
                        setters::save(c, &b.id, kind, &r.id, name, &by.by, now)?;
                    }
                }
                kind::INVENTORY => setters::save(c, &b.id, kind, config, name, &by.by, now)?,
                _ => {}
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{PendingEvent, Replicated, ReplicationRule};
    use crate::model::{BucketUpdate, NewObject, ObjectHeaders, WriteCondition};
    use crate::store::StoreConfig;

    const INVENTORY: &str = "<Destination><S3BucketDestination><Bucket>arn:aws:s3:::dest</Bucket></S3BucketDestination></Destination>";
    const LOGGING: &str = r#"{"target_bucket":"dest","target_prefix":""}"#;

    fn rule(id: &str, to: &str) -> ReplicationRule {
        ReplicationRule { id: id.into(), enabled: true, legacy_prefix: Some(String::new()), destination: to.into(), ..Default::default() }
    }

    async fn versioned(s: &Store, name: &str) {
        s.create_bucket(name, Default::default()).await.unwrap();
        s.update_bucket(name, BucketUpdate { versioning: Some("Enabled".into()), ..Default::default() }).await.unwrap();
    }

    /// The settings of `from` that send nothing.
    fn not(s: &Store) -> Vec<(String, Unsent)> {
        s.not_sent(&s.bucket("from").unwrap()).unwrap().into_iter().map(|n| (n.kind, n.why)).collect()
    }

    /// Logs, replicas and reports go to the bucket that was meant, never to the next one of its name: not
    /// after a takeover, nor when the same is saved again, but once it's set anew.
    #[tokio::test]
    async fn nothing_is_sent_to_the_next_bucket_of_a_name() {
        let backend = crate::backend::test_backend("unit-sends").await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = |n: &str| StoreConfig::new(dir.path().join(n)).manual();
        let s = Store::open(cfg("a"), backend.clone()).await.unwrap();
        for b in ["from", "dest", "else"] {
            versioned(&s, b).await;
        }
        let rules = |all: &[ReplicationRule]| ReplicationConfig { role: "r".into(), rules: all.to_vec() };
        let set = async |s: &Store| {
            s.set_replication("from", Some(&rules(&[rule("one", "dest")]))).await.unwrap();
            s.set_bucket_config("from", kind::LOGGING, "", Some(LOGGING), None).await.unwrap();
            s.set_bucket_config("from", kind::INVENTORY, "all", Some(INVENTORY), None).await.unwrap();
        };
        set(&s).await;
        let to = |s: &Store, from: &str| [(kind::LOGGING, ""), (kind::INVENTORY, "all")].map(|(k, id)| s.sent_to(from, k, id, "dest", 0).is_ok());
        assert_eq!((to(&s, "from"), not(&s)), ([true; 2], vec![]));
        s.branch_bucket("from", "from-pr1").await.unwrap();
        assert_eq!(to(&s, "from-pr1"), [true; 2], "a branch logs where its parent does");

        s.delete_bucket("dest", false).await.unwrap();
        assert_eq!(not(&s), ["inventory", "logging", "replication"].map(|k| (k.to_string(), Unsent::Gone)));
        versioned(&s, "dest").await;
        let shut = ["inventory", "logging", "replication"].map(|k| (k.to_string(), Unsent::Replaced));
        assert_eq!((to(&s, "from"), to(&s, "from-pr1"), not(&s)), ([false; 2], [false; 2], shut.to_vec()));
        let blob = s.new_blob();
        let up = s.put_blob(&blob, &s.bucket("from").unwrap().id, "k", crate::bytes_body(bytes::Bytes::from_static(b"x")), 1, None).await.unwrap();
        let new = NewObject { blob_id: blob, size: up.size, crc32c: up.crc32c, etag: "x".into(), headers: ObjectHeaders::default(), checksum: None };
        s.commit_put("from", "k", new, &WriteCondition::none()).await.unwrap();
        let due: Vec<PendingEvent> = s.due_events(10).await.unwrap();
        assert!(matches!(s.replicate(&due[0], None).await.unwrap(), Replicated::Failed(why) if why.contains("another has its name now")));

        // Another rule beside it, which is off now, and the same again.
        let off = ReplicationRule { enabled: false, ..rule("one", "dest") };
        s.set_replication("from", Some(&rules(&[off, rule("two", "else")]))).await.unwrap();
        s.set_bucket_config("from", kind::LOGGING, "", Some(LOGGING), None).await.unwrap();
        assert_eq!(not(&s), shut);
        s.close().await;
        let s = Store::open(cfg("b"), backend.clone()).await.unwrap();
        assert_eq!(not(&s), shut, "a takeover changes none");

        // Its owner says that the new one is meant: for one setting, and for the bucket they saw.
        let src = s.bucket("from").unwrap().id;
        let ann = |k: &str, id: &str| Setter { by: "usr_ann".into(), seen: s.bucket_config("from", k, id).unwrap() };
        let new = s.bucket("dest").unwrap().id;
        assert!(matches!(s.send_to_new("from", kind::INVENTORY, "all", "dest", "another", &ann(kind::INVENTORY, "all")).await, Err(StoreError::Conflict(_))));
        assert!(matches!(s.send_to_new("from", kind::INVENTORY, "all", "else", &new, &ann(kind::INVENTORY, "all")).await, Err(StoreError::InvalidRequest(_))));
        s.send_to_new("from", kind::INVENTORY, "all", "dest", &new, &ann(kind::INVENTORY, "all")).await.unwrap();
        s.send_to_new("from", kind::REPLICATION, "", "dest", &new, &ann(kind::REPLICATION, "")).await.unwrap();
        assert_eq!((to(&s, "from"), not(&s)), ([false, true], vec![shut[1].clone()]));
        let by = |k: &str, id: &str, to: &str| s.set_by(&src, k, id, to, None).unwrap();
        assert_eq!((by(kind::INVENTORY, "all", "dest").as_deref(), by(kind::REPLICATION, "one", "dest").as_deref(), by(kind::REPLICATION, "two", "else")), (Some("usr_ann"), Some("usr_ann"), None));

        // Taken out and set again.
        s.set_replication("from", None).await.unwrap();
        s.set_bucket_config("from", kind::LOGGING, "", None, None).await.unwrap();
        set(&s).await;
        assert_eq!((to(&s, "from"), not(&s)), ([true; 2], vec![]));

        // Made ahead of its bucket: that one may be anybody's too.
        s.set_bucket_config("else", kind::INVENTORY, "all", Some(&INVENTORY.replace(":dest<", ":ahead<")), None).await.unwrap();
        let ahead = |s: &Store| s.not_sent(&s.bucket("else").unwrap()).unwrap()[0].why;
        assert_eq!(ahead(&s), Unsent::Missing);
        versioned(&s, "ahead").await;
        assert_eq!(ahead(&s), Unsent::Later);
        s.delete_bucket("else", true).await.unwrap();

        // From a server before this: no ids yet, and they get those of the buckets there are.
        s.write(|c| Ok(c.execute_batch("DELETE FROM state WHERE k LIKE 'ties:sends:%'")?)).await.unwrap();
        assert_eq!(to(&s, "from"), [false; 2]);
        s.close().await;
        let s = Store::open(cfg("c"), backend.clone()).await.unwrap();
        assert_eq!((to(&s, "from"), not(&s)), ([true; 2], vec![]));
        s.delete_bucket("from-pr1", true).await.unwrap();
        s.delete_bucket("from", true).await.unwrap();
        let left: i64 = s.read(|c| Ok(c.query_row("SELECT count(*) FROM state WHERE k LIKE 'ties:sends:%'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(left, 0);
    }
}
