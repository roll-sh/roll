//! Who set a setting that sends a bucket's contents into another bucket: a replication rule or an
//! inventory report (docs/storage/architecture.md, "Which buckets may be sent to").
//!
//! A row of `state` a setting (`sends:by:<source's id>:<kind>:<config or rule id>`), not a field of
//! it: S3 hands the settings back as they were put, and a server from before the rows leaves them
//! alone. Such a server can change a rule without its row, so a row says which bucket it's about and
//! counts for no other. Never a secret: a person's or a token's id, an ARN with a key's id, or
//! [`OPERATOR`].

use crate::config::{bucket_config_row, kind};
use crate::error::{Result, StoreError};
use crate::events::{ReplicationConfig, dest_key};
use crate::rows;
use crate::store::Store;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Whoever runs this roll (the admin token, or a daemon without one).
pub const OPERATOR: &str = "operator";

const ROWS: &str = "sends:by:";

/// Who sets a setting, and the setting that was there when it was decided whether they may.
#[derive(Clone, Debug)]
pub struct Setter {
    pub by: String,
    /// The stored value (`None`: there was none). If it's another by the time this one is saved,
    /// nothing is: what counted as unchanged may not be.
    pub seen: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Set {
    by: String,
    /// The destination (`events::dest_key`).
    to: String,
    at: i64,
}

fn rows_of(bucket_id: &str, kind: &str) -> String {
    format!("{ROWS}{bucket_id}:{kind}:")
}

pub(crate) fn save(c: &Connection, bucket_id: &str, kind: &str, id: &str, to: &str, by: &str, now: i64) -> Result<()> {
    let set = Set { by: by.into(), to: to.into(), at: now };
    c.execute("INSERT INTO state (k, v) VALUES (?1, ?2) ON CONFLICT (k) DO UPDATE SET v = excluded.v", params![format!("{}{id}", rows_of(bucket_id, kind)), rows::json(&set)?])?;
    Ok(())
}

fn delete(c: &Connection, bucket_id: &str, kind: &str, id: &str) -> Result<()> {
    c.execute("DELETE FROM state WHERE k = ?1", [format!("{}{id}", rows_of(bucket_id, kind))])?;
    Ok(())
}

/// Delete the rows whose key starts with `prefix`, which ends in a `:` (`;` is the next character).
fn delete_under(c: &Connection, prefix: &str) -> Result<()> {
    let end = format!("{};", &prefix[..prefix.len() - 1]);
    c.execute("DELETE FROM state WHERE k >= ?1 AND k < ?2", params![prefix, end])?;
    Ok(())
}

/// The source bucket is gone.
pub(crate) fn drop_bucket(c: &Connection, bucket_id: &str) -> Result<()> {
    delete_under(c, &format!("{ROWS}{bucket_id}:"))
}

/// A branch took over its parent's inventory configurations: whoever set them there.
pub(crate) fn copy_reports(c: &Connection, from: &str, to: &str) -> Result<()> {
    let (from, to) = (rows_of(from, kind::INVENTORY), rows_of(to, kind::INVENTORY));
    let end = format!("{};", &from[..from.len() - 1]);
    c.execute("INSERT OR REPLACE INTO state (k, v) SELECT ?2 || substr(k, ?4), v FROM state WHERE k >= ?1 AND k < ?3", params![from, to, end, from.len() as i64 + 1])?;
    Ok(())
}

/// An inventory configuration went.
pub(crate) fn drop_report(c: &Connection, bucket_id: &str, id: &str) -> Result<()> {
    delete(c, bucket_id, kind::INVENTORY, id)
}

/// Nothing changed since `by` was decided on: `now` is what's stored.
pub(crate) fn unmoved(by: &Setter, now: &Option<String>) -> Result<()> {
    if by.seen == *now {
        return Ok(());
    }
    Err(StoreError::Conflict("the setting was changed by another request just now. Read it and try again".into()))
}

/// `cfg` replaces `was`: the rules that send something new are `by`'s (nobody's we know without
/// one), the others stay whose they were, and what's gone has no row.
pub(crate) fn save_rules(c: &Connection, bucket_id: &str, was: Option<&ReplicationConfig>, cfg: Option<&ReplicationConfig>, by: Option<&Setter>, now: i64) -> Result<()> {
    let Some(cfg) = cfg else { return delete_under(c, &rows_of(bucket_id, kind::REPLICATION)) };
    for r in was.iter().flat_map(|w| &w.rules) {
        if !cfg.rules.iter().any(|n| n.id == r.id) {
            delete(c, bucket_id, kind::REPLICATION, &r.id)?;
        }
    }
    for r in cfg.sends_anew(was) {
        match by {
            Some(s) => save(c, bucket_id, kind::REPLICATION, &r.id, &r.dest_key(), &s.by, now)?,
            None => delete(c, bucket_id, kind::REPLICATION, &r.id)?,
        }
    }
    Ok(())
}

/// A setting that sends into another bucket ([`Store::sending`]).
#[derive(Clone, Debug)]
pub struct Sending {
    pub bucket_id: String,
    /// [`kind::LOGGING`], [`kind::REPLICATION`] or [`kind::INVENTORY`].
    pub kind: String,
    /// The inventory configuration's id (`""` for the others: replication's rules have theirs).
    pub id: String,
    pub value: String,
}

impl Store {
    /// Save an inventory configuration that writes its reports into bucket `to`. `anew`: it sends
    /// something it didn't before ([`Setter::by`] set it); otherwise it stays whose it was.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_inventory(&self, bucket: &str, id: &str, value: &str, to: &str, max: usize, by: &Setter, anew: bool) -> Result<()> {
        let now = self.now();
        self.write(|c| {
            let b = crate::store::find_bucket(c, bucket)?;
            unmoved(by, &bucket_config_row(c, &b.id, kind::INVENTORY, id)?)?;
            crate::config::put_row(c, &b, kind::INVENTORY, id, Some(value), Some(max), now)?;
            if anew {
                save(c, &b.id, kind::INVENTORY, id, to, &by.by, now)?;
            }
            Ok(())
        })
        .await
    }

