//! Whom a database follows (`REPLICAOF`), as it's kept with the database: sealed in its manifest, so it
//! goes on following after it moved, slept, or its server was gone.

use redis_engine::Engine;
use serde::{Deserialize, Serialize};

/// A Redis primary outside, and how to log in there.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whom {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<String>,
    /// The id of the history the database has of that one's (its `master_replid`), once the link was up
    /// since REPLICAOF. Data of another history isn't taken just like that from then on ([`strange`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
}

impl std::fmt::Debug for Whom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Whom(..)")
    }
}

/// Where a database's log is in the stream of the primary whose data it has: so long as nothing but that
/// stream goes into the log, `distance` holds, and wherever the log ends the primary can be asked for what
/// comes after it. It's about the data, not about whom the database follows: another server of the same
/// history will do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// The history's id (`master_replid`).
    pub history: String,
    /// The log's position less the primary's offset.
    pub distance: i64,
}

/// Seals what only this deployment may read, bound to one database.
pub trait Seal: Send + Sync {
    fn seal(&self, db: &str, plain: &[u8]) -> String;
    /// `None`: not with the keys this server has.
    fn open(&self, db: &str, sealed: &str) -> Option<Vec<u8>>;
}

/// What a manifest says about following.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Nobody,
    Primary(Whom),
    /// Somebody, but this server can't read who.
    Unreadable,
}

/// Why `theirs`, all of a primary's data under another history, shouldn't take the place of `ours`, that one's
/// from before, unless somebody asks for it: a server that lost its data, or another one at its address.
/// (Another one with some of the same keys can't be told. Neither can one whose data comes and goes: keys
/// that expire say nothing, nor do a few.)
pub(crate) fn strange(ours: &Engine, theirs: &Engine) -> Option<&'static str> {
    if ours.total_keys() == 0 {
        return None;
    }
    if theirs.total_keys() == 0 {
        return Some("the primary is empty, and this database isn't");
    }
    // (The engine is held: not all of them, if they're many.)
    let all = ours.dbs.iter().enumerate().flat_map(|(i, d)| d.keys.iter().map(move |(k, e)| (i, k, e))).take(100_000);
    let some: Vec<_> = all.filter(|(_, _, e)| e.expire() == 0).map(|(i, k, _)| (i, k)).take(1000).collect();
    let known = some.iter().any(|(i, k)| theirs.dbs.get(*i).is_some_and(|d| d.keys.contains_key(k)));
    (some.len() >= 100 && !known).then_some("the primary has none of the keys of this database")
}

pub(crate) fn open(seal: Option<&dyn Seal>, db: &str, sealed: Option<&str>) -> Entry {
    let Some(sealed) = sealed else { return Entry::Nobody };
    match seal.and_then(|s| s.open(db, sealed)).and_then(|raw| serde_json::from_slice(&raw).ok()) {
        Some(whom) => Entry::Primary(whom),
        None => Entry::Unreadable,
    }
}