    /// Who set the setting that sends from bucket `bucket_id` into `destination` (on a replication
    /// `target`, if it's outside roll). `None`: it's from before that was kept.
    pub fn set_by(&self, bucket_id: &str, kind: &str, id: &str, destination: &str, target: Option<&str>) -> Result<Option<String>> {
        let v: Option<String> = self.read(|c| Ok(c.prepare_cached("SELECT v FROM state WHERE k = ?1")?.query_row([format!("{}{id}", rows_of(bucket_id, kind))], |r| r.get(0)).optional()?))?;
        let set: Option<Set> = v.map(|v| serde_json::from_str(&v)).transpose()?;
        Ok(set.filter(|s| s.to == dest_key(destination, target)).map(|s| s.by))
    }

    /// `source`'s settings that send into another bucket: kind, id and value.
    pub fn sending_of(&self, source: &crate::Bucket) -> Result<Vec<(String, String, String)>> {
        self.read(|c| {
            Ok(c.prepare_cached("SELECT kind, id, value FROM bucket_config WHERE bucket_id = ?1 AND kind IN (?2, ?3)")?
                .query_map([source.id.as_str(), kind::REPLICATION, kind::INVENTORY], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Every bucket's settings that send into another bucket after `after` (`bucket id`, `kind`,
    /// `id`), in that order, at most `limit`.
    pub fn sending(&self, after: Option<(&str, &str, &str)>, limit: usize) -> Result<Vec<Sending>> {
        let (b, k, i) = after.unwrap_or_default();
        self.read(|c| {
            Ok(c.prepare_cached("SELECT bucket_id, kind, id, value FROM bucket_config WHERE kind IN (?1, ?2, ?7) AND (bucket_id, kind, id) > (?3, ?4, ?5) ORDER BY bucket_id, kind, id LIMIT ?6")?
                .query_map(params![kind::REPLICATION, kind::INVENTORY, b, k, i, limit as i64, kind::LOGGING], |r| Ok(Sending { bucket_id: r.get(0)?, kind: r.get(1)?, id: r.get(2)?, value: r.get(3)? }))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}
