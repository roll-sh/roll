//! Changes (docs/secrets.md, "Changes and versions"): every write is one atomic batch on one
//! environment that makes a version per key, numbered by the project's `seq`.

use crate::access::{Action, Caller, Scope, Takes};
use crate::crypto::{Dek, value_aad};
use crate::envs::{self, EnvRow};
use crate::events::{Event, Kind};
use crate::links::{Issued, Link, Mode};
use crate::{Error, Result, Secrets, Value, audit, from_json, json, names};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use code_sql::{Conn, OptionalExtension, ValueRef, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One operation of a batch, as the API takes it.
#[derive(Clone, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Op {
    Set {
        key: String,
        #[serde(default)]
        value: Option<String>,
        #[serde(default)]
        comment: Option<String>,
        #[serde(default)]
        tags: Option<Vec<String>>,
        #[serde(default, rename = "type")]
        kind: Option<SecretType>,
        /// `null` removes the link.
        #[serde(default, deserialize_with = "some")]
        link: Option<Option<Link>>,
        /// Another folder for this one operation (promote, rollback; default the batch's).
        #[serde(default)]
        path: Option<String>,
        /// When the value stops working outside roll (ms); `null` clears it, absent keeps it.
        #[serde(default, deserialize_with = "some")]
        expires_at: Option<Option<i64>>,
        /// Check-and-set: apply only if the key is still at this version (0: only if it doesn't
        /// exist yet); else the whole change is refused as `stale`.
        #[serde(default)]
        if_version: Option<i64>,
    },
    Delete {
        key: String,
        #[serde(default, rename = "type")]
        kind: Option<SecretType>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        if_version: Option<i64>,
        /// End the managed credential the key held at once rather than after its link's grace
        /// (an unlinked resource, a deleted service): every one it held, a previous version's still
        /// in its grace too, once no remaining key holds it. Revoked after the change commits.
        #[serde(default)]
        retire_now: bool,
    },
    /// A shared key moved to another folder of the same environment, on the server: its row (value,
    /// comment, tags, link, expiry, host bindings) and its history go with it, its version goes on
    /// counting, and no value leaves the server (a sensitive key's too). `path` is where it is
    /// (default the batch's); `if_version` checks it there. `replace`: a key already at `to` is
    /// deleted in the same change (else it's a 409 `exists`).
    Move {
        key: String,
        to: String,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        if_version: Option<i64>,
        #[serde(default)]
        replace: bool,
    },
}

/// Never the value a set carries.
impl std::fmt::Debug for Op {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Op::Set { key, value, comment, tags, kind, link, path, expires_at, if_version } => f
                .debug_struct("Set")
                .field("key", key)
                .field("value", &crate::crypto::redacted(value))
                .field("comment", comment)
                .field("tags", tags)
                .field("kind", kind)
                .field("link", link)
                .field("path", path)
                .field("expires_at", expires_at)
                .field("if_version", if_version)
                .finish(),
            Op::Delete { key, kind, path, if_version, retire_now } => f.debug_struct("Delete").field("key", key).field("kind", kind).field("path", path).field("if_version", if_version).field("retire_now", retire_now).finish(),
            Op::Move { key, to, path, if_version, replace } => f.debug_struct("Move").field("key", key).field("to", to).field("path", path).field("if_version", if_version).field("replace", replace).finish(),
        }
    }
}

fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SecretType {
    #[default]
    Shared,
    Personal,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    pub ops: Vec<Op>,
    /// Fail with `stale` if the environment changed after this change.
    #[serde(default)]
    pub if_seq: Option<i64>,
    /// Go ahead with what a 409 `confirm_required` named: the public certificates (ids, comma
    /// separated) whose private key this change shares between a protected environment and one
    /// that isn't ([`Secrets::check_shared_certs`]).
    #[serde(default)]
    pub confirm: Option<String>,
}

/// Each op's `if_version`, by its item's index ([`expectations`]).
type Expect = Vec<(usize, i64)>;

/// A key's slot as [`Secrets::check_batch`] found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotNow {
    pub version: i64,
    pub linked: bool,
}

/// Each op's `if_version`, by its item's index (each op makes one item, in order).
pub(crate) fn expectations(ops: &[Op]) -> Result<Vec<(usize, i64)>> {
    let expect: Vec<(usize, i64)> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| match op {
            Op::Set { if_version, .. } | Op::Delete { if_version, .. } | Op::Move { if_version, .. } => if_version.map(|v| (i, v)),
        })
        .collect();
    if expect.iter().any(|(_, v)| *v < 0) {
        return Err(Error::BadRequest("if_version is a key's version, or 0 for a key that must not exist yet".into()));
    }
    Ok(expect)
}

/// Check-and-set, inside a write: each expected key is still at the version its writer read.
pub(crate) fn check_versions(c: &Conn<'_>, env_id: &str, items: &[Item], expect: &[(usize, i64)]) -> Result<()> {
    if expect.is_empty() {
        return Ok(());
    }
    let read: Vec<Item> = expect.iter().map(|(i, _)| items[*i].as_read()).collect();
    let now_at = currents(c, env_id, read.iter())?;
    for (i, want) in expect {
        let item = &items[*i];
        let have = now_at.get(&item.as_read().slot()).map_or(0, |c| c.version);
        if have != *want {
            let now_is = if have == 0 { "it doesn't exist".to_string() } else { format!("it's at version {have}") };
            return Err(Error::Conflict("stale", format!("{} changed since version {want}: {now_is}; read it again and reapply", item.key)));
        }
    }
    Ok(())
}

/// One key's operation, resolved to its folder and owner.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub path: String,
    pub key: String,
    pub owner: String,
    pub action: ItemAction,
}

/// Where a key lives in an environment: (path, key, owner), `secrets`' unique columns.
type Slot = (String, String, String);

impl Item {
    fn slot(&self) -> Slot {
        (self.path.clone(), self.key.clone(), self.owner.clone())
    }

    /// Where the item's key is read before the change: a move's source, else its own slot.
    pub(crate) fn as_read(&self) -> Item {
        match &self.action {
            ItemAction::Move { from, .. } => Item { path: from.clone(), key: self.key.clone(), owner: self.owner.clone(), action: ItemAction::Delete { retire_now: false } },
            _ => self.clone(),
        }
    }

    /// The folders the item changes: a move's source too.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        let from = match &self.action {
            ItemAction::Move { from, .. } => Some(from.as_str()),
            _ => None,
        };
        std::iter::once(self.path.as_str()).chain(from)
    }
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum ItemAction {
    Set { value: Option<Value>, comment: Option<String>, tags: Option<Vec<String>>, link: Option<Option<Link>>, link_state: Option<Json>, expires_at: Option<Option<i64>> },
    /// `retire_now`: [`Op::Delete`]'s.
    Delete { retire_now: bool },
    /// The key moved here from the folder `from` ([`Op::Move`]); the item's slot is where it goes.
    /// `replace`: a key already here is deleted in the same change.
    Move { from: String, replace: bool },
}

impl ItemAction {
    pub fn set_value(v: Value) -> ItemAction {
        ItemAction::Set { value: Some(v), comment: None, tags: None, link: None, link_state: None, expires_at: None }
    }
}

/// A change as the API shows it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Change {
    pub seq: i64,
    pub environment: String,
    pub path: String,
    pub kind: String,
    pub message: String,
    pub by: String,
    pub at: i64,
    pub keys: i64,
}

/// What a change did to one key; fingerprints, never values.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ItemDiff {
    pub key: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: SecretType,
    pub what: Vec<String>,
    pub from_fp: Option<String>,
    pub to_fp: Option<String>,
    /// Whose value it is ('' for a shared one), where the diff was just made or read with its
    /// rows: never answered, and not kept with a request's stored items (its ops name owners).
    #[serde(skip)]
    pub(crate) owner: String,
}

impl ItemDiff {
    /// This item without its fingerprints: what a caller who may not reveal its key gets
    /// ([`Caller::sees_key`]), since a fingerprint tests a guess against the value.
    pub(crate) fn veiled(self) -> ItemDiff {
        ItemDiff { from_fp: None, to_fp: None, ..self }
    }

    /// The item as `caller` sees it in `env`: with its fingerprints only where it may reveal the
    /// key. `sensitive`: the key is one now (a sensitive key's are never written into a diff:
    /// `apply` and a request's plan leave them out, so this only covers what was stored earlier).
    pub(crate) fn seen_by(self, caller: &Caller, project: &str, env: &str, sensitive: bool) -> ItemDiff {
        if caller.sees_key(project, env, &self.path, &self.key, sensitive) { self } else { self.veiled() }
    }
}

/// Of a row `v` of `versions`: whether its value stays closed to people and tokens, as it or a
/// later version of the same secret is tagged `sensitive`. The versions decide, never the key's
/// row, which goes when it's deleted or another key is moved over it. A key set again keeps its id
/// and its numbering, so what it was before stays closed and its new value, untagged, doesn't.
pub(crate) const CLOSED: &str = "EXISTS (SELECT 1 FROM versions s WHERE s.secret_id = v.secret_id AND s.version >= v.version AND s.tags LIKE '%\"sensitive\"%')";

/// The last change at which each shared key of an environment was sensitive, by (folder, key): a
/// request opened before it shows none of the key's fingerprints or values. `i64::MAX` for one
/// that's sensitive now. A folder it was moved out of has it until the move: a move takes the
/// versions along, and a request opened before still names that folder.
pub(crate) fn sensitive_until(c: &Conn<'_>, env_id: &str) -> Result<HashMap<(String, String), i64>> {
    let rows = c.query("SELECT path, key, MAX(seq) FROM versions WHERE env_id = ? AND owner = '' AND tags LIKE '%\"sensitive\"%' GROUP BY path, key", [env_id], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
    let mut until: HashMap<_, _> = rows.into_iter().collect();
    let moves: Vec<(String, String, i64, i64)> = c.query(
        "SELECT v.key, v.what, v.seq, s.top FROM versions v
         JOIN (SELECT secret_id, MAX(seq) AS top FROM versions WHERE env_id = ? AND owner = '' AND tags LIKE '%\"sensitive\"%' GROUP BY secret_id) s ON s.secret_id = v.secret_id
         WHERE v.env_id = ? AND v.what LIKE 'moved from %'",
        [env_id, env_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    for (key, what, moved, sensitive) in moves {
        let Some(from) = what.strip_prefix("moved from ") else { continue };
        let seq = until.entry((from.to_string(), key)).or_insert(0);
        *seq = (*seq).max(moved.min(sensitive));
    }
    until.extend(sensitive_now(c, env_id)?.into_iter().map(|at| (at, i64::MAX)));
    Ok(until)
}

/// The keys of an environment that are sensitive now, as (folder, key): none of their
/// fingerprints shows to a person or a token, in an old version or change either (tagging a key
/// keeps its value, so an older version holds the same one).
pub(crate) fn sensitive_now(c: &Conn<'_>, env_id: &str) -> Result<BTreeSet<(String, String)>> {
    let rows: Vec<(String, String, String)> = c.query("SELECT path, key, tags FROM secrets WHERE env_id = ? AND tags LIKE '%sensitive%'", [env_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.into_iter().filter(|(_, _, tags)| names::sensitive(&from_json::<Vec<String>>(tags))).map(|(path, key, _)| (path, key)).collect())
}

/// A managed credential's parts and its link state.
type Credential = (BTreeMap<String, Value>, Json);

/// A credential issued while preparing a write, revoked again if the write fails.
pub(crate) struct Fresh {
    link: Link,
    handle: Json,
    /// Who links it, when they reached the resource as it was issued: asked again in the write
    /// that keeps it ([`Secrets::still_reached`]). Whether the project still has it is always asked.
    by: Option<String>,
    /// Whether the resource was at home in the project before it was issued.
    homed: bool,
    /// The folder it's for, when a key there with an equal link has lost its credential
    /// ([`crate::sweep::spent`]): that key may be given a new one meanwhile
    /// ([`Secrets::login_beside`]).
    beside: Option<String>,
}

pub(crate) struct Prepared {
    pub items: Vec<Item>,
    pub fresh: Vec<Fresh>,
}

impl Prepared {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The most operations one change holds (a large `.env` imports as one change).
pub const OPS_MAX: usize = 10_000;

/// The batch's operations as items, checked (keys, values, comments, tags).
pub(crate) fn items(path: &str, ops: &[Op], caller: &Caller) -> Result<Vec<Item>> {
    if ops.len() > OPS_MAX {
        return Err(Error::BadRequest(format!("at most {OPS_MAX} operations per change")));
    }
    // A personal value is its person's ([`Caller::owner`]). The operator's own token has none: it
    // only deletes the ones the operator account was given before that (`access::UNOWNED`).
    let owner = |t: &Option<SecretType>, delete: bool| -> Result<String> {
        match (t.unwrap_or_default(), caller.owner()) {
            (SecretType::Shared, _) => Ok(String::new()),
            (SecretType::Personal, None) if delete && caller.did() == crate::access::UNOWNED => Ok(crate::access::UNOWNED.to_string()),
            (SecretType::Personal, _) => caller.need_owner().map(str::to_string),
        }
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        let item = match op {
            Op::Set { key, value, comment, tags, kind, link, path: p, expires_at, .. } => {
                names::key(key)?;
                if let Some(Some(t)) = expires_at
                    && !(0..=names::MAX_TIME).contains(t)
                {
                    return Err(Error::BadRequest(format!("{key}: expires_at is a time in ms since 1970")));
                }
                if let Some(v) = value {
                    names::value(v)?;
                }
                if let Some(c) = comment {
                    names::comment(c)?;
                }
                if let Some(t) = tags {
                    names::tags(t)?;
                }
                let owner = owner(kind, false)?;
                if !owner.is_empty() && matches!(link, Some(Some(_))) {
                    return Err(Error::BadRequest("a personal value can't be linked".into()));
                }
                Item {
                    path: names::path(p.as_deref().unwrap_or(path))?,
                    key: key.clone(),
                    owner,
                    action: ItemAction::Set { value: value.clone().map(Value::new), comment: comment.clone(), tags: tags.clone(), link: link.clone(), link_state: None, expires_at: *expires_at },
                }
            }
            Op::Delete { key, kind, path: p, retire_now, .. } => {
                names::key(key)?;
                Item { path: names::path(p.as_deref().unwrap_or(path))?, key: key.clone(), owner: owner(kind, true)?, action: ItemAction::Delete { retire_now: *retire_now } }
            }
            Op::Move { key, to, path: p, replace, .. } => {
                names::key(key)?;
                let (from, to) = (names::path(p.as_deref().unwrap_or(path))?, names::path(to)?);
                if from == to {
                    return Err(Error::BadRequest(format!("{key} is in {to} already")));
                }
                // Its source is taken too: nothing else in the change touches it there.
                if !seen.insert((from.clone(), key.clone(), String::new())) {
                    return Err(Error::BadRequest(format!("{key} appears twice in one change")));
                }
                Item { path: to, key: key.clone(), owner: String::new(), action: ItemAction::Move { from, replace: *replace } }
            }
        };
        if !seen.insert((item.path.clone(), item.key.clone(), item.owner.clone())) {
            return Err(Error::BadRequest(format!("{} appears twice in one change", item.key)));
        }
        out.push(item);
    }
    Ok(out)
}

/// A row of `secrets`, as a write sees it.
#[derive(Clone, Debug)]
pub(crate) struct Current {
    pub id: String,
    pub version: i64,
    pub value: Option<Vec<u8>>,
    pub fp: String,
    pub comment: String,
    pub tags: Vec<String>,
    pub link: Option<Link>,
    pub link_state: Option<Json>,
    pub expires_at: Option<i64>,
    /// Who wrote its link (`Caller::did`), kept while the link stays as it is.
    pub linked_by: Option<String>,
}

const CURRENT_COLUMNS: &str = "id, version, value, fp, comment, tags, link, link_state, expires_at, linked_by";

/// [`CURRENT_COLUMNS`], from column `at` on.
fn current_row(r: &code_sql::Row<'_>, at: usize) -> code_sql::Result<Current> {
    Ok(Current {
        id: r.get(at)?,
        version: r.get(at + 1)?,
        value: r.get(at + 2)?,
        fp: r.get(at + 3)?,
        comment: r.get(at + 4)?,
        tags: from_json(&r.get::<_, String>(at + 5)?),
        link: r.get::<_, Option<String>>(at + 6)?.and_then(|s| serde_json::from_str(&s).ok()),
        link_state: r.get::<_, Option<String>>(at + 7)?.and_then(|s| serde_json::from_str(&s).ok()),
        expires_at: r.get(at + 8)?,
        linked_by: r.get(at + 9)?,
    })
}

pub(crate) fn current(c: &Conn<'_>, env_id: &str, path: &str, key: &str, owner: &str) -> Result<Option<Current>> {
    Ok(c.query_row(&format!("SELECT {CURRENT_COLUMNS} FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ?"), [env_id, path, key, owner], |r| current_row(r, 0)).optional()?)
}

/// The rows of `items`' keys that exist, by slot: a few statements however many keys.
fn currents<'i>(c: &Conn<'_>, env_id: &str, items: impl Iterator<Item = &'i Item>) -> Result<HashMap<Slot, Current>> {
    let wanted: BTreeSet<Slot> = items.map(Item::slot).collect();
    let rows = by_keys(c, &format!("SELECT path, key, owner, {CURRENT_COLUMNS} FROM secrets WHERE env_id = ? AND path = ? AND key"), env_id, "", &wanted, |r| {
        Ok(((r.get(0)?, r.get(1)?, r.get(2)?), current_row(r, 3)?))
    })?;
    Ok(rows.into_iter().filter(|(slot, _)| wanted.contains(slot)).collect())
}

/// The id and next version of each of `slots` that has versions but no row: a deleted key that
/// comes back keeps its id and numbering (the id last used, when it had several).
fn earlier_ids(c: &Conn<'_>, env_id: &str, slots: &BTreeSet<Slot>) -> Result<HashMap<Slot, (String, i64)>> {
    let rows = by_keys(c, "SELECT path, key, owner, secret_id, MAX(version), MAX(seq) FROM versions WHERE env_id = ? AND path = ? AND key", env_id, " GROUP BY path, key, owner, secret_id", slots, |r| {
        Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?), r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?))
    })?;
    let mut out: HashMap<Slot, (String, i64, i64)> = HashMap::new();
    for (slot, id, version, seq) in rows {
        if !slots.contains(&slot) {
            continue;
        }
        match out.get(&slot) {
            Some((_, _, last)) if *last >= seq => {}
            _ => {
                out.insert(slot, (id, version + 1, seq));
            }
        }
    }
    Ok(out.into_iter().map(|(slot, (id, version, _))| (slot, (id, version))).collect())
}

/// Keys one lookup names at most.
const KEYS_PER_READ: usize = 512;
/// Rows one statement of a change writes at most on Postgres (19 columns: 2,432 parameters, far
/// under its 65,535), where each statement costs far more than a row, even pipelined.
const ROWS_PER_WRITE: usize = 128;

/// `rest` in chunks of `max`, then powers of two: a few statement shapes, each prepared once per
/// connection, whatever the count.
fn chunks<T>(mut rest: &[T], max: usize) -> impl Iterator<Item = &[T]> {
    std::iter::from_fn(move || {
        let k = match rest.len() {
            0 => return None,
            n if n >= max => max,
            n => 1 << n.ilog2(),
        };
        let (chunk, r) = rest.split_at(k);
        rest = r;
        Some(chunk)
    })
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// `{head} IN (keys…){tail}` for every folder of `slots`, after the environment's id and the
/// folder: lookups in `(env_id, path, key, owner)`, never a scan of the environment.
fn by_keys<T>(c: &Conn<'_>, head: &str, env_id: &str, tail: &str, slots: &BTreeSet<Slot>, mut f: impl FnMut(&code_sql::Row<'_>) -> code_sql::Result<T>) -> Result<Vec<T>> {
    let mut by_path: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (path, key, _) in slots {
        by_path.entry(path.as_str()).or_default().insert(key.as_str());
    }
    let mut out = vec![];
    for (path, keys) in by_path {
        let keys: Vec<&str> = keys.into_iter().collect();
        for chunk in chunks(&keys, KEYS_PER_READ) {
            let values: Vec<&str> = [env_id, path].into_iter().chain(chunk.iter().copied()).collect();
            out.extend(c.query(&format!("{head} IN ({}){tail}", marks(chunk.len())), values, &mut f)?);
        }
    }
    Ok(out)
}

/// The statements of one change, run in order: on Postgres several rows each, in one round
/// trip. SQLite runs in process, so a statement costs it no round trip, and one that writes
/// several rows inside a transaction needs a statement journal (a temporary file past 64 KiB):
/// it gets a row per statement. Values are borrowed from what the change computed.
struct Steps<'a> {
    rows: usize,
    steps: Vec<(String, Vec<Vec<ValueRef<'a>>>)>,
}

impl<'a> Steps<'a> {
    fn new(c: &Conn<'_>) -> Self {
        let rows = match c.backend() {
            code_sql::Backend::Postgres => ROWS_PER_WRITE,
            code_sql::Backend::Sqlite => 1,
        };
        Steps { rows, steps: vec![] }
    }

    fn push(&mut self, sql: String, values: Vec<ValueRef<'a>>) {
        match self.steps.last_mut() {
            // The same shape again: one more parameter list.
            Some((last, lists)) if *last == sql => lists.push(values),
            _ => self.steps.push((sql, vec![values])),
        }
    }

    /// `{head} VALUES (…), (…)…{tail}`, a chunk of `rows` at a time, each row's `cols` values
    /// from `row`.
    fn insert<T>(&mut self, head: &str, tail: &str, cols: usize, rows: &'a [T], row: impl Fn(&'a T, &mut Vec<ValueRef<'a>>)) {
        let group = format!("({})", marks(cols));
        for chunk in chunks(rows, self.rows) {
            let mut values = Vec::with_capacity(chunk.len() * cols);
            for r in chunk {
                row(r, &mut values);
            }
            debug_assert_eq!(values.len(), chunk.len() * cols);
            self.push(format!("{head} VALUES {}{tail}", vec![group.as_str(); chunk.len()].join(", ")), values);
        }
    }

    /// `{head} IN (ids…)`, after `lead`'s parameters.
    fn in_list(&mut self, head: &str, lead: &[ValueRef<'a>], ids: &'a [&'a str]) {
        self.in_list_then(head, lead, ids, "");
    }

    /// [`Steps::in_list`] with `tail` after the list (a subquery's `)`).
    fn in_list_then(&mut self, head: &str, lead: &[ValueRef<'a>], ids: &'a [&'a str], tail: &str) {
        for chunk in chunks(ids, self.rows) {
            self.push(format!("{head} IN ({}){tail}", marks(chunk.len())), lead.iter().copied().chain(chunk.iter().map(|id| ValueRef::Text(id))).collect());
        }
    }

    fn run(self, c: &Conn<'_>) -> Result<()> {
        let (sqls, lists): (Vec<String>, Vec<Vec<Vec<ValueRef<'a>>>>) = self.steps.into_iter().unzip();
        let steps: Vec<(&str, Vec<Vec<ValueRef<'a>>>)> = sqls.iter().map(String::as_str).zip(lists).collect();
        c.execute_pipeline(&steps)?;
        Ok(())
    }
}

/// What a change writes for one key: its version, and (for a set) its new row.
struct Write<'i> {
    item: &'i Item,
    id: String,
    version: i64,
    set: bool,
    what: String,
    value: Option<Vec<u8>>,
    fp: Option<String>,
    comment: String,
    tags: String,
    link: Option<String>,
    link_state: Option<String>,
    refs: String,
    expires_at: Option<i64>,
    weak: Option<&'static str>,
    public: Option<String>,
    linked_by: Option<String>,
}

fn text(s: &Option<String>) -> ValueRef<'_> {
    s.as_deref().map_or(ValueRef::Null, ValueRef::Text)
}

fn int(i: Option<i64>) -> ValueRef<'static> {
    i.map_or(ValueRef::Null, ValueRef::Int)
}

/// The earliest `notAfter` (ms) of the PEM certificates in a value (a chain's leaf, usually).
pub(crate) fn certificate_expiry(v: &str) -> Option<i64> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    let mut rest = &v[v.find(BEGIN)?..];
    let mut earliest: Option<i64> = None;
    for _ in 0..16 {
        let Ok((after, pem)) = x509_parser::pem::parse_x509_pem(rest.as_bytes()) else { break };
        if let Ok(cert) = pem.parse_x509() {
            let t = cert.validity().not_after.timestamp() * 1000;
            earliest = Some(earliest.map_or(t, |e| e.min(t)));
        }
        let Some(next) = std::str::from_utf8(after).ok().and_then(|a| a.find(BEGIN).map(|i| &a[i..])) else { break };
        rest = next;
    }
    earliest
}

fn credential_id(state: &Option<Json>) -> Option<String> {
    state.as_ref()?.get("credential")?.as_str().map(Into::into)
}

/// Apply `items` to `env` as one change. Inside a write closure: only the database.
#[allow(clippy::too_many_arguments)]
/// How a change came about: its kind in the history (`changes.kind`, the audit row's
/// `secrets.<kind>`) and its event's `via` (events.rs, `secret.changed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Via {
    Write,
    /// A `.env` file imported.
    Import,
    /// A backup restored.
    Restore,
    /// A secret request answered.
    Answer,
    /// A change request applied.
    Request,
    Rotation,
    Promote,
    Rollback,
    /// References to a renamed environment rewritten.
    Rename,
}

impl Via {
    pub(crate) fn kind(self) -> &'static str {
        match self {
            Via::Write | Via::Import | Via::Restore | Via::Answer => "write",
            Via::Request => "request",
            Via::Rotation => "rotate",
            Via::Promote => "promote",
            Via::Rollback => "rollback",
            Via::Rename => "rename",
        }
    }

    /// What a session is asked a recent proof for when this changes values in an environment that
    /// asks for one ([`Caller::need_fresh_write`], docs/secrets.md "Step-up"). `None`: roll's own
    /// change, whose values no caller chose: a rotation stores the credential the vendor issued,
    /// a rename points references at the same values under the environment's new name.
    fn step_up(self) -> Option<&'static str> {
        match self {
            Via::Write => Some("changing or deleting values"),
            Via::Import => Some("importing values"),
            Via::Restore => Some("restoring values from a backup"),
            Via::Answer => Some("answering a secret request"),
            Via::Request => Some("applying a change request"),
            Via::Promote => Some("promoting values"),
            Via::Rollback => Some("rolling back or restoring to a point in time"),
            Via::Rotation | Via::Rename => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Via::Write => "write",
            Via::Import => "import",
            Via::Restore => "restore",
            Via::Answer => "answer",
            Via::Request => "request",
            Via::Rotation => "rotation",
            Via::Promote => "promote",
            Via::Rollback => "rollback",
            Via::Rename => "rename",
        }
    }
}

/// A change's event, for its audit row: `secret.changed` naming the keys whose value moved
/// (added, changed, linked, rotated) with their new versions, or `secret.deleted` when it only
/// deleted keys. None when it only edited comments, tags or expiry. Names and versions only.
/// A change across folders is recorded at `/`: its event names its keys by folder (`folders`,
/// names only), so a reader of one folder sees it with that folder's keys (events.rs, `readable`).
/// A personal value's write is no event: the feed, a webhook and a channel are everyone's, and
/// nothing anyone else reads moved (its owner has the change itself).
fn change_event(writes: &[Write<'_>], via: Via, seq: i64, row_keys: &[String], across: bool) -> Option<Event> {
    let moved = |w: &&Write<'_>| w.item.owner.is_empty() && (!w.set || w.what.split(',').any(|x| matches!(x, "added" | "changed" | "link" | "rotated")));
    let (set, deleted): (Vec<&Write<'_>>, Vec<&Write<'_>>) = writes.iter().filter(moved).partition(|w| w.set);
    let (kind, named) = match (set.is_empty(), deleted.is_empty()) {
        (true, true) => return None,
        (true, false) => (Kind::SecretDeleted, &deleted),
        (false, _) => (Kind::SecretChanged, &set),
    };
    let keys: Vec<&str> = named.iter().map(|w| w.item.key.as_str()).collect();
    let mut data = serde_json::Map::new();
    data.insert("via".into(), serde_json::json!(via.as_str()));
    data.insert("change".into(), serde_json::json!(seq));
    // The row names every key the change touched; the event's own when that's fewer.
    if keys.len() != row_keys.len() {
        data.insert("keys".into(), serde_json::json!(keys));
    }
    match named.as_slice() {
        [w] => data.insert("version".into(), serde_json::json!(w.version)),
        many => data.insert("versions".into(), serde_json::json!(many.iter().map(|w| (w.item.key.clone(), w.version)).collect::<BTreeMap<_, _>>())),
    };
    if kind == Kind::SecretChanged && !deleted.is_empty() {
        data.insert("deleted".into(), serde_json::json!(deleted.iter().map(|w| w.item.key.as_str()).collect::<Vec<_>>()));
    }
    if across {
        let mut folders: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for w in set.iter().chain(&deleted) {
            folders.entry(w.item.path.as_str()).or_default().push(w.item.key.as_str());
        }
        data.insert("folders".into(), serde_json::json!(folders));
    }
    Some(Event::new(kind, serde_json::Value::Object(data)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply(c: &Conn<'_>, dek: &Dek, mac: &crate::Keyring, env: &EnvRow, items: &[Item], via: Via, message: &str, caller: &Caller, now: i64) -> Result<(Change, Vec<ItemDiff>)> {
    apply_approved(c, dek, mac, env, items, via, message, caller, now, &BTreeMap::new(), None)
}

/// [`apply`] for an approved change request: `admins` names, by folder, an approver who is an
/// admin of it now, whose authority opts the folder's keys in or out (`tag_change`); `author`, who
/// makes the links into environments that ask for approved reveals it adds (its author, under
/// their own lasting approval; `None`: the caller).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_approved(c: &Conn<'_>, dek: &Dek, mac: &crate::Keyring, env: &EnvRow, items: &[Item], via: Via, message: &str, caller: &Caller, now: i64, admins: &BTreeMap<String, String>, author: Option<&crate::gated_links::Maker<'_>>) -> Result<(Change, Vec<ItemDiff>)> {
    // Every change of values comes through here, so a new write path can't skip step-up. After
    // the caller's own checks, a protected environment's `approval_required` and a request's
    // approvals: only a change that's about to land asks.
    if let Some(what) = via.step_up().filter(|_| !items.is_empty()) {
        caller.need_fresh_write(c, env, what)?;
    }
    let kind = via.kind();
    let project = &env.project_id;
    c.execute("UPDATE projects SET seq = seq + 1 WHERE project_id = ?", [project])?;
    // The project's syncs check their digests next, within seconds, ahead of their turn.
    if c.execute("UPDATE syncs SET checked_at = NULL WHERE project_id = ? AND checked_at IS NOT NULL", [project])? > 0 {
        c.wake("roll_secrets_syncs");
    }
    let seq: i64 = c.query_row("SELECT seq FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
    // Every key's row first, and a returning key's old id: a few reads, however large the change.
    let mut now_at = currents(c, &env.id, items.iter())?;
    let returning: BTreeSet<Slot> = items.iter().filter(|i| matches!(i.action, ItemAction::Set { .. })).map(Item::slot).filter(|s| !now_at.contains_key(s)).collect();
    let earlier = if returning.is_empty() { HashMap::new() } else { earlier_ids(c, &env.id, &returning)? };
    // Moved keys' rows where they are now, and the history each takes along (id, new folder).
    let sources: Vec<Item> = items.iter().filter(|i| matches!(i.action, ItemAction::Move { .. })).map(Item::as_read).collect();
    let mut moving = if sources.is_empty() { HashMap::new() } else { currents(c, &env.id, sources.iter())? };
    let mut moved: Vec<(String, String)> = vec![];
    // What the change writes, run together after the loop: the keys are distinct, so no row
    // depends on another's write.
    let (mut ended, mut gone, mut folders, mut writes): (Vec<String>, Vec<String>, BTreeSet<String>, Vec<Write<'_>>) = (vec![], vec![], BTreeSet::new(), vec![]);
    let mut diffs: Vec<ItemDiff> = vec![];
    // By credential: its link, its state, the key versions that held it, and whether a delete
    // ends it now ([`Op::Delete`]'s `retire_now`).
    let mut dropped_credentials: BTreeMap<String, (Link, Json, Vec<Held>, bool)> = BTreeMap::new();
    // Keys opted in for one of roll's uses, or no longer: named in the audit row.
    let mut opted: Vec<String> = vec![];
    for item in items {
        let cur = now_at.remove(&item.slot());
        let kind_of = if item.owner.is_empty() { SecretType::Shared } else { SecretType::Personal };
        match &item.action {
            ItemAction::Delete { retire_now } => {
                let cur = cur.ok_or_else(|| Error::NotFound(format!("no secret {} in {}:{}", item.key, env.slug, item.path)))?;
                writes.push(Write {
                    item,
                    id: cur.id.clone(),
                    version: cur.version + 1,
                    set: false,
                    what: "deleted".into(),
                    value: None,
                    fp: None,
                    comment: cur.comment.clone(),
                    tags: json(&cur.tags),
                    link: cur.link.as_ref().map(json),
                    link_state: None,
                    refs: String::new(),
                    expires_at: cur.expires_at,
                    weak: None,
                    public: None,
                    linked_by: None,
                });
                gone.push(cur.id.clone());
                // A decoy ends with its key (its token is revoked after the write: `end_decoys`).
                ended.push(cur.id.clone());
                if let (Some(l), Some(id)) = (&cur.link, credential_id(&cur.link_state)) {
                    let d = dropped_credentials.entry(id).or_insert_with(|| (l.clone(), cur.link_state.clone().unwrap_or_default(), vec![], false));
                    d.2.push((item.path.clone(), item.key.clone(), cur.version));
                    d.3 |= *retire_now;
                }
                // A sensitive key's fingerprint is in no diff: nothing tests a guess against it.
                let from_fp = (!names::sensitive(&cur.tags)).then_some(cur.fp);
                diffs.push(ItemDiff { key: item.key.clone(), path: item.path.clone(), kind: kind_of, what: vec!["deleted".into()], from_fp, to_fp: None, owner: item.owner.clone() });
            }
            ItemAction::Move { from, replace } => {
                let src = moving.remove(&(from.clone(), item.key.clone(), item.owner.clone())).ok_or_else(|| Error::NotFound(format!("no secret {} in {}:{from}", item.key, env.slug)))?;
                // The key already there goes in the same change when the mover said so, as a
                // delete would (its row, its hosts, a decoy it was, a managed credential it held).
                let replaced = cur.is_some();
                if let Some(cur) = cur {
                    if !replace {
                        return Err(Error::Conflict("exists", format!("{} is in {}:{} already: replace it, or move it elsewhere", item.key, env.slug, item.path)));
                    }
                    writes.push(Write {
                        item,
                        id: cur.id.clone(),
                        version: cur.version + 1,
                        set: false,
                        what: "replaced".into(),
                        value: None,
                        fp: None,
                        comment: cur.comment.clone(),
                        tags: json(&cur.tags),
                        link: cur.link.as_ref().map(json),
                        link_state: None,
                        refs: String::new(),
                        expires_at: cur.expires_at,
                        weak: None,
                        public: None,
                        linked_by: None,
                    });
                    gone.push(cur.id.clone());
                    ended.push(cur.id.clone());
                    if let (Some(l), Some(id)) = (&cur.link, credential_id(&cur.link_state)) {
                        let d = dropped_credentials.entry(id).or_insert_with(|| (l.clone(), cur.link_state.clone().unwrap_or_default(), vec![], false));
                        d.2.push((item.path.clone(), item.key.clone(), cur.version));
                    }
                }
                // Other people's own values of the key stay theirs, where they set them.
                let overrides: i64 = c.query_row("SELECT COUNT(*) FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner <> ''", [env.id.as_str(), from, &item.key], |r| r.get(0))?;
                if overrides > 0 {
                    return Err(Error::Conflict("personal_overrides", format!("{} has {overrides} personal override(s) in {from}: they're their owners' values and stay there, so it isn't moved; they delete theirs first", item.key)));
                }
                // A decoy moves as any key does (nothing here may tell one apart: `Caller::sees_decoys`
                // guards every read of them): its row keeps its id, and its `decoys` row follows it
                // below, so it stays a decoy where it goes.
                // The same row under its new folder, one version on: its value sealed again for that
                // version here, never leaving the server.
                let version = src.version + 1;
                let opened = src.value.as_ref().map(|ct| dek.open(&value_aad(project, &src.id, src.version), ct)).transpose()?;
                // What it references elsewhere, every reader of its new folder would read: as a
                // set there, the mover may reveal it.
                for r in opened.as_ref().map(|v| crate::refs::refs(v.expose())).unwrap_or_default() {
                    let Some(e) = r.env.as_deref().filter(|e| *e != env.slug || r.path != item.path) else { continue };
                    caller.kept(Action::Reveal, &Scope::at(project, e, &r.path).key(&r.key))?;
                    if !caller.allows(Action::Reveal, &Scope::at(project, e, &r.path).key(&r.key)) {
                        return Err(Error::Forbidden(format!("{} references {}, which you may not reveal: everyone who reads {} would read it", item.key, r.display(), item.path)));
                    }
                }
                let ct = opened.as_ref().map(|v| dek.seal(&value_aad(project, &src.id, version), v));
                let refs_json = json(&opened.as_ref().map(|v| crate::refs::refs(v.expose()).iter().map(crate::refs::Ref::display).collect::<Vec<_>>()).unwrap_or_default());
                let weak = opened.as_ref().and_then(|v| crate::strength::weakness(&item.key, v.expose()));
                let public = crate::strength::browser_exposure(&item.key, opened.as_ref().map(|v| v.expose()), None);
                folders.extend(names::parents(&item.path).into_iter().chain([item.path.clone()]));
                moved.push((src.id.clone(), item.path.clone()));
                let open = !names::sensitive(&src.tags);
                let what = if replaced { vec![format!("moved from {from}"), "replaced".into()] } else { vec![format!("moved from {from}")] };
                diffs.push(ItemDiff { key: item.key.clone(), path: item.path.clone(), kind: kind_of, what, from_fp: None, to_fp: open.then(|| src.fp.clone()), owner: item.owner.clone() });
                writes.push(Write {
                    item,
                    id: src.id.clone(),
                    version,
                    set: true,
                    what: format!("moved from {from}"),
                    value: ct,
                    fp: Some(src.fp.clone()),
                    comment: src.comment.clone(),
                    tags: json(&src.tags),
                    link: src.link.as_ref().map(json),
                    link_state: src.link_state.as_ref().map(json),
                    refs: refs_json,
                    expires_at: src.expires_at,
                    weak,
                    public,
                    linked_by: src.linked_by.clone(),
                });
            }
            ItemAction::Set { value, comment, tags, link, link_state, expires_at } => {
                let link_now: Option<Link> = match link {
                    Some(l) => l.clone(),
                    None => cur.as_ref().and_then(|c| c.link.clone()),
                };
                let link_changed = cur.as_ref().map(|c| c.link.clone()) != Some(link_now.clone());
                let state: Option<Json> = match (link_state, link_changed) {
                    (Some(s), _) => Some(s.clone()),
                    (None, false) => cur.as_ref().and_then(|c| c.link_state.clone()),
                    (None, true) => None,
                };
                let stored_value: Option<Value> = match &link_now {
                    Some(l) if l.mode != Mode::Managed => None,
                    _ => match (value, &cur) {
                        (Some(v), _) => Some(v.clone()),
                        (None, Some(cur)) if cur.value.is_some() && !link_changed => Some(dek.open(&value_aad(project, &cur.id, cur.version), cur.value.as_ref().expect("value"))?),
                        (None, _) if link_now.as_ref().is_some_and(|l| l.mode == Mode::Managed) => {
                            return Err(Error::Internal(format!("{}: the managed credential wasn't issued", item.key)));
                        }
                        // Without a value a set only changes a key that's here: a wrong name, path
                        // or type would otherwise make an empty one that shadows the real value.
                        (None, None) => return Err(Error::BadRequest(format!("{}: a new secret needs a value", item.key))),
                        (None, Some(_)) => Some(Value::default()),
                    },
                };
                let fp = match (&link_now, &stored_value) {
                    (Some(l), None) => dek.fingerprint(&l.fingerprint()),
                    (_, Some(v)) => dek.fingerprint(v.expose()),
                    (None, None) => dek.fingerprint(""),
                };
                let comment_now = comment.clone().or_else(|| cur.as_ref().map(|c| c.comment.clone())).unwrap_or_default();
                let tags_now = tags.clone().or_else(|| cur.as_ref().map(|c| c.tags.clone())).unwrap_or_default();
                opted.extend(tag_change(&Scope::at(project, &env.slug, &item.path).key(&item.key), &item.key, cur.as_ref().map(|c| c.tags.as_slice()), &tags_now, caller, admins.get(&item.path).map(String::as_str))?);
                let weak = stored_value.as_ref().and_then(|v| crate::strength::weakness(&item.key, v.expose()));
                // By the value only: a link's secret field is health's to judge (it asks the provider).
                let public = crate::strength::browser_exposure(&item.key, stored_value.as_ref().map(|v| v.expose()), None);
                // Unless the writer said: a new certificate's own date, or the date the vendor ends a
                // credential just issued, else the date it had.
                let issued_end = link_state.as_ref().and_then(|s| s.get("expires_at")).and_then(Json::as_i64);
                let expires_now = expires_at.unwrap_or_else(|| value.as_ref().and_then(|v| certificate_expiry(v.expose())).or(issued_end).or_else(|| cur.as_ref().and_then(|c| c.expires_at)));
                let mut what = vec![];
                match &cur {
                    None => what.push("added".to_string()),
                    Some(cur) => {
                        // Going back to another version of a sensitive value is always a change.
                        let back = via == Via::Rollback && value.is_some() && (names::sensitive(&cur.tags) || names::sensitive(&tags_now));
                        if cur.fp != fp || back {
                            what.push("changed".into());
                        }
                        if cur.comment != comment_now {
                            what.push("comment".into());
                        }
                        if cur.tags != tags_now {
                            what.push("tags".into());
                        }
                        if cur.expires_at != expires_now {
                            what.push("expiry".into());
                        }
                        if link_changed {
                            what.push("link".into());
                        }
                        if what.is_empty() && state != cur.link_state {
                            what.push("rotated".into());
                        }
                    }
                }
                if what.is_empty() {
                    continue;
                }
                // A decoy's value is its credential: a new value or a link makes it an ordinary key.
                if let Some(cur) = &cur
                    && what.iter().any(|w| w == "changed" || w == "link")
                {
                    ended.push(cur.id.clone());
                }
                if let Some(cur) = &cur
                    && let Some(old) = credential_id(&cur.link_state)
                    && credential_id(&state).as_deref() != Some(old.as_str())
                    && let Some(l) = &cur.link
                {
                    let d = dropped_credentials.entry(old).or_insert_with(|| (l.clone(), cur.link_state.clone().unwrap_or_default(), vec![], false));
                    d.2.push((item.path.clone(), item.key.clone(), cur.version));
                }
                let (id, version) = match &cur {
                    Some(cur) => (cur.id.clone(), cur.version + 1),
                    None => earlier.get(&item.slot()).cloned().unwrap_or_else(|| (names::new_id("sec", 16), 1)),
                };
                let ct = stored_value.as_ref().map(|v| dek.seal(&value_aad(project, &id, version), v));
                let link_json = link_now.as_ref().map(json);
                let tags_json = json(&tags_now);
                let state_json = state.as_ref().map(json);
                let refs_json = json(&stored_value.as_ref().map(|v| crate::refs::refs(v.expose()).iter().map(crate::refs::Ref::display).collect::<Vec<_>>()).unwrap_or_default());
                if cur.is_none() {
                    folders.extend(names::parents(&item.path).into_iter().chain([item.path.clone()]));
                }
                // Who vouches for the link: whoever wrote it, through any later change that keeps
                // it (a comment, tags, a rotation), so a rotation never becomes its writer. A
                // person's token or an admin's session is the person, never the token: what they
                // linked acts at their rights now (`linker_reaches`). The same link written again
                // for a new credential, its own having ended (`prepare`), has a new writer too.
                let issued = matches!(link, Some(Some(_))) && link_state.is_some();
                let linked_by = match (&link_now, link_changed || issued) {
                    (None, _) => None,
                    (Some(_), true) => Some(caller.made_by().to_string()),
                    (Some(_), false) => cur.as_ref().and_then(|c| c.linked_by.clone()),
                };
                writes.push(Write {
                    item,
                    id,
                    version,
                    set: true,
                    what: what.join(","),
                    value: ct,
                    fp: Some(fp.clone()),
                    comment: comment_now,
                    tags: tags_json,
                    link: link_json,
                    link_state: state_json,
                    refs: refs_json,
                    expires_at: expires_now,
                    weak,
                    public,
                    linked_by,
                });
                let open = !names::sensitive(&tags_now) && !cur.as_ref().is_some_and(|c| names::sensitive(&c.tags));
                diffs.push(ItemDiff { key: item.key.clone(), path: item.path.clone(), kind: kind_of, what, from_fp: cur.map(|c| c.fp).filter(|_| open), to_fp: open.then_some(fp), owner: item.owner.clone() });
            }
        }
    }
    {
        use ValueRef::{Blob, Int, Null, Text};
        let (ended, gone): (Vec<&str>, Vec<&str>) = (ended.iter().map(String::as_str).collect(), gone.iter().map(String::as_str).collect());
        let sets: Vec<&Write<'_>> = writes.iter().filter(|w| w.set).collect();
        let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
        let (project, env_id, by) = (project.as_str(), env.id.as_str(), caller.did());
        let mut steps = Steps::new(c);
        steps.in_list("UPDATE decoys SET ended_at = ? WHERE ended_at IS NULL AND secret_id", &[Int(now)], &ended);
        steps.in_list("DELETE FROM secrets WHERE id", &[], &gone);
        // Its hosts go with it: set again, a key is bound again only by an admin. Its placeholders'
        // consumers' CAs naming them end at their next ask.
        steps.in_list("DELETE FROM key_hosts WHERE secret_id", &[], &gone);
        let recheck = format!("{}secret_id", crate::intercept::RECHECK_HOLDERS);
        steps.in_list_then(&recheck, &[], &gone, ")");
        // A key's row keeps its id: an existing one is updated in place. A failed rotation's mark
        // (health's `rotation_failing`) ends with the value, link or credential it was about: set
        // by hand, unlinked, linked elsewhere or on a new credential (whose name can be the old
        // one's), there's nothing failing any more.
        steps.insert(
            "INSERT INTO secrets (id, project_id, env_id, path, key, owner, version, value, fp, comment, tags, link, link_state, refs, updated_at, updated_by, expires_at, weak, public, linked_by)",
            " ON CONFLICT (id) DO UPDATE SET path = excluded.path, version = excluded.version, value = excluded.value, fp = excluded.fp, comment = excluded.comment, tags = excluded.tags, link = excluded.link,
               link_state = excluded.link_state, refs = excluded.refs, updated_at = excluded.updated_at, updated_by = excluded.updated_by, expires_at = excluded.expires_at, weak = excluded.weak, public = excluded.public, linked_by = excluded.linked_by,
               rotation_error = CASE WHEN excluded.fp = secrets.fp AND COALESCE(excluded.link, '') = COALESCE(secrets.link, '') AND COALESCE(excluded.link_state, '') = COALESCE(secrets.link_state, '') THEN secrets.rotation_error ELSE NULL END,
               rotation_failed_at = CASE WHEN excluded.fp = secrets.fp AND COALESCE(excluded.link, '') = COALESCE(secrets.link, '') AND COALESCE(excluded.link_state, '') = COALESCE(secrets.link_state, '') THEN secrets.rotation_failed_at ELSE NULL END",
            20,
            &sets,
            |w, v| {
                let i = w.item;
                v.extend([Text(&w.id), Text(project), Text(env_id), Text(&i.path), Text(&i.key), Text(&i.owner), Int(w.version), w.value.as_deref().map_or(Null, Blob), text(&w.fp)]);
                v.extend([Text(&w.comment), Text(&w.tags), text(&w.link), text(&w.link_state), Text(&w.refs), Int(now), Text(by), int(w.expires_at), w.weak.map_or(Null, Text), text(&w.public), text(&w.linked_by)]);
            },
        );
        // What each link names, for products' changes to it (syncs::due_for_source).
        for w in &sets {
            if let Some((kind, r#ref)) = w.link.as_deref().and_then(link_ref) {
                c.execute("INSERT INTO link_refs (link_kind, link_ref, project_id) VALUES (?, ?, ?) ON CONFLICT (link_kind, link_ref, project_id) DO NOTHING", code_sql::params![kind, r#ref, project])?;
            }
        }
        steps.insert("INSERT INTO folders (env_id, path, created_at)", " ON CONFLICT (env_id, path) DO NOTHING", 3, &folders, |p, v| v.extend([Text(env_id), Text(p), Int(now)]));
        // A moved key's history goes with it: its versions are read where it is now. A decoy's
        // record follows it too (a no-op for every other key).
        for (id, to) in &moved {
            steps.push("UPDATE versions SET path = ? WHERE secret_id = ?".into(), vec![Text(to), Text(id)]);
        }
        for (id, to) in &moved {
            steps.push("UPDATE decoys SET path = ? WHERE secret_id = ?".into(), vec![Text(to), Text(id)]);
        }
        steps.insert(
            "INSERT INTO versions (secret_id, version, seq, project_id, env_id, path, key, owner, op, what, value, fp, comment, tags, link, at, by, expires_at)",
            "",
            18,
            &writes,
            |w, v| {
                let i = w.item;
                v.extend([Text(&w.id), Int(w.version), Int(seq), Text(project), Text(env_id), Text(&i.path), Text(&i.key), Text(&i.owner), Text(if w.set { "set" } else { "delete" })]);
                v.extend([Text(&w.what), w.value.as_deref().map_or(Null, Blob), text(&w.fp), Text(&w.comment), Text(&w.tags), text(&w.link), Int(now), Text(by), int(w.expires_at)]);
            },
        );
        steps.run(c)?;
    }
    // A shared value's references into an environment that asks for approved reveals are lasting
    // access (gated_links.rs): they follow the value, and a new one needs a lasting approval of a
    // person's, never on roll's own rotation or rename. Personal values are their person's alone,
    // whose every read is asked as a reveal already.
    let mut slots: Vec<crate::gated_links::Slot<'_>> = vec![];
    for w in writes.iter().filter(|w| w.item.owner.is_empty()) {
        if let ItemAction::Move { from, .. } = &w.item.action {
            slots.push(crate::gated_links::Slot { path: from, key: &w.item.key, refs: None });
        }
        let refs = w.set.then(|| crate::from_json::<Vec<String>>(&w.refs).iter().flat_map(|d| crate::refs::refs(&format!("${{{d}}}"))).collect());
        slots.push(crate::gated_links::Slot { path: &w.item.path, key: &w.item.key, refs });
    }
    let me = crate::gated_links::Maker::caller(caller);
    crate::gated_links::follow_values(c, mac, caller, author.unwrap_or(&me), env, &slots, !matches!(via, Via::Rotation | Via::Rename), now)?;
    // A managed credential no secret uses any more keeps working for its grace period, then
    // the sweeper revokes it; a delete with `retire_now` makes it due now (revoked once this
    // commits: [`Secrets::revoke_retired_now`]).
    let mut ended_now: BTreeSet<String> = BTreeSet::new();
    for (cred, (link, state, held, now_)) in dropped_credentials {
        let still: i64 = c.query_row("SELECT COUNT(*) FROM secrets WHERE env_id = ? AND link_state LIKE ?", [env.id.as_str(), &format!("%\"credential\":\"{cred}\"%")], |r| r.get(0))?;
        if still == 0 && let Some(handle) = state.get("handle") {
            // A leaked one still waiting for the one that takes its place here gets no grace.
            let at = if now_ || crate::sweep::spent(Some(&state)) { now } else { now + link.grace_minutes() as i64 * 60_000 };
            retire(c, env, &link, (handle, crate::moves::homed(&state)), &held, &caller.principal, at, now)?;
            if now_ {
                ended_now.extend(held.into_iter().map(|(_, k, _)| k));
            }
        }
    }
    // Previous versions' credentials still in their grace, of the keys deleted with `retire_now`:
    // due now too, once no key that held one is left.
    let retiring: Vec<&Item> = items.iter().filter(|i| i.owner.is_empty() && matches!(i.action, ItemAction::Delete { retire_now: true })).collect();
    if !retiring.is_empty() {
        let leases: Vec<(String, String)> = c.query("SELECT id, held FROM leases WHERE env_id = ? AND kind = 'retired' AND revoked_at IS NULL AND expires_at > ? AND held IS NOT NULL", params![env.id, now], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for (id, held) in leases {
            let Ok(held) = serde_json::from_str::<Vec<Held>>(&held) else { continue };
            let Some(i) = retiring.iter().find(|i| held.iter().any(|(p, k, _)| *p == i.path && *k == i.key)) else { continue };
            let mut left = false;
            for (p, k, _) in &held {
                left |= c.query_row("SELECT 1 FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [env.id.as_str(), p, k], |_| Ok(())).optional()?.is_some();
            }
            if !left {
                c.execute("UPDATE leases SET expires_at = ? WHERE id = ? AND revoked_at IS NULL", params![now, id])?;
                ended_now.insert(i.key.clone());
            }
        }
    }
    let paths = items.iter().flat_map(Item::paths).collect::<BTreeSet<_>>();
    let across = paths.len() > 1;
    let path = match paths {
        s if s.len() == 1 => s.into_iter().next().unwrap_or("/").to_string(),
        _ => "/".to_string(),
    };
    let change = Change { seq, environment: env.slug.clone(), path, kind: kind.into(), message: message.into(), by: caller.did().to_string(), at: now, keys: diffs.len() as i64 };
    c.execute(
        "INSERT INTO changes (project_id, seq, env_id, path, kind, message, by, at, keys) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![project, seq, env.id, change.path, kind, message, change.by, now, change.keys],
    )?;
    // One audit row for the shared keys, and one for each person whose personal values it wrote:
    // a row can't be answered in part (the chain covers its every field), and a personal write's
    // row is its person's alone (`audit::Row::personal_of`). A change of shared keys only, or of
    // none, is one row, as ever.
    let mut groups: BTreeMap<&str, Vec<&ItemDiff>> = BTreeMap::new();
    for d in &diffs {
        groups.entry(d.owner.as_str()).or_default().push(d);
    }
    if !groups.keys().any(|owner| !owner.is_empty()) {
        groups.entry("").or_default();
    }
    let action = format!("secrets.{kind}");
    let opted = opted.iter().map(|o| format!("; {o}")).collect::<String>();
    let mut rows = vec![];
    // The shared keys' row first ('' sorts first): it carries the event and what was opted in.
    for (n, (owner, group)) in groups.into_iter().enumerate() {
        let keys: Vec<String> = group.iter().map(|d| d.key.clone()).collect();
        let summary = format!("#{seq} {}{}", summarize(&group), if n == 0 { opted.as_str() } else { "" });
        let event = if owner.is_empty() { change_event(&writes, via, seq, &keys, across) } else { None };
        rows.push(audit::Row { keys, summary, event, personal_of: (!owner.is_empty()).then(|| owner.to_string()) });
    }
    audit::record_rows(c, mac, project, caller, &action, Some(&env.slug), Some(&change.path), rows, now)?;
    if !ended_now.is_empty() {
        let keys: Vec<String> = ended_now.into_iter().collect();
        audit::record(c, mac, project, caller, "secrets.rotate", Some(&env.slug), Some(&change.path), &keys, &format!("#{seq} ended the credential(s) {} held now, with the delete, before their grace", keys.join(", ")), now)?;
    }
    Ok((change, diffs))
}

/// A write's change to a key's tags, refused or allowed as it is now (`cur`: none for a new key):
/// sensitive is for good, since taking the tag off would hand the value back to people, and an
/// opt-in for one of roll's uses (`names::USE_PREFIX`: a product may then act with a sensitive
/// key wherever it reaches) is an admin's of the key's folder to add or remove, never a writer's.
/// An approved change request carries `approver`'s authority: an admin of the folder now who
/// approved it. What it opts in or out, for the audit row (with that approver).
fn tag_change(at: &Scope<'_>, key: &str, cur: Option<&[String]>, new: &[String], caller: &Caller, approver: Option<&str>) -> Result<Vec<String>> {
    if cur.is_some_and(names::sensitive) && !names::sensitive(new) {
        return Err(Error::BadRequest(format!("{key} is sensitive for good: delete it and set it again to have a value people can read")));
    }
    if cur.is_some_and(names::no_inherit) && !names::no_inherit(new) {
        return Err(Error::BadRequest(format!("{key} is {} for good: delete it and set it again for environments based on this one to inherit it", names::NO_INHERIT)));
    }
    let (before, after) = (names::uses(cur.unwrap_or_default()), names::uses(new));
    if before == after {
        return Ok(vec![]);
    }
    let by = match approver {
        _ if caller.allows(Action::Admin, at) => String::new(),
        Some(a) => format!(" (approved by {a})"),
        None => return Err(Error::Forbidden(format!("only an admin of {key}'s folder may opt it in or out for one of roll's uses (its {}… tags), or approve a request that does", names::USE_PREFIX))),
    };
    let added = after.difference(&before).map(|t| format!("{key} opted in for {t}{by}"));
    Ok(added.chain(before.difference(&after).map(|t| format!("{key} no longer opted in for {t}{by}"))).collect())
}

/// The tags each shared key has now, by folder and key.
type TagsNow = BTreeMap<(String, String), Vec<String>>;

/// A folder, key and version that held a credential.
pub(crate) type Held = (String, String, i64);

/// A credential no secret holds any more: revoked by the sweeper at `at`. `held`: the key versions
/// that held it (`leases.held`), so it can be retired sooner ([`Secrets::retire_previous_now`]).
/// `homed`: what it was made knowing of its resource's home ([`crate::moves::homed`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn retire(c: &Conn<'_>, env: &EnvRow, link: &Link, (handle, homed): (&Json, Option<bool>), held: &[Held], by: &str, at: i64, now: i64) -> Result<()> {
    let held = (!held.is_empty()).then(|| json(&held));
    c.execute(
        "INSERT INTO leases (id, project_id, env_id, key, kind, link, handle, consumer, issued_at, expires_at, revoked_at, held, homed) VALUES (?, ?, ?, '', 'retired', ?, ?, ?, ?, ?, NULL, ?, ?)",
        params![names::new_id("lse", 16), env.project_id, env.id, json(link), json(handle), by, now, at, held, homed.map(i64::from)],
    )?;
    Ok(())
}

/// Moved keys one summary names at most.
const MOVES_NAMED: usize = 10;

/// What a change did, for its log line: counts, and which keys moved. Never a value, nor a folder
/// (the line is read by who may not read the one a key went to; the change itself has it).
pub(crate) fn summarize<D: std::borrow::Borrow<ItemDiff>>(diffs: &[D]) -> String {
    let diffs: Vec<&ItemDiff> = diffs.iter().map(std::borrow::Borrow::borrow).collect();
    let count = |w: &str| diffs.iter().filter(|d| d.what.first().map(String::as_str) == Some(w)).count();
    let (added, deleted) = (count("added"), count("deleted"));
    let moves: Vec<&str> = diffs.iter().filter(|d| d.what.first().is_some_and(|w| w.starts_with("moved from "))).map(|d| d.key.as_str()).collect();
    let changed = diffs.len() - added - deleted - moves.len();
    let mut parts = vec![];
    for (n, w) in [(added, "added"), (changed, "changed"), (deleted, "deleted")] {
        if n > 0 {
            parts.push(format!("{n} {w}"));
        }
    }
    if !moves.is_empty() {
        let more = moves.len().saturating_sub(MOVES_NAMED);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        parts.push(format!("{} moved ({}{more})", moves.len(), moves[..moves.len().min(MOVES_NAMED)].join(", ")));
    }
    if parts.is_empty() { "no changes".into() } else { parts.join(", ") }
}

/// The `seq` of the environment's last change.
pub(crate) fn last_seq(c: &Conn<'_>, env_id: &str) -> Result<i64> {
    Ok(c.query_row("SELECT COALESCE(MAX(seq), 0) FROM changes WHERE env_id = ?", [env_id], |r| r.get(0))?)
}

fn change_row(r: &code_sql::Row<'_>) -> code_sql::Result<Change> {
    Ok(Change { seq: r.get(0)?, environment: r.get(1)?, path: r.get(2)?, kind: r.get(3)?, message: r.get(4)?, by: r.get(5)?, at: r.get(6)?, keys: r.get(7)? })
}

pub(crate) const CHANGE_COLUMNS: &str = "c.seq, e.slug, c.path, c.kind, c.message, c.by, c.at, c.keys";

/// The answer of a single-key write.
#[derive(Debug, Serialize)]
pub struct Written {
    pub change: Option<Change>,
    pub secret: Option<crate::read::Secret>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Applied {
    pub change: Option<Change>,
    pub items: Vec<ItemDiff>,
    pub warnings: Vec<String>,
    /// The change request opened instead, on a protected environment (promote).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<crate::requests::Request>,
    /// A live link's rotation still running, answered instead of a second one (a 202).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<crate::sweep::Pending>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Rollback {
    pub to: Option<i64>,
    pub at: Option<i64>,
    pub message: Option<String>,
    #[serde(default)]
    pub bypass: bool,
    /// Why, with `bypass`: required, and audited.
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Promote {
    pub path: Option<String>,
    pub keys: Option<Vec<String>>,
    pub message: Option<String>,
    /// Say what it would do ([`PromotePlan`]) and write nothing.
    #[serde(default)]
    pub dry_run: bool,
    /// Each key the caller reviewed, with its [`PromoteRow::source_stamp`] from the plan: the
    /// apply copies exactly those keys as the plan saw them, or is refused (409 `stale`) when the
    /// source moved since (a key changed, went, or another now differs). Absent: whatever the
    /// source holds now.
    #[serde(default)]
    pub expect: Option<BTreeMap<String, String>>,
}

/// What a promote would do (`dry_run`), by fingerprint: no value.
#[derive(Debug, Serialize)]
pub struct PromotePlan {
    pub from: String,
    pub to: String,
    pub path: String,
    /// The target takes changes only through approvals (protected, or a folder's change policy):
    /// promoting opens a change request.
    pub request: bool,
    /// Each key it would add or change. A promote never removes a key: one only in the target stays.
    pub rows: Vec<PromoteRow>,
}

#[derive(Debug, Serialize)]
pub struct PromoteRow {
    /// `what` is `added`, or what changes (`changed` for the value, `comment`, `tags`, `link`,
    /// `expiry`); the fingerprints are the target's now and the one it would get, where the caller
    /// may reveal the key there.
    #[serde(flatten)]
    pub item: ItemDiff,
    /// Why the key is probably meant to differ between the two environments, so a client leaves it
    /// out unless asked: the target's own credential (linked there), a link to a resource of the
    /// source's, or a name that says it's a credential or an address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_environment: Option<String>,
    /// The source key as the plan saw it (a digest of its version, comment, tags, link and expiry;
    /// no value): sent back in `expect`, so the apply copies what was reviewed or nothing.
    pub source_stamp: String,
}

/// A promote's source stamp: 16 bytes of SHA-256, hex.
fn stamp(seen: &Json) -> String {
    use roll_crypto::sha2::Digest as _;
    crate::pki::hex(&roll_crypto::sha2::Sha256::digest(seen.to_string().as_bytes())[..16])
}

/// Name endings that say a value is where something is: each environment points at its own.
const ADDRESS: &[&str] = &["_URL", "_URI", "_DSN", "_HOST", "_HOSTNAME", "_ENDPOINT", "_DOMAIN", "_ORIGIN"];

/// Why `key` is probably meant to differ between `from` and `to` (a [`PromoteRow`]'s
/// `per_environment`). A key the target lacks is what promoting is for: only a link to the
/// source's resource (live or dynamic: a managed one gets a credential of the target's own) says so.
fn per_environment(key: &str, added: bool, from_link: Option<&Link>, to_link: Option<&Link>, from: &str, to: &str) -> Option<String> {
    if to_link.is_some() {
        return Some(format!("{to}'s own credential (linked there)"));
    }
    match from_link {
        Some(l) if l.mode != Mode::Managed => return Some(format!("linked to a resource of {from}'s")),
        Some(_) if !added => return Some(format!("linked in {from}: {to} would get a credential of its own")),
        _ => {}
    }
    if added {
        return None;
    }
    let k = key.to_ascii_uppercase();
    if ADDRESS.iter().any(|e| k.ends_with(e)) {
        return Some("an address, by its name: each environment points at its own".into());
    }
    crate::strength::names_credential(&k).then(|| "a credential, by its name: each environment has its own".into())
}

/// Whether `by` may still `what` couldn't be looked up (`e`, for the log).
pub(crate) fn right_unread(by: &str, what: &str, e: &str) -> Error {
    tracing::warn!("whether {by} may still {what} couldn't be looked up: {e}");
    Error::Unread(format!("roll couldn't check just now whether {by} may still {what}"))
}

impl Secrets {
    /// Issue the managed credentials `items` link to (outside any transaction), and check every
    /// link: its kind, field, mode, and that the resource is in the project.
    pub(crate) fn prepare(&self, project: &str, env_slug: &str, items: &[Item], caller: &Caller) -> Result<Prepared> {
        let mut out = Prepared { items: items.to_vec(), fresh: vec![] };
        self.keeps_links_reached(project, env_slug, items, caller)?;
        let wants_link = items.iter().any(|i| matches!(&i.action, ItemAction::Set { link: Some(Some(_)), .. }));
        if !wants_link {
            return Ok(out);
        }
        let resources = self.members(project)?;
        let dek = self.project(project)?;
        // Existing credentials of the environment, with their folders: a new secret that links to
        // one shares it ([`Secrets::shared_within`]).
        let existing: Vec<(String, Link, Json)> = self.db.read(|c| {
            let env = envs::by_slug(c, project, env_slug);
            let Ok(env) = env else { return Ok::<_, Error>(vec![]) };
            Ok(c.query("SELECT path, link, link_state FROM secrets WHERE env_id = ? AND link_state IS NOT NULL", [&env.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
                .into_iter()
                .filter_map(|(p, l, s)| Some((p, serde_json::from_str(&l).ok()?, serde_json::from_str(&s).ok()?)))
                .collect())
        })?;
        // Credentials issued or shared in this batch, by (kind, ref, credential, folder).
        let mut issued: BTreeMap<(String, String, String, String), Credential> = BTreeMap::new();
        let mut result = Ok(());
        for item in &mut out.items {
            let ItemAction::Set { link: Some(Some(link)), value, .. } = &item.action else { continue };
            let (link, has_value) = (link.clone(), value.is_some());
            // The project's own resource first: a provider's check asks the product, which would
            // say whether someone else's resource exists.
            if !resources.contains(&(link.kind.clone(), link.r#ref.clone())) {
                result = Err(Error::BadRequest(self.not_linkable(project, &link.kind, &link.r#ref)));
                break;
            }
            if let Err(e) = self.links.check(&link).and_then(|()| self.may_link(project, env_slug, &item.key, &link, caller)).and_then(|()| self.may_link_resource(&item.key, &link, caller)) {
                result = Err(e);
                break;
            }
            if link.mode != Mode::Managed || has_value {
                continue;
            }
            // The same link on an existing secret: keep its credential.
            let keeps = match self.keeps_credential(project, env_slug, item, &link) {
                Ok(keeps) => keeps,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            if keeps {
                if let ItemAction::Set { link, .. } = &mut item.action {
                    *link = None;
                }
                continue;
            }
            let cred = self.links.credential(&link).unwrap_or("default").to_string();
            // Options (a branch, a permission) are part of what's issued: only equal links share,
            // and only within one folder.
            let within = self.shared_within(&link, &item.path);
            let group = (link.kind.clone(), link.r#ref.clone(), format!("{cred}:{}", json(&link.options)), within.unwrap_or_default().to_string());
            if !issued.contains_key(&group) {
                let home = match self.home_of(&link.kind, &link.r#ref) {
                    Ok(home) => home,
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                };
                let homed = home.as_deref() == Some(project);
                // Not one that ends because its resource moved away.
                let away = home.is_some() && !homed;
                let mut equal = existing.iter().filter(|(p, l, _)| within.is_none_or(|w| p == w) && self.one_login(l, &link));
                let shared = equal.clone().find(|(_, _, s)| !crate::sweep::spent(Some(s)) && !(away && crate::moves::homed(s) == Some(true)));
                let entry = match shared {
                    Some((_, _, state)) => (open_parts(&dek, project, state)?, state.clone()),
                    None => {
                        if let Ok(p) = self.provider_for(&link.kind, &link.r#ref)
                            && p.exclusive_for(&link.r#ref)
                            && let Some(other) = self.holder(project, env_slug, &link, items)?
                        {
                            result = Err(Error::Conflict("in_use", format!("{} {} already issues {other}'s credential: one environment per resource of this kind", link.kind, p.name(&link.r#ref).unwrap_or_else(|| link.r#ref.clone()))));
                            break;
                        }
                        let label = format!("roll secrets {env_slug} {}", item.key);
                        let by = match self.linker_reaches(caller.made_by(), &link) {
                            Ok(reaches) => reaches.then(|| caller.made_by().to_string()),
                            Err(e) => {
                                result = Err(e);
                                break;
                            }
                        };
                        match self.provider_for(&link.kind, &link.r#ref).and_then(|p| p.issue(&link.r#ref, &cred, &link, &label, None)) {
                            Ok(i) => {
                                let beside = equal.any(|(_, _, s)| crate::sweep::spent(Some(s))).then(|| item.path.clone());
                                out.fresh.push(Fresh { link: link.clone(), handle: i.handle.clone(), by, homed, beside });
                                let parts = i.parts.clone();
                                (parts, seal_parts(&dek, project, i, self.db.now_ms()?))
                            }
                            Err(e) => {
                                result = Err(e);
                                break;
                            }
                        }
                    }
                };
                issued.insert(group.clone(), entry);
            }
            let (parts, state) = &issued[&group];
            let Some(v) = parts.get(&link.field) else {
                result = Err(Error::Link(format!("{} didn't issue {}", link.kind, link.field)));
                break;
            };
            if let ItemAction::Set { value, link_state, .. } = &mut item.action {
                *value = Some(v.clone());
                *link_state = Some(state.clone());
            }
        }
        if let Err(e) = result {
            self.discard(project, &out);
            return Err(e);
        }
        Ok(out)
    }

    /// Whether `item`'s key has `link` already on a credential that works: not one that was ended, or
    /// ends because its resource moved to another project ([`crate::moves`]). Linking such a key
    /// again gives it a new one, and so does linking one whose leaked credential waits for its
    /// replacement ([`crate::sweep::spent`]).
    fn keeps_credential(&self, project: &str, env_slug: &str, item: &Item, link: &Link) -> Result<bool> {
        let has = self.db.read(|c| {
            let Ok(env) = envs::by_slug(c, project, env_slug) else { return Ok::<_, Error>(None) };
            Ok(current(c, &env.id, &item.path, &item.key, &item.owner)?.filter(|cur| cur.link.as_ref() == Some(link)).map(|cur| cur.link_state))
        })?;
        let Some(state) = has else { return Ok(false) };
        if crate::sweep::spent(state.as_ref()) {
            return Ok(false);
        }
        Ok(state.as_ref().and_then(crate::moves::homed) != Some(true) || !self.moved_away(project, &link.kind, &link.r#ref)?)
    }

    /// Whether `link`'s resource is at home in `project`, for the write that keeps a credential just
    /// issued on it to keep too ([`crate::moves::note`]): a move after this answer finds the note
    /// and ends the credential, one before it is this answer's.
    ///
    /// `was`: it was at home there before the credential was made (or the one this replaces was).
    /// At home in another project since, it's refused whoever still reaches it: its old project
    /// keeps no login it was given while the resource was its own.
    pub(crate) fn still_homed(&self, project: &str, link: &Link, was: bool) -> Result<bool> {
        let home = self.home_of(&link.kind, &link.r#ref)?;
        let homed = home.as_deref() == Some(project);
        if was && home.is_some() && !homed {
            return Err(Error::Conflict("relink", crate::moves::moved(link)));
        }
        Ok(homed)
    }

    /// [`Secrets::still_homed`], and refuse to keep a credential just issued on `link` for `by` once
    /// `by` no longer reaches the resource, or `project` no longer has it: it may have changed hands
    /// while its product made the credential. Asked after the issue, in the write that keeps it.
    pub(crate) fn still_reached(&self, project: &str, link: &Link, by: Option<&str>, was: bool) -> Result<bool> {
        let homed = self.still_homed(project, link, was)?;
        if self.links.get(&link.kind)?.link_asks(link).is_none() {
            return Ok(homed);
        }
        if !self.on_canvas(project, link)? {
            return Err(Error::Conflict("relink", format!("{} {} isn't in this project any more", link.kind, link.r#ref)));
        }
        match by {
            Some(by) if !self.linker_reaches(by, link)? => Err(Error::Conflict("relink", crate::read::lapsed(by, link))),
            _ => Ok(homed),
        }
    }

    /// [`Secrets::still_reached`] for everything [`Secrets::prepare`] issued for environment `slug`:
    /// its items, with the answer kept on each new credential.
    pub(crate) fn still_reached_all<'a>(&self, c: &Conn<'_>, project: &str, slug: &str, p: &'a Prepared) -> Result<std::borrow::Cow<'a, [Item]>> {
        let mut items = std::borrow::Cow::Borrowed(p.items.as_slice());
        for f in &p.fresh {
            // The other keys of the login this one takes the place of were given theirs since.
            if let Some(path) = &f.beside
                && self.login_beside(c, project, &envs::by_slug(c, project, slug)?.id, &f.link, path)?.is_some()
            {
                return Err(Error::Conflict("conflict", format!("{} {} got a new credential in {slug}:{path} meanwhile: try again", f.link.kind, f.link.r#ref)));
            }
            let homed = self.still_reached(project, &f.link, f.by.as_deref(), f.homed)?;
            for i in items.to_mut() {
                if let ItemAction::Set { link: Some(Some(l)), link_state: Some(s), .. } = &mut i.action
                    && l.kind == f.link.kind
                    && l.r#ref == f.link.r#ref
                    && s.get("handle") == Some(&f.handle)
                {
                    crate::moves::note(s, homed);
                }
            }
        }
        Ok(items)
    }

    /// Whether two links are parts of one credential where it's shared: the options (a branch, a
    /// permission) are part of what's issued.
    fn one_login(&self, a: &Link, b: &Link) -> bool {
        a.kind == b.kind && a.r#ref == b.r#ref && a.mode == b.mode && a.options == b.options && self.links.credential(a).unwrap_or("default") == self.links.credential(b).unwrap_or("default")
    }

    /// The working credential (its link state) that a key equal to `link` holds where `path` shares
    /// one ([`Secrets::shared_within`]): what [`Secrets::prepare`] would give `link` there. A key
    /// whose own is [`crate::sweep::spent`] takes this one, never one more: the two may be an id and
    /// its secret, and those of two credentials open nothing.
    pub(crate) fn login_beside(&self, c: &Conn<'_>, project: &str, env: &str, link: &Link, path: &str) -> Result<Option<Json>> {
        let within = self.shared_within(link, path);
        for (p, l, s) in c.query("SELECT path, link, link_state FROM secrets WHERE env_id = ? AND link_state IS NOT NULL ORDER BY path, key", [env], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (Ok(l), Ok(s)) = (serde_json::from_str::<Link>(&l), serde_json::from_str::<Json>(&s)) else { continue };
            if within.is_none_or(|w| p == w) && self.one_login(&l, link) && !crate::sweep::spent(Some(&s)) && !(crate::moves::homed(&s) == Some(true) && self.moved_away(project, &link.kind, &link.r#ref)?) {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    /// Where a managed link's credential is shared: among the keys of `path` only (a folder is one
    /// consumer, so two services linking one bucket get keys of their own, and rotating or
    /// retiring one's never touches the other's), or the whole environment (none) for a resource
    /// that has one credential per project ([`crate::links::LinkProvider::exclusive_for`]).
    pub(crate) fn shared_within<'a>(&self, link: &Link, path: &'a str) -> Option<&'a str> {
        (!self.links.get(&link.kind).is_ok_and(|p| p.exclusive_for(&link.r#ref))).then_some(path)
    }

    /// What linking `link` in `env` asks beyond writing the key ([`crate::links::LinkProvider::link_needs`]),
    /// as (action, scope) pairs: none for most kinds.
    pub(crate) fn link_needs<'a>(&self, project: &'a str, env: &'a str, link: &Link) -> Result<Vec<(Action, Scope<'a>)>> {
        let Some(n) = self.links.get(&link.kind)?.link_needs(link, env)? else { return Ok(vec![]) };
        // The resource's, not the values there: a CA is in no folder.
        let at = if n.in_env { Scope::env(project, env) } else { Scope::project(project) }.takes(Takes::Named);
        Ok(n.actions.iter().map(|a| (*a, at)).collect())
    }

    /// Refuse `caller` writing `link` on `key` in `env` unless they reach what linking it asks: a
    /// CA's links ask what signing with it directly does.
    fn may_link(&self, project: &str, env: &str, key: &str, link: &Link, caller: &Caller) -> Result<()> {
        let needs = self.link_needs(project, env, link)?;
        let Some((action, at)) = needs.iter().find(|(a, at)| !caller.allows(*a, at)) else { return Ok(()) };
        caller.kept(*action, at)?;
        // Not found for a project the caller can't see, as `need` answers.
        if let Err(e @ Error::NotFound(_)) = caller.need(*action, at) {
            return Err(e);
        }
        let name = self.links.get(&link.kind).ok().and_then(|p| p.name(&link.r#ref)).unwrap_or_else(|| link.r#ref.clone());
        let asks: Vec<&str> = needs.iter().map(|(a, _)| a.as_str()).collect();
        let place = if at.env.is_some() { format!("environment {env}") } else { "the whole project".to_string() };
        Err(Error::Forbidden(format!(
            "{key}: linking {} {name} takes {} on {place}, as signing with it directly does (its certificates are good wherever it's trusted){}",
            link.kind,
            asks.join(" and "),
            if at.env.is_some() { "" } else { ", or its admin names the environments it links in" }
        )))
    }

    /// Refuse `caller` writing `link` on `key` unless their grant allows, on the resource itself,
    /// what the link hands out of it ([`crate::links::LinkProvider::link_asks`]: `reveal` on a
    /// Postgres project for its owner URL or a role of its own, more for a bucket's admin key or a
    /// search cluster's data key), as the product's own request for it would be decided. Admin of
    /// a folder, or of one environment, isn't thereby anyone on the project's databases.
    fn may_link_resource(&self, key: &str, link: &Link, caller: &Caller) -> Result<()> {
        let Some(asks) = self.links.get(&link.kind)?.link_asks(link) else { return Ok(()) };
        let ok = match &self.workloads {
            Some(w) => caller.grants.each_grant(&|g| asks.actions.iter().all(|a| w.grant_allows(g, asks.product, asks.kind, &link.r#ref, *a))),
            None => caller.grants.everything(),
        };
        if ok {
            return Ok(());
        }
        let name = self.links.get(&link.kind).ok().and_then(|p| p.name(&link.r#ref)).unwrap_or_else(|| link.r#ref.clone());
        Err(Error::Forbidden(format!(
            "{key}: linking {} {name} takes {} on it in {}, as reading or making its credentials there does: being an admin of this folder isn't",
            link.kind,
            asks.says(),
            asks.product
        )))
    }

    /// Whether whoever wrote `link` (`by`, a row's `linked_by`) may still do what it hands out of
    /// another product's resource ([`crate::links::LinkProvider::link_asks`]), as they are now: a
    /// person while they can sign in and their session allows it on the resource (an admin
    /// account always); a person's token stands for its person, as a registration's does, even
    /// once it ends; a token with no person by its own rules while roll-access honours it; the
    /// operator always. Asked at every live read, dynamic issue and managed rotation, and by
    /// health (`link_lapsed`). A link that hands out nothing of another product: yes. A lookup that
    /// failed is [`Error::Unread`], never a no: whoever asks gives nothing on it, and ends nothing
    /// it can't make again ([`crate::sweep::Ends::Unsure`]).
    pub(crate) fn linker_reaches(&self, by: &str, link: &Link) -> Result<bool> {
        let Some(asks) = self.links.get(&link.kind)?.link_asks(link) else { return Ok(true) };
        let Some(w) = &self.workloads else { return Ok(matches!(self.maker(by)?, crate::caller::Origin::Operator)) };
        let unread = |e: String| right_unread(by, &format!("use {} {}", link.kind, link.r#ref), &e);
        // One clear no is the answer, whatever else couldn't be read.
        let all = |f: &dyn Fn(roll_auth::scope::Action) -> std::result::Result<bool, String>| {
            let mut failed = None;
            for a in &asks.actions {
                match f(*a) {
                    Ok(true) => {}
                    Ok(false) => return Ok(false),
                    Err(e) => failed = Some(e),
                }
            }
            failed.map_or(Ok(true), |e| Err(unread(e)))
        };
        let person = |user: &str| all(&|a| w.person_reaches(user, asks.product, asks.kind, &link.r#ref, a));
        if let (Some(id), Some(grants)) = (by.strip_prefix("token:"), &self.grants) {
            return match grants.try_owner(id).map_err(unread)? {
                Some(Some(user)) => person(&user),
                Some(None) => all(&|a| w.token_reaches(id, asks.product, asks.kind, &link.r#ref, a)),
                None => Ok(false),
            };
        }
        match self.maker(by)? {
            crate::caller::Origin::Gone => Ok(false),
            crate::caller::Origin::Operator => Ok(true),
            crate::caller::Origin::Person(user) => person(&user),
        }
    }

    /// Whether `link`'s resource is on `project`'s canvas and the project stands for it, as
    /// [`Secrets::members`] has it for the products' resources: [`Error::Unread`] when the
    /// workspace couldn't say.
    pub(crate) fn on_canvas(&self, project: &str, link: &Link) -> Result<bool> {
        let unread = |e: &dyn std::fmt::Display| crate::health::place_unread(&format!("{} {}", link.kind, link.r#ref), e);
        let p = self.workspace.get(roll_workspace::Scope::All, project).map_err(|e| match e {
            roll_workspace::Error::NotFound(_) => Error::Internal(e.to_string()),
            e => unread(&e),
        })?;
        let refs = roll_workspace::Kind::parse(&link.kind).map_or_else(|_| vec![link.r#ref.clone()], |k| self.workspace.kept_as(k, &link.r#ref));
        let Some(r) = p.resources.iter().find(|r| r.kind.as_str() == link.kind && refs.contains(&r.r#ref)) else { return Ok(false) };
        if self.workspace.trusts(&p, r.kind, &r.r#ref) {
            return Ok(true);
        }
        // A no only when both say so: `trusts` takes a failed lookup for one.
        match self.workspace.trusts_read(project, r.kind, &r.r#ref) {
            Ok(false) => Ok(false),
            Ok(true) => Err(unread(&"the answer changed meanwhile")),
            Err(e) => Err(unread(&e)),
        }
    }

    /// A write to a key that keeps a link [`Secrets::link_needs`] guards (a comment, tags) makes
    /// `caller` the row's writer, who vouches for the link when it issues: refused unless they may
    /// link it themselves.
    fn keeps_links_reached(&self, project: &str, env: &str, items: &[Item], caller: &Caller) -> Result<()> {
        if !items.iter().any(|i| matches!(i.action, ItemAction::Set { link: None, .. })) {
            return Ok(());
        }
        let linked: BTreeMap<(String, String, String), Link> = self.db.read(|c| {
            let Ok(env) = envs::by_slug(c, project, env) else { return Ok::<_, Error>(BTreeMap::new()) };
            let rows: Vec<(String, String, String, String)> =
                c.query("SELECT path, key, owner, link FROM secrets WHERE env_id = ? AND link IS NOT NULL", [&env.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.into_iter().filter_map(|(p, k, o, l)| Some(((p, k, o), serde_json::from_str(&l).ok()?))).collect())
        })?;
        for i in items {
            if let ItemAction::Set { link: None, .. } = i.action
                && let Some(l) = linked.get(&(i.path.clone(), i.key.clone(), i.owner.clone()))
            {
                self.may_link(project, env, &i.key, l, caller)?;
            }
        }
        Ok(())
    }

    /// A linked key's field, when its provider says it's secret: `a postgres password`.
    pub(crate) fn secret_field(&self, link: Option<&Link>) -> Option<String> {
        let l = link?;
        let p = self.links.get(&l.kind).ok()?;
        let f = p.fields().iter().find(|f| f.field == l.field && f.secret)?;
        Some(format!("a {} {}", l.kind, f.label.to_lowercase()))
    }

    /// What this project may link, sink to or sync to, as (kind, ref): its canvas's resources and
    /// its own registrations (rotators, SaaS rotators, databases, directories, Snowflake accounts and MongoDB Atlas projects outside roll, AWS roles and IAM users, cloud
    /// accounts, Kubernetes clusters, CAs, SSH CAs and GitHub Apps), checked on every write, read, issue, rotation and delivery (a
    /// resource can move to another project).
    ///
    /// A person's project (docs/accounts.md) has only what the workspace trusts it for
    /// ([`roll_workspace::Workspace::trusts`]) and its own registrations: anyone may put any
    /// resource on their own canvas, and a link reaches a resource as the operator.
    pub(crate) fn members(&self, project: &str) -> Result<BTreeSet<(String, String)>> {
        let mut out = self.members_as_kept(project)?;
        // By every ref a link may have for it. And by none that means another one by now.
        let queues: Vec<_> = out.iter().filter(|(kind, _)| kind == roll_workspace::Kind::Queue.as_str()).cloned().collect();
        for (kind, kept) in queues {
            out.remove(&(kind.clone(), kept.clone()));
            out.extend(self.workspace.kept_as(roll_workspace::Kind::Queue, &kept).into_iter().map(|r| (kind.clone(), r)));
        }
        Ok(out)
    }

    /// [`Secrets::members`], each once, as the canvas or the registration has it.
    pub(crate) fn members_as_kept(&self, project: &str) -> Result<BTreeSet<(String, String)>> {
        let p = self.workspace.get(roll_workspace::Scope::All, project).map_err(|e| Error::Internal(e.to_string()))?;
        let mut out: BTreeSet<(String, String)> = p.resources.iter().filter(|r| self.workspace.trusts(&p, r.kind, &r.r#ref)).map(|r| (r.kind.as_str().to_string(), r.r#ref.clone())).collect();
        out.extend(self.rotator_refs(project)?.into_iter().map(|(id, _)| (crate::rotators::KIND.to_string(), id)));
        out.extend(self.saas_refs(project)?.into_iter().map(|(id, _)| (crate::saas::KIND.to_string(), id)));
        out.extend(self.public_cert_refs(project)?.into_iter().map(|(id, _)| (crate::public_certs::KIND.to_string(), id)));
        out.extend(self.ca_refs(project)?.into_iter().map(|(id, _)| (crate::pki::KIND.to_string(), id)));
        out.extend(self.ssh_ca_refs(project)?.into_iter().map(|(id, _)| (crate::ssh::KIND.to_string(), id)));
        out.extend(self.cloud_refs(project)?.into_iter().map(|(kind, id, _)| (kind, id)));
        out.extend(self.aws_role_refs(project)?.into_iter().map(|(id, _)| (crate::aws::KIND.to_string(), id)));
        out.extend(self.aws_user_refs(project)?.into_iter().map(|(id, _)| (crate::iam::KIND.to_string(), id)));
        out.extend(self.outside_db_refs(project)?.into_iter().map(|(id, _)| (crate::outside::KIND.to_string(), id)));
        out.extend(self.directory_refs(project)?.into_iter().map(|(id, _)| (crate::directories::KIND.to_string(), id)));
        out.extend(self.snowflake_refs(project)?.into_iter().map(|(id, _)| (crate::snowflake::KIND.to_string(), id)));
        out.extend(self.atlas_refs(project)?.into_iter().map(|(id, _)| (crate::atlas::KIND.to_string(), id)));
        out.extend(self.kubernetes_refs(project)?.into_iter().map(|(id, _)| (crate::kubernetes::KIND.to_string(), id)));
        out.extend(self.github_app_refs(project)?.into_iter().map(|(id, _)| (crate::github_app::KIND.to_string(), id)));
        Ok(out)
    }

    /// Another environment (or another credential here, not rewritten by `items`) that holds a
    /// managed credential of `link`'s resource.
    fn holder(&self, project: &str, env_slug: &str, link: &Link, items: &[Item]) -> Result<Option<String>> {
        let rows: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            Ok::<_, Error>(c.query(
                "SELECT e.slug, s.path, s.key, s.owner, s.link FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.link_state IS NOT NULL AND s.link LIKE ? AND s.link LIKE ?",
                params![project, format!("%\"kind\":\"{}\"%", link.kind), format!("%\"ref\":\"{}\"%", link.r#ref)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?)
        })?;
        Ok(rows.into_iter().find_map(|(env, path, key, owner, l)| {
            let l: Link = serde_json::from_str(&l).ok()?;
            let rewritten = env == env_slug && items.iter().any(|i| i.path == path && i.key == key && i.owner == owner);
            (l.kind == link.kind && l.r#ref == link.r#ref && !rewritten && (env != env_slug || l.options != link.options)).then_some(env)
        }))
    }

    /// Why `kind ref` isn't something `project` may reach.
    pub(crate) fn not_linkable(&self, project: &str, kind: &str, r#ref: &str) -> String {
        let personal = self.workspace.get(roll_workspace::Scope::All, project).is_ok_and(|p| !p.owner.is_empty() && p.resources.iter().any(|r| r.kind.as_str() == kind && r.r#ref == r#ref));
        if personal {
            format!("{kind} {ref} is on this project's canvas, but roll can't tell it's yours: links, sinks and syncs reach roll's products only from the operator's projects and an admin's for now (the project's own registrations work anywhere: rotators, SaaS rotators, databases outside roll, AWS roles and IAM users, cloud accounts, Kubernetes clusters, CAs, SSH CAs and GitHub Apps)", ref = r#ref)
        } else {
            format!("{kind} {ref} isn't in this project", ref = r#ref)
        }
    }

    /// The write of what [`Secrets::prepare`] issued is done ([`crate::links::LinkProvider::settled`]).
    pub(crate) fn settle(&self, p: &Prepared) {
        for f in &p.fresh {
            if let Ok(provider) = self.links.get(&f.link.kind) {
                provider.settled(&f.link.r#ref, &f.handle);
            }
        }
    }

    /// Revoke what [`Secrets::prepare`] issued, after the write failed. One that can't be now is
    /// the sweeper's.
    pub(crate) fn discard(&self, project: &str, p: &Prepared) {
        self.settle(p);
        self.revoke_gone(project, p.fresh.iter().map(|f| (f.link.clone(), serde_json::json!({ "handle": f.handle }))).collect());
    }

    /// After a change that deleted keys with `retire_now` commits: revoke the retirements it made
    /// due (the sweeper retries a failure, at once). Outside the transaction, as a rotation's.
    pub(crate) fn revoke_retired_now(&self, project: &str, env_slug: &str, items: &[Item]) {
        if !items.iter().any(|i| matches!(i.action, ItemAction::Delete { retire_now: true })) {
            return;
        }
        let Ok(now) = self.db.now_ms() else { return };
        let due = self.db.read(|c| {
            let env = envs::by_slug(c, project, env_slug)?;
            Ok::<_, Error>(c.query("SELECT id FROM leases WHERE env_id = ? AND kind = 'retired' AND revoked_at IS NULL AND expires_at <= ?", params![env.id, now], |r| r.get::<_, String>(0))?)
        });
        for id in due.unwrap_or_default() {
            if let Err(e) = self.revoke_one(&id) {
                tracing::warn!(project, env = %env_slug, "revoking a deleted key's credential failed (the sweeper retries): {e}");
            }
        }
    }


    /// Prepare and apply `items` to `env_slug` as one change, refusing a protected environment
    /// unless `force` (an approved request, a rotation), and checking each key's expected version
    /// in the same transaction (`if_version`: the key moved since it was read, so the change is
    /// refused as `stale`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_with(&self, project: &str, env_slug: &str, items: Vec<Item>, expect: &[(usize, i64)], via: Via, message: &str, if_seq: Option<i64>, force: bool, caller: &Caller) -> Result<Applied> {
        self.commit_then(project, env_slug, items, expect, via, message, if_seq, force, caller, &|_, _, _, _| Ok(()))
    }

    /// [`Self::commit_with`], running `then` in the change's own transaction after it's applied
    /// (a decoy's mark; a secret request's answer, claimed there so the answer and its change
    /// happen together or not at all). Inside the write, which may retry: only the database.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_then(
        &self,
        project: &str,
        env_slug: &str,
        items: Vec<Item>,
        expect: &[(usize, i64)],
        via: Via,
        message: &str,
        if_seq: Option<i64>,
        force: bool,
        caller: &Caller,
        then: &dyn Fn(&Conn<'_>, &EnvRow, &Change, i64) -> Result<()>,
    ) -> Result<Applied> {
        let warnings = self.warnings(project, env_slug, &items, caller);
        // A rollback restores what was there, typed or not.
        if via != Via::Rollback {
            self.check_types(project, &items)?;
        }
        let prepared = self.prepare(project, env_slug, &items, caller)?;
        let dek = self.project(project)?;
        // A link the write adds spends the caller's lasting approval: whose approvers stand is
        // looked up first, outside the write.
        caller.prime_lasting(project)?;
        let now = self.db.now_ms()?;
        let res = self.db.write(|c| {
            let kept = self.still_reached_all(c, project, env_slug, &prepared)?;
            let env = envs::by_slug(c, project, env_slug)?;
            // Stale before protected: a writer whose read is out of date learns that, rather than
            // opening a request for it.
            check_versions(c, &env.id, &items, expect)?;
            // A restore's own load into the empty project it claimed (`projects.restoring`,
            // backup.rs): written before the archive's protection is set, whatever protection the
            // project was born with (production under a policy's `production_approvals`). An
            // archive that protects anything was asked `decides_for_others` before.
            let restoring = via == Via::Restore && c.query_row("SELECT restoring FROM projects WHERE project_id = ?", [project], |r| r.get::<_, Option<String>>(0))?.is_some();
            let force = force || restoring || own_alone(&items, caller);
            if env.needs_request() && !force {
                return Err(Error::Conflict("approval_required", format!("{} is protected: open a change request", env.slug)));
            }
            if !force {
                let paths: Vec<&str> = items.iter().flat_map(Item::paths).collect();
                if let Some(p) = crate::folder_policy::covering(c, &env.id, &paths)?.first() {
                    return Err(Error::Conflict("approval_required", format!("changes to {} in {} need approval: open a change request", p.path, env.slug)));
                }
            }
            if let Some(s) = if_seq
                && last_seq(c, &env.id)? > s
            {
                return Err(Error::Conflict("stale", format!("{} changed after #{s}", env.slug)));
            }
            let applied = apply(c, &dek, self.keys()?, &env, &kept, via, message, caller, now)?;
            then(c, &env, &applied.0, now)?;
            Ok(applied)
        });
        match res {
            Ok((change, items)) => {
                self.settle(&prepared);
                self.revoke_retired_now(project, env_slug, &prepared.items);
                // A decoy whose key this changed or deleted: its token goes now.
                if items.iter().any(|d| d.what.iter().any(|w| w == "deleted" || w == "changed" || w == "link"))
                    && let Err(e) = self.end_decoys()
                {
                    tracing::warn!(project, "ending decoys after a change failed (the sweeper retries): {e}");
                }
                // The answer's fingerprints as any other's: only where the writer may reveal the
                // key (a sensitive key's are in no diff at all).
                // Nor anyone else's personal value: none is written here today (a rollback
                // leaves them alone), and one that were would be its person's to see, as in the
                // change view.
                let all = items.len() as i64;
                let items: Vec<ItemDiff> = items.into_iter().filter(|d| d.owner.is_empty() || Some(d.owner.as_str()) == caller.owner()).map(|d| d.seen_by(caller, project, env_slug, false)).collect();
                let change = if all == 0 { None } else { without_theirs(change, all - items.len() as i64) };
                Ok(Applied { change, items, warnings, request: None, pending: None })
            }
            Err(e) => {
                self.discard(project, &prepared);
                Err(e)
            }
        }
    }

    /// Each item's own check: write or delete in its folder, and `admin` to set a link
    /// (a link reaches a resource's credentials as the operator, so who links what into which
    /// environment is an admin's choice). A value's reference to another folder needs `reveal`
    /// there, as an import or a base does: every reader of this folder (its runtimes too) would
    /// read it.
    pub(crate) fn check_items(&self, project: &str, env: &str, items: &[Item], caller: &Caller) -> Result<()> {
        caller.kept_items(project, env, items)?;
        // A grant limited to some keys: every key outside them is named at once.
        if caller.grants.limits_keys() {
            let outside: Vec<&str> = items
                .iter()
                .filter(|i| {
                    let action = takes(i, caller);
                    let from_ok = match &i.action {
                        ItemAction::Move { from, .. } => [Action::Reveal, Action::Delete].into_iter().all(|a| caller.allows(a, &Scope::at(project, env, from).key(&i.key))),
                        _ => true,
                    };
                    !caller.allows(action, &Scope::at(project, env, &i.path).key(&i.key)) || !from_ok
                })
                .map(|i| i.key.as_str())
                .collect();
            if !outside.is_empty() {
                return Err(Error::Forbidden(format!("this token may not change {} in {env}: it reaches only some keys", outside.join(", "))));
            }
        }
        items.iter().try_for_each(|i| self.check_item(project, env, i, caller))
    }

    /// One item of [`Self::check_items`].
    fn check_item(&self, project: &str, env: &str, i: &Item, caller: &Caller) -> Result<()> {
        let at = Scope::at(project, env, &i.path).key(&i.key);
        match &i.action {
            ItemAction::Delete { .. } => caller.need(takes(i, caller), &at)?,
            // Taken from one folder and written in another: write and delete where it is, write
            // where it goes.
            ItemAction::Move { from, replace } => {
                // Moving a value copies it where it goes: as a reveal then a set would, it needs
                // `reveal` where it is, so write and delete never add up to reading it.
                let there = Scope::at(project, env, from).key(&i.key);
                caller.need(Action::Reveal, &there)?;
                caller.need(Action::Write, &there)?;
                caller.need(Action::Delete, &there)?;
                caller.need(Action::Write, &at)?;
                if *replace {
                    caller.need(Action::Delete, &at)?;
                }
            }
            ItemAction::Set { link, value, .. } => {
                caller.need(Action::Write, &at)?;
                if matches!(link, Some(Some(_))) {
                    caller.need(Action::Admin, &at)?;
                }
                let refs = value.as_ref().map(|v| crate::refs::refs(v.expose())).unwrap_or_default();
                if crate::refs::folders(&refs) > crate::refs::FOLDERS_MAX {
                    return Err(Error::BadRequest(format!("{} references more than {} folders: a value may reference at most {}", i.key, crate::refs::FOLDERS_MAX, crate::refs::FOLDERS_MAX)));
                }
                for r in refs {
                    let Some(e) = r.env.as_deref().filter(|e| *e != env || r.path != i.path) else { continue };
                    if !caller.allows(Action::Reveal, &Scope::at(project, e, &r.path).key(&r.key)) {
                        return Err(Error::Forbidden(format!("{} references {}, which you may not reveal: everyone who reads {env} would read it", i.key, r.display())));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn batch(&self, project: &str, env: &str, b: Batch, caller: &Caller) -> Result<Applied> {
        self.batch_via(project, env, b, Via::Write, caller)
    }

    /// [`Self::batch`], saying how the change came about (an import, a restore).
    pub(crate) fn batch_via(&self, project: &str, env: &str, b: Batch, via: Via, caller: &Caller) -> Result<Applied> {
        let (items, expect) = self.batch_checks(project, env, &b, caller)?;
        self.commit_with(project, env, items, &expect, via, b.message.as_deref().unwrap_or_default(), b.if_seq, false, caller)
    }

    /// What [`Self::batch`] and [`Self::check_batch`] both check before the write's transaction,
    /// in one place so they can't drift: a check added here refuses a dry run too. The items and
    /// their `if_version`s.
    fn batch_checks(&self, project: &str, env: &str, b: &Batch, caller: &Caller) -> Result<(Vec<Item>, Expect)> {
        let path = names::path(b.path.as_deref().unwrap_or("/"))?;
        // Key by key: `check_items` asks each one.
        caller.need(Action::Write, &Scope::at(project, env, &path).by_key())?;
        names::message(b.message.as_deref().unwrap_or_default())?;
        let items = items(&path, &b.ops, caller)?;
        self.check_items(project, env, &items, caller)?;
        self.check_shared_certs(project, env, &items, b.confirm.as_deref())?;
        let expect = expectations(&b.ops)?;
        self.check_types(project, &items)?;
        Ok((items, expect))
    }

    /// [`Self::batch`]'s checks, applying nothing: what the write would refuse (rights, names,
    /// references, shared certificates, types, `if_version`s, a protected environment or a folder
    /// policy that needs a change request), for a caller about to do something it can't take back
    /// before writing (roll search rotates a cluster's password, then stores it). The write checks
    /// it all again. Each op's slot as it is now, in order: its version (0: none), what its
    /// `if_version` would be, and whether it's linked (a value written onto a live or dynamic link
    /// isn't stored, and a managed link's next rotation replaces it).
    pub fn check_batch(&self, project: &str, env: &str, b: &Batch, caller: &Caller) -> Result<Vec<SlotNow>> {
        let (items, expect) = self.batch_checks(project, env, b, caller)?;
        // The project's secrets as the write would find them: made (its key and default
        // environments) the first time anything needs them, as every read and write does.
        self.project(project)?;
        // The write's own checks inside its transaction (it runs them again).
        self.db.read(|c| {
            let e = envs::by_slug(c, project, env)?;
            check_versions(c, &e.id, &items, &expect)?;
            let own = own_alone(&items, caller);
            if e.needs_request() && !own {
                return Err(Error::Conflict("approval_required", format!("{} is protected: open a change request", e.slug)));
            }
            let paths: Vec<&str> = items.iter().flat_map(Item::paths).collect();
            if !own && let Some(p) = crate::folder_policy::covering(c, &e.id, &paths)?.first() {
                return Err(Error::Conflict("approval_required", format!("changes to {} in {} need approval: open a change request", p.path, e.slug)));
            }
            let now_at = currents(c, &e.id, items.iter())?;
            for i in &items {
                // `apply`'s own refusals: sensitive is for good, and opt-ins are an admin's.
                if let ItemAction::Set { tags: Some(new), .. } = &i.action {
                    tag_change(&Scope::at(project, env, &i.path).key(&i.key), &i.key, now_at.get(&i.slot()).map(|c| c.tags.as_slice()), new, caller, None)?;
                }
            }
            Ok(items.iter().map(|i| now_at.get(&i.slot()).map_or(SlotNow { version: 0, linked: false }, |c| SlotNow { version: c.version, linked: c.link.is_some() })).collect())
        })
    }

    /// Every key and environment linked to one public certificate gets the same certificate and
    /// private key. Linking one into an environment that isn't protected while a protected one has
    /// it (with its private key), or into a protected one while one that isn't holds its key,
    /// shares the protected environment's key: only with `confirm` naming it (a 409
    /// `confirm_required` otherwise). Health lists what's shared already (`exposed`).
    fn check_shared_certs(&self, project: &str, env: &str, items: &[Item], confirm: Option<&str>) -> Result<()> {
        let mut linking: BTreeMap<&str, bool> = BTreeMap::new();
        for i in items {
            if let ItemAction::Set { link: Some(Some(l)), .. } = &i.action
                && l.kind == crate::public_certs::KIND
            {
                *linking.entry(l.r#ref.as_str()).or_default() |= l.field == "private_key";
            }
        }
        if linking.is_empty() {
            return Ok(());
        }
        let (here, others) = self.db.read(|c| {
            let here = envs::by_slug(c, project, env)?;
            let others: Vec<(String, String, i64)> = c.query(
                "SELECT s.link, e.slug, e.protected FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.owner = '' AND s.env_id <> ? AND s.link IS NOT NULL AND s.link LIKE ?",
                params![project, here.id, format!("%\"kind\":\"{}\"%", crate::public_certs::KIND)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            Ok::<_, Error>((here, others))
        })?;
        for (r, private) in linking {
            if confirm.is_some_and(|c| c.split(',').any(|x| x.trim() == r)) {
                continue;
            }
            let mut shared: BTreeSet<&str> = BTreeSet::new();
            for (link, slug, protected) in &others {
                let Ok(l) = serde_json::from_str::<Link>(link) else { continue };
                if l.r#ref != r {
                    continue;
                }
                let exposes = if here.protected { *protected == 0 && l.field == "private_key" } else { private && *protected != 0 };
                if exposes {
                    shared.insert(slug.as_str());
                }
            }
            if shared.is_empty() {
                continue;
            }
            let name = self.provider_for(crate::public_certs::KIND, r).ok().and_then(|p| p.name(r)).unwrap_or_else(|| r.to_string());
            let list = shared.into_iter().collect::<Vec<_>>().join(", ");
            let why = if here.protected {
                format!("public certificate {name}'s private key is also linked into {list}, which isn't protected: linking it into {env} makes {env}'s key readable there")
            } else {
                format!("public certificate {name} is linked into {list}, which is protected: its private key in {env} makes {list}'s key readable here")
            };
            return Err(Error::Conflict("confirm_required", format!("{why} (every key linked to one public certificate gets the same key). Give {env} a public certificate of its own, or a person confirms linking it anyway (confirm: \"{r}\")")));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_secret(&self, project: &str, env: &str, path: &str, key: &str, op: Op, message: Option<String>, caller: &Caller) -> Result<Written> {
        self.set_secret_confirmed(project, env, path, key, op, message, None, caller)
    }

    /// [`Self::set_secret`], with a batch's `confirm`.
    #[allow(clippy::too_many_arguments)]
    pub fn set_secret_confirmed(&self, project: &str, env: &str, path: &str, key: &str, op: Op, message: Option<String>, confirm: Option<String>, caller: &Caller) -> Result<Written> {
        let path = names::path(path)?;
        let a = self.batch(project, env, Batch { path: Some(path.clone()), message, ops: vec![op], if_seq: None, confirm }, caller)?;
        let kind = a.items.first().map(|d| d.kind).unwrap_or_default();
        let secret = self.secret(project, env, &path, key, Some(kind), caller).ok();
        Ok(Written { change: a.change, secret, warnings: a.warnings })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn delete_secret(&self, project: &str, env: &str, path: &str, key: &str, kind: Option<SecretType>, if_version: Option<i64>, retire_now: bool, caller: &Caller) -> Result<Written> {
        let path = names::path(path)?;
        caller.need(Action::Delete, &Scope::at(project, env, &path).key(key))?;
        let op = [Op::Delete { key: key.into(), kind, path: None, if_version, retire_now }];
        let items = items(&path, &op, caller)?;
        let expect = expectations(&op)?;
        let a = self.commit_with(project, env, items, &expect, Via::Write, &format!("deleted {key}"), None, false, caller)?;
        Ok(Written { change: a.change, secret: None, warnings: vec![] })
    }

    /// Bring the environment back to its state after change `to` (or at time `at`), as one new
    /// change.
    pub fn rollback(&self, project: &str, slug: &str, r: Rollback, caller: &Caller) -> Result<Applied> {
        caller.need(Action::Write, &Scope::env(project, slug))?;
        // It hands no value out: it writes old ones back, each asked of roll's guardrails below.
        caller.need(Action::Reveal, &Scope::env(project, slug).takes(Takes::Nothing))?;
        let reason = match (r.bypass, &r.reason) {
            (true, why) => {
                caller.need(Action::Admin, &Scope::env(project, slug))?;
                // As applying a change request without approval: it decides for the approvers.
                if !self.standing_allows(caller, Action::Admin, &Scope::env(project, slug))? {
                    return Err(Error::Forbidden("rolling back without approval takes an admin's own role here: a time-boxed elevation does the work, never decides for others".into()));
                }
                self.needs_session(caller, project, slug, "rolling back without approval")?;
                self.on_bypass_list(project, slug, caller)?;
                Some(names::bypass_reason(why.as_deref())?)
            }
            (false, Some(_)) => return Err(Error::BadRequest("reason goes with bypass".into())),
            (false, None) => None,
        };
        let dek = self.project(project)?;
        let mut purged: Vec<String> = vec![];
        let mut tagged: Vec<String> = vec![];
        let (target, items, tags_now) = self.db.read(|c| {
            purged.clear();
            tagged.clear();
            let env = envs::by_slug(c, project, slug)?;
            let target = match (r.to, r.at) {
                (Some(s), None) => s,
                (None, Some(at)) => c.query_row("SELECT COALESCE(MAX(seq), 0) FROM changes WHERE project_id = ? AND at <= ?", params![project, at], |r| r.get(0))?,
                _ => return Err(Error::BadRequest("rollback takes to (a change) or at (a time)".into())),
            };
            let state = state_at(c, &env.id, target)?;
            // (path, key, owner, fp, comment, tags, link, expires_at, version, id) of every key now.
            #[allow(clippy::type_complexity)]
            let now: Vec<(String, String, String, String, String, String, Option<String>, Option<i64>, i64, String)> = c.query(
                "SELECT path, key, owner, fp, comment, tags, link, expires_at, version, id FROM secrets WHERE env_id = ?",
                [&env.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
            )?;
            let mut items = vec![];
            // The shared keys and the caller's own personal values, nobody else's: a personal
            // value is its person's, so another's rollback neither removes an override they set
            // since nor brings back one they deleted (and its answer never names their keys).
            // They roll their own back with their own rollback. One nobody owns
            // (`access::unowned`) is left as it is too: no caller is its person.
            let theirs = |owner: &str| !owner.is_empty() && Some(owner) != caller.owner();
            for v in state.iter().filter(|v| !theirs(&v.owner)) {
                // A value from before its key was sensitive comes back sensitive.
                let then: Vec<String> = from_json(&v.tags);
                let tags = if v.closed { names::with_sensitive(&then) } else { then.clone() };
                let tags_json = json(&tags);
                let link: Option<Link> = v.link.as_deref().and_then(|l| serde_json::from_str(l).ok());
                // A managed link keeps the credential it has now and that one's end, so another one
                // since is no difference.
                let managed = link.as_ref().is_some_and(|l| l.mode == Mode::Managed);
                // A sensitive value is the same while it's the same version of the same secret. Another
                // secret moved over it can have its version, never its id.
                let open = |now: &str| !names::sensitive(&tags) && !names::sensitive(&from_json::<Vec<String>>(now));
                let alike = |fp: &str, id: &str, version: i64, now: &str| fp == v.fp && ((id, version) == (v.secret_id.as_str(), v.version) || open(now));
                let same = now.iter().any(|n| {
                    (&n.0, &n.1, &n.2) == (&v.path, &v.key, &v.owner) && (managed || alike(&n.3, &n.9, n.8, &n.5) && n.7 == v.expires_at) && n.4 == v.comment && n.5 == tags_json && n.6 == v.link
                });
                if same {
                    continue;
                }
                // A purged value can't come back: the key stays as it is, and the answer says so.
                if v.purged && v.value.is_none() {
                    purged.push(v.key.clone());
                    continue;
                }
                if tags != then {
                    tagged.push(v.key.clone());
                }
                // A managed credential isn't rolled back: the old one was retired (and revoked)
                // when it rotated. The link comes back; the current credential stays, or a new one
                // is issued.
                let value = match (&v.value, &link) {
                    (_, Some(l)) if l.mode == Mode::Managed => None,
                    (Some(ct), _) => Some(dek.open(&value_aad(project, &v.secret_id, v.version), ct)?),
                    (None, _) => None,
                };
                // Its link or value is still what it was then: only its note, tags or end go back.
                // That's a write, where bringing a link back is linking.
                let there = now.iter().find(|n| n.0 == v.path && n.1 == v.key && n.2 == v.owner).filter(|n| n.6 == v.link);
                let (value, link) = match (link.is_some(), there) {
                    (true, Some(_)) => (None, None),
                    (false, Some(n)) if alike(&n.3, &n.9, n.8, &n.5) => (None, None),
                    _ => (value, Some(link)),
                };
                items.push(Item {
                    path: v.path.clone(),
                    key: v.key.clone(),
                    owner: v.owner.clone(),
                    action: ItemAction::Set { value, comment: Some(v.comment.clone()), tags: Some(tags), link, link_state: None, expires_at: (!managed).then_some(v.expires_at) },
                });
            }
            for n in now.iter().filter(|n| !theirs(&n.2)) {
                if !state.iter().any(|v| v.path == n.0 && v.key == n.1 && v.owner == n.2) {
                    items.push(Item { path: n.0.clone(), key: n.1.clone(), owner: n.2.clone(), action: ItemAction::Delete { retire_now: false } });
                }
            }
            let tags_now: TagsNow = now.iter().filter(|n| n.2.is_empty()).map(|n| ((n.0.clone(), n.1.clone()), from_json(&n.5))).collect();
            Ok((target, items, tags_now))
        })?;
        caller.kept_items(project, slug, &items)?;
        self.check_back(project, slug, target, &items, &tags_now, caller)?;
        let message = r.message.unwrap_or_else(|| format!("rolled back to #{target}"));
        names::message(&message)?;
        let left: Vec<String> = purged.iter().map(|k| format!("{k}'s value at #{target} was purged: it stays as it is now")).collect();
        // Nothing differs: nothing to write, to approve or to log.
        if items.is_empty() {
            return Ok(Applied { change: None, items: vec![], warnings: left, request: None, pending: None });
        }
        // A bypass that skips a gate is audited in the change's own transaction (as applying a
        // request without approval is): both or neither.
        let paths: Vec<String> = items.iter().flat_map(Item::paths).map(String::from).collect();
        let bypassed = |c: &Conn<'_>, env: &EnvRow, _: &Change, now: i64| -> Result<()> {
            let Some(why) = &reason else { return Ok(()) };
            let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            if env.needs_request() || !crate::folder_policy::covering(c, &env.id, &paths)?.is_empty() {
                audit::record(c, self.keys()?, project, caller, "approval.bypass", Some(slug), None, &[], &format!("rolled back to #{target} without approval: {why}"), now)?;
            }
            Ok(())
        };
        let mut res = self.commit_then(project, slug, items, &[], Via::Rollback, &message, None, r.bypass, caller, &bypassed)?;
        res.warnings.extend(left);
        res.warnings.extend(tagged.iter().map(|k| format!("{k} was made sensitive after #{target}: it stays sensitive")));
        Ok(res)
    }

    /// A rollback does nothing its caller may not do by hand: each item is asked as its own write
    /// would be, all of them before anything is written, and one refused refuses the whole. The
    /// refusal names each key they may see with what it takes, and counts the rest. Their own
    /// personal values are theirs to take back.
    fn check_back(&self, project: &str, env: &str, target: i64, items: &[Item], tags_now: &TagsNow, caller: &Caller) -> Result<()> {
        const NAMED: usize = 20;
        let (mut named, mut rest) = (vec![], 0);
        for i in items.iter().filter(|i| i.owner.is_empty()) {
            let at = Scope::at(project, env, &i.path).key(&i.key);
            let asked = self.check_item(project, env, i, caller).and_then(|()| match &i.action {
                ItemAction::Set { tags: Some(new), .. } => tag_change(&at, &i.key, tags_now.get(&(i.path.clone(), i.key.clone())).map(Vec::as_slice), new, caller, None).map(drop),
                _ => Ok(()),
            });
            match asked {
                Ok(()) => continue,
                Err(Error::Forbidden(_)) => {}
                Err(e) => return Err(e),
            }
            if named.len() == NAMED || !caller.allows(Action::Read, &at) {
                rest += 1;
                continue;
            }
            let takes = match &i.action {
                ItemAction::Delete { .. } => "delete",
                _ if !caller.allows(Action::Write, &at) => "write",
                ItemAction::Set { link: Some(Some(_)), .. } if !caller.allows(Action::Admin, &at) => "admin, to link it again",
                ItemAction::Set { value: Some(v), .. } if !crate::refs::refs(v.expose()).is_empty() => "reveal, on what its value references",
                _ => "admin, for its tags",
            };
            named.push(if i.path == "/" { format!("{} ({takes})", i.key) } else { format!("{}/{} ({takes})", i.path, i.key) });
        }
        let what = match (named.is_empty(), rest) {
            (true, 0) => return Ok(()),
            (true, n) => format!("{} an admin has to do", plural(n, "key")),
            (false, 0) => named.join(", "),
            (false, n) => format!("{} and {n} more an admin has to do", named.join(", ")),
        };
        Err(Error::Forbidden(format!("going back to #{target} takes more than you may do in {env}: {what}. Nothing was changed")))
    }

    /// Copy keys from environment `from` into `to` (values, comments, tags, links) as one
    /// change; a managed link gets its own credential in `to`.
    pub fn promote(&self, project: &str, to: &str, from: &str, p: Promote, caller: &Caller) -> Result<Applied> {
        let path = names::path(p.path.as_deref().unwrap_or("/"))?;
        let gated = self.no_gated_copy(project, from, to, caller)?;
        let source = Self::promoted(project, from, &path, p.keys.as_deref(), caller)?;
        match gated {
            true => caller.need_ungated(Action::Reveal, &source)?,
            false => caller.need(Action::Reveal, &source)?,
        }
        caller.need(Action::Write, &Scope::at(project, to, &path))?;
        if from == to {
            return Err(Error::BadRequest("promote copies between two environments".into()));
        }
        let Promotion { items, stamps, versions, sources, copies, copied, guarded } = self.promotion(project, from, to, &path, p.keys.as_deref(), p.expect.is_some(), caller)?;
        if let Some(expect) = &p.expect
            && *expect != stamps
        {
            let moved: Vec<&str> = expect.keys().chain(stamps.keys()).filter(|k| expect.get(*k) != stamps.get(*k)).map(String::as_str).collect::<BTreeSet<_>>().into_iter().collect();
            return Err(Error::Conflict("stale", format!("{from} or {to} changed since the plan was made ({}): review the promotion again", moved.join(", "))));
        }
        // A planned promotion checks the target again in the write that applies it.
        let versions = if p.expect.is_some() { versions } else { Vec::new() };
        self.check_items(project, to, &items, caller)?;
        // Out of an environment whose reveals wait on approval, a copy stays where it lands: a
        // lasting approval for exactly this one in each environment its values live in. All are
        // asked here, and used in the write that makes the copy (or opens its change request):
        // that and every approval happen together or not at all, so a race or a stale plan spends
        // none.
        let lasting = self.promote_approvals(project, from, to, &path, p.keys.as_deref(), gated, &sources, caller)?;
        for (env, l) in &lasting {
            caller.need_lasting_unspent(&Scope::env(project, env).takes(Takes::Nothing), PROMOTE_GATED, l.clone())?;
        }
        // And whoever reads `to` may read the values there afterwards, so the copy is a read of them
        // in `from` too, recorded there with it: never a way to take them that the record misses.
        // Where nothing changes, or a request that already waits is the answer, nothing is copied.
        let (keys, rows): (Vec<String>, Vec<(String, String)>) = copied.into_iter().map(|(key, id)| (key, (id, project.to_string()))).unzip();
        let took = std::cell::Cell::new(false);
        let taken = |c: &Conn<'_>, copies: bool, now: i64| -> Result<()> {
            if let Some(g) = caller.reveal_gate() {
                for (env, l) in &lasting {
                    g.lasting_in(c, caller, project, &crate::reveal_requests::Lasting { environment: env.clone(), ..l.clone() }, now)?.not_kept();
                }
            }
            if copies && !keys.is_empty() {
                audit::record(c, self.keys()?, project, caller, "secrets.export", Some(from), Some(&path), &keys, &format!("copied {} to {to}", plural(keys.len(), "value")), now)?;
            }
            took.set(copies);
            Ok(())
        };
        let read = || if took.get() { self.note_read(project, &rows, caller) };
        let message = p.message.unwrap_or_else(|| format!("promoted {} from {from}", plural(items.len(), "key")));
        names::message(&message)?;
        // Into a protected environment, or a folder with a change policy, a promotion is a change
        // request with the values in it.
        if guarded {
            if items.is_empty() {
                return Ok(Applied { change: None, items: vec![], warnings: vec![], request: None, pending: None });
            }
            let now = self.db.now_ms()?;
            let request = self.open_request_hooked(project, to, &path, message, items, &versions, None, &copies, caller, &|c, _| taken(c, true, now))?;
            read();
            return Ok(Applied { change: None, items: vec![], warnings: vec![], request: Some(request), pending: None });
        }
        let applied = self.commit_then(project, to, items, &versions, Via::Promote, &message, None, false, caller, &|c, _, change, now| taken(c, change.keys > 0, now))?;
        read();
        Ok(applied)
    }

    /// A person whose reveals wait in `from` (docs/secrets.md, "Approved reveals") never copies its
    /// values into `to` where they wouldn't: there they'd read them alone, as often as they liked.
    /// Into another environment that asks, the copy outlives any one look (it's there under other
    /// approvers, and stays if `to` stops asking), so it's lasting access: an approval for exactly
    /// that promote ([`promote_lasting`]), used once. The deployment's operator token, which waits
    /// on no one, still may. `true`: the caller's reveals wait in `from`. Asked of the promote's
    /// source, and of every environment a value it copies lives in ([`Secrets::promote_approvals`]).
    fn no_gated_copy(&self, project: &str, from: &str, to: &str, caller: &Caller) -> Result<bool> {
        let Some(g) = caller.reveal_gate() else { return Ok(false) };
        if !g.asks(project, from)? {
            return Ok(false);
        }
        if !g.asks(project, to)? {
            return Err(Error::Forbidden(format!("{from} asks another person to approve each reveal you make there, and {to} doesn't: promoting {from}'s values into {to} would let you read them there without one. Promote into an environment that asks too, or have the deployment's operator do it")));
        }
        Ok(true)
    }

    /// What a promote reads of `from:path`, as roll's guardrails are asked of it: each key it lists, or
    /// else all of the folder.
    fn promoted<'a>(project: &'a str, from: &'a str, path: &'a str, keys: Option<&[String]>, caller: &Caller) -> Result<Scope<'a>> {
        let folder = Scope::at(project, from, path);
        let Some(keys) = keys else { return Ok(folder) };
        keys.iter().try_for_each(|k| caller.kept(Action::Reveal, &Scope::at(project, from, path).key(k)))?;
        Ok(folder.takes(Takes::Nothing))
    }

    /// What [`Self::promote`] would do, checked as it is, writing nothing: each key it would add or
    /// change with its fingerprints, and why a key is probably meant to differ.
    pub fn promote_plan(&self, project: &str, to: &str, from: &str, p: &Promote, caller: &Caller) -> Result<PromotePlan> {
        let path = names::path(p.path.as_deref().unwrap_or("/"))?;
        // Fingerprints only: an approval is asked (the promote itself uses it), never used.
        let gated = self.no_gated_copy(project, from, to, caller)?;
        let source = Self::promoted(project, from, &path, p.keys.as_deref(), caller)?;
        match gated {
            true => caller.need_ungated(Action::Reveal, &source)?,
            false => caller.need_unspent(Action::Reveal, &source)?,
        }
        caller.need(Action::Write, &Scope::at(project, to, &path))?;
        if from == to {
            return Err(Error::BadRequest("promote copies between two environments".into()));
        }
        let Promotion { items, stamps, sources, guarded, .. } = self.promotion(project, from, to, &path, p.keys.as_deref(), true, caller)?;
        for (env, l) in self.promote_approvals(project, from, to, &path, p.keys.as_deref(), gated, &sources, caller)? {
            caller.need_lasting_unspent(&Scope::env(project, &env).takes(Takes::Nothing), PROMOTE_GATED, l)?;
        }
        let dek = self.project(project)?;
        let target = self.view(project, to, &path, caller, true, Action::Read)?;
        let to_link = |key: &str| target.iter().find(|t| t.row.owner.is_empty() && t.row.key == key).and_then(|t| t.row.link.clone());
        let diff = self.db.read(|c| crate::requests::plan(c, &dek, &envs::by_slug(c, project, to)?, &items, guarded, caller))?;
        let rows = diff
            .into_iter()
            .map(|d| {
                let from_link = items.iter().find(|i| i.key == d.key).and_then(|i| match &i.action {
                    ItemAction::Set { link: Some(l), .. } => l.clone(),
                    _ => None,
                });
                let per_environment = per_environment(&d.key, d.what.iter().any(|w| w == "added"), from_link.as_ref(), to_link(&d.key).as_ref(), from, to);
                let source_stamp = stamps.get(&d.key).cloned().unwrap_or_default();
                PromoteRow { item: d.seen_by(caller, project, to, false), per_environment, source_stamp }
            })
            .collect();
        Ok(PromotePlan { from: from.into(), to: to.into(), path, request: guarded, rows })
    }

    /// The lasting approvals a promote needs (docs/secrets.md, "Approved reveals", "Copies out of
    /// it"), each with the environment it's asked in: `from`'s own when the caller's reveals wait
    /// there (`gated`), and one in each other environment a value it copies lives in (an import's,
    /// the base's) that asks, as if the promote were out of it: refused outright into a `to` that
    /// doesn't ask ([`Secrets::no_gated_copy`]), else an approval for exactly those values' folders
    /// and keys. A look approval never pays for a copy, wherever the value lives.
    #[allow(clippy::too_many_arguments)]
    fn promote_approvals(&self, project: &str, from: &str, to: &str, path: &str, keys: Option<&[String]>, gated: bool, sources: &Sources, caller: &Caller) -> Result<Vec<(String, crate::reveal_requests::Lasting)>> {
        let mut out = Vec::new();
        if gated {
            out.push((from.to_string(), promote_lasting(from, from, to, [path.to_string()], keys.map(<[String]>::to_vec))));
        }
        for (env, (paths, theirs)) in sources.iter().filter(|(env, _)| *env != from) {
            if self.no_gated_copy(project, env, to, caller)? {
                out.push((env.clone(), promote_lasting(from, env, to, paths.iter().cloned(), keys.map(|_| theirs.iter().cloned().collect()))));
            }
        }
        Ok(out)
    }

    /// The items that make `to` match `from` for `keys` (default: every key that differs; in
    /// what's `planned`, which is a dry run or the promote of what one showed, also a sensitive one
    /// and any the caller can't see). Where a promote opens a request, others read its list of keys,
    /// so there it's every key but what an applied promote brought and nothing changed since,
    /// named or not, whoever asks: told from versions, never from a value. With each one's source stamp
    /// ([`PromoteRow::source_stamp`]): a digest of the row's id and version (a new value is a new
    /// version), comment, tags, link and expiry, never of a value or a fingerprint.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn promotion(&self, project: &str, from: &str, to: &str, path: &str, keys: Option<&[String]>, planned: bool, caller: &Caller) -> Result<Promotion> {
        let dek = self.project(project)?;
        // As the caller: what shows through the source's imports and base is only what it may read.
        let source = self.view(project, from, path, caller, true, Action::Reveal)?;
        let target = self.view(project, to, path, caller, true, Action::Read)?;
        let to_env = self.db.read(|c| envs::by_slug(c, project, to))?;
        if to_env.kind == envs::Kind::Ephemeral {
            return Err(Error::BadRequest("an ephemeral environment isn't a promotion target".into()));
        }
        let (guarded, brought) = self.db.read(|c| {
            let guarded = to_env.needs_request() || !crate::folder_policy::covering(c, &to_env.id, &[path])?.is_empty();
            Ok::<_, Error>((guarded, if guarded { crate::requests::brought(c, &to_env.id, path)? } else { BTreeSet::new() }))
        })?;
        let planned = planned || guarded;
        let mut items = vec![];
        let mut stamps = BTreeMap::new();
        let mut versions = Vec::new();
        let mut sources = Sources::new();
        let mut copies = BTreeMap::new();
        let mut copied = vec![];
        let mut done = BTreeSet::new();
        let shared: std::collections::HashMap<&str, &crate::read::Entry> = target.iter().filter(|t| t.row.owner.is_empty()).map(|t| (t.row.key.as_str(), t)).collect();
        let wanted: Option<BTreeSet<&str>> = keys.map(|k| k.iter().map(String::as_str).collect());
        // What a guardrail keeps of what shows through there: refused when it's asked for by name,
        // else the answer says it goes on without it.
        if caller.grants.guarded().is_some() {
            for e in self.view(project, from, path, caller, true, Action::Read)?.iter().filter(|e| e.row.project_id == project && !source.iter().any(|s| s.row.id == e.row.id)) {
                let at = Scope::at(project, &e.env, &e.row.path).key(&e.row.key);
                match &wanted {
                    None => caller.goes_without(Action::Reveal, &at),
                    Some(w) if w.contains(e.row.key.as_str()) => caller.kept(Action::Reveal, &at)?,
                    Some(_) => {}
                }
            }
        }
        // A folder another project shares isn't this project's to copy: the target imports it too, or not.
        for e in source.iter().filter(|e| e.row.owner.is_empty() && e.row.project_id == project) {
            if wanted.as_ref().is_some_and(|w| !w.contains(e.row.key.as_str())) {
                continue;
            }
            let t = shared.get(e.row.key.as_str()).copied();
            // The target's own key keeps its opt-ins and `sensitive` (`names::carried_tags`); one
            // it inherits or imports gets a row of its own, without the source's opt-ins.
            let own = t.filter(|t| t.source == crate::read::Source::Own).map_or(&[][..], |t| t.row.tags.as_slice());
            let tags = names::carried_tags(&e.row.tags, own);
            let copy = format!("{}@{}", e.row.id, e.row.version);
            let there = brought.contains(&(e.row.key.clone(), copy.clone()));
            let same = |t: &crate::read::Entry| {
                // A managed link's value isn't copied: the target is issued its own.
                let sends = e.row.value.is_some() && e.row.link.as_ref().is_none_or(|l| l.mode != Mode::Managed);
                let sensitive = !caller.runtime && (names::sensitive(&t.row.tags) || names::sensitive(&tags));
                let unseen = sends && planned && (guarded || sensitive || !caller.sees_key(project, &t.env, &t.row.path, &t.row.key, false));
                if unseen { there } else { t.row.fp == e.row.fp }
            };
            if (keys.is_none() || there) && t.is_some_and(|t| same(t) && t.row.comment == e.row.comment && t.row.tags == tags && t.row.expires_at == e.row.expires_at) {
                done.insert(e.row.key.clone());
                continue;
            }
            let link = e.row.link.clone();
            copies.insert(e.row.key.clone(), copy);
            let (paths, theirs) = sources.entry(e.env.clone()).or_default();
            paths.insert(e.row.path.clone());
            theirs.insert(e.row.key.clone());
            // The target's own row too: a plan approved over one target value never overwrites a newer one.
            let target_own = t.filter(|t| t.source == crate::read::Source::Own).map(|t| (t.row.id.clone(), t.row.version));
            versions.push((items.len(), target_own.as_ref().map_or(0, |(_, v)| *v)));
            stamps.insert(e.row.key.clone(), stamp(&serde_json::json!([e.row.id, e.row.version, e.row.comment, tags, link, e.row.expires_at, target_own])));
            let managed = link.as_ref().is_some_and(|l| l.mode == Mode::Managed);
            let value = match &e.row.value {
                Some(ct) if !managed => Some(dek.open(&value_aad(project, &e.row.id, e.row.version), ct)?),
                _ => None,
            };
            if !managed {
                copied.push((e.row.key.clone(), e.row.id.clone()));
            }
            items.push(Item {
                path: path.to_string(),
                key: e.row.key.clone(),
                owner: String::new(),
                action: ItemAction::Set { value, comment: Some(e.row.comment.clone()), tags: Some(tags), link: Some(link), link_state: None, expires_at: Some(e.row.expires_at) },
            });
        }
        if let Some(keys) = keys
            && let Some(k) = keys.iter().find(|k| !done.contains(*k) && !items.iter().any(|i| &i.key == *k))
        {
            return Err(Error::NotFound(format!("no secret {k} in {from}:{path}")));
        }
        // What a plan leaves out (a managed link on both sides) isn't stamped either: sending back
        // every stamp it showed is the plan.
        if planned && keys.is_none() {
            let shown: BTreeSet<String> = self.db.read(|c| crate::requests::plan(c, &dek, &to_env, &items, guarded, caller))?.into_iter().map(|d| d.key).collect();
            stamps.retain(|k, _| shown.contains(k));
            copies.retain(|k, _| shown.contains(k));
            copied.retain(|(k, _)| shown.contains(k));
            let (kept, there): (Vec<Item>, Vec<i64>) = items.into_iter().zip(versions).filter(|(i, _)| shown.contains(&i.key)).map(|(i, (_, v))| (i, v)).unzip();
            (items, versions) = (kept, there.into_iter().enumerate().collect());
        }
        Ok(Promotion { items, stamps, versions, sources, copies, copied, guarded })
    }

    pub fn changes(&self, project: &str, slug: &str, before: Option<i64>, limit: Option<i64>, caller: &Caller) -> Result<Vec<Change>> {
        caller.need(Action::Read, &Scope::env(project, slug))?;
        self.project(project)?;
        let limit = limit.unwrap_or(50).clamp(1, 500);
        self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            // With each change, how many of its keys are someone else's personal values.
            let rows = c.query(
                &format!(
                    "SELECT {CHANGE_COLUMNS}, (SELECT COUNT(*) FROM versions v WHERE v.env_id = c.env_id AND v.seq = c.seq AND v.owner <> '' AND v.owner <> ?)
                     FROM changes c JOIN environments e ON e.id = c.env_id WHERE c.env_id = ? AND c.seq < ? ORDER BY c.seq DESC LIMIT ?"
                ),
                params![caller.owner().unwrap_or_default(), env.id, before.unwrap_or(i64::MAX), limit],
                |r| Ok((change_row(r)?, r.get::<_, i64>(8)?)),
            )?;
            // A caller limited to some folders sees only the changes in them.
            Ok(rows.into_iter().filter_map(|(ch, theirs)| without_theirs(ch, theirs)).filter(|ch| caller.allows(Action::Read, &Scope::at(project, slug, &ch.path))).collect())
        })
    }

    /// A change with what it did to each key; with `state`, every key as it was after it.
    pub fn change(&self, project: &str, slug: &str, seq: i64, with_state: bool, caller: &Caller) -> Result<serde_json::Value> {
        caller.need(Action::Read, &Scope::env(project, slug))?;
        self.project(project)?;
        self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let change = c
                .query_row(&format!("SELECT {CHANGE_COLUMNS} FROM changes c JOIN environments e ON e.id = c.env_id WHERE c.env_id = ? AND c.seq = ?"), params![env.id, seq], change_row)
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("no change #{seq} in {slug}")))?;
            // Each item with whether its key was sensitive then (this version or the one before) or
            // later on (`CLOSED`).
            let rows = c.query(
                &format!(
                    "SELECT v.key, v.path, v.owner, v.what, v.fp, p.fp, {CLOSED}, p.tags
                     FROM versions v LEFT JOIN versions p ON p.secret_id = v.secret_id AND p.version = v.version - 1
                     WHERE v.env_id = ? AND v.seq = ? ORDER BY v.path, v.key"
                ),
                params![env.id, seq],
                |r| {
                    let owner: String = r.get(2)?;
                    let what: String = r.get(3)?;
                    let item = ItemDiff {
                        key: r.get(0)?,
                        path: r.get(1)?,
                        kind: if owner.is_empty() { SecretType::Shared } else { SecretType::Personal },
                        what: what.split(',').map(Into::into).collect(),
                        to_fp: r.get(4)?,
                        from_fp: r.get(5)?,
                        owner: owner.clone(),
                    };
                    let was = |tags: Option<String>| tags.is_some_and(|t| names::sensitive(&from_json::<Vec<String>>(&t)));
                    Ok((owner, item, r.get::<_, i64>(6)? != 0 || was(r.get(7)?)))
                },
            )?;
            // A fingerprint only where the caller may reveal the key, as the folder's list shows
            // one (`Caller::sees`): a reader, or a writer, could otherwise test guesses against
            // values it can't read.
            let sensitive = sensitive_now(c, &env.id)?;
            let hidden = |path: &str, key: &str, was: bool| was || sensitive.contains(&(path.to_string(), key.to_string()));
            // A personal value's change is its owner's alone, as the value is: nobody else learns
            // its key or its fingerprints, and a change that was only that isn't there for them.
            let all = rows.len() as i64;
            let items: Vec<ItemDiff> = rows
                .into_iter()
                .filter(|(owner, ..)| owner.is_empty() || Some(owner.as_str()) == caller.owner())
                .map(|(_, i, was)| {
                    let sensitive = hidden(&i.path, &i.key, was);
                    i.seen_by(caller, project, slug, sensitive)
                })
                .collect();
            let change = without_theirs(change, all - items.len() as i64).ok_or_else(|| Error::NotFound(format!("no change #{seq} in {slug}")))?;
            let mut out = serde_json::to_value(&change).expect("JSON");
            let items: Vec<ItemDiff> = items.into_iter().filter(|i| caller.allows(Action::Read, &Scope::at(project, slug, &i.path))).collect();
            out["items"] = serde_json::to_value(&items).expect("JSON");
            if with_state {
                let state: Vec<Json> = state_at(c, &env.id, seq)?
                    .into_iter()
                    .filter(|v| v.owner.is_empty() && caller.allows(Action::Read, &Scope::at(project, slug, &v.path)))
                    .map(|v| {
                        let shown = caller.sees_key(project, slug, &v.path, &v.key, hidden(&v.path, &v.key, v.closed));
                        (if shown { v.fp.clone() } else { String::new() }, v)
                    })
                    .map(|(fp, v)| serde_json::json!({ "key": v.key, "path": v.path, "version": v.version, "fp": fp, "comment": v.comment, "tags": from_json::<Vec<String>>(&v.tags), "link": v.link.as_deref().and_then(|l| serde_json::from_str::<Json>(l).ok()), "at": v.at, "expires_at": v.expires_at }))
                    .collect();
                out["state"] = Json::Array(state);
            }
            Ok(out)
        })
    }
}

/// What `item` takes in its folder. Deleting takes `delete`, except one's own personal value: that
/// only gives its person everybody's again, so whoever may set one may take it back.
fn takes(item: &Item, caller: &Caller) -> Action {
    let own = !item.owner.is_empty() && Some(item.owner.as_str()) == caller.owner();
    if matches!(item.action, ItemAction::Delete { .. }) && !own { Action::Delete } else { Action::Write }
}

/// Whether `items` are all the caller's own personal values (and there are some): a write that
/// changes nothing anyone else reads, so no approval covers it. A protected environment and a
/// folder's change policy guard what the environment's readers and runtimes get, and a personal
/// value never reaches them. It couldn't be reviewed either: a change request shows its
/// reviewers what they approve, and a personal value's key is its person's alone
/// (`Secrets::open_request_hooked` refuses one). Someone else's personal value is never "own": a
/// rollback that rewrites other people's still needs its approval.
pub(crate) fn own_alone(items: &[Item], caller: &Caller) -> bool {
    !items.is_empty() && items.iter().all(|i| !i.owner.is_empty() && Some(i.owner.as_str()) == caller.owner())
}

/// `change` as someone sees it who isn't the owner of `theirs` of its keys (other people's
/// personal values): without them in its count, and not at all when it changed nothing else.
pub(crate) fn without_theirs(mut change: Change, theirs: i64) -> Option<Change> {
    change.keys -= theirs;
    (theirs == 0 || change.keys > 0).then_some(change)
}

pub(crate) struct StateRow {
    pub secret_id: String,
    pub version: i64,
    pub path: String,
    pub key: String,
    pub owner: String,
    pub value: Option<Vec<u8>>,
    pub fp: String,
    pub comment: String,
    pub tags: String,
    pub link: Option<String>,
    pub at: i64,
    pub purged: bool,
    pub expires_at: Option<i64>,
    /// [`CLOSED`]: no person or token reads its value.
    pub closed: bool,
}

/// Every key of an environment as it was after change `seq`, each in the folder it's in now (a move
/// takes a key's history along). Where a key was moved over another since, it's the one that was there.
pub(crate) fn state_at(c: &Conn<'_>, env_id: &str, seq: i64) -> Result<Vec<StateRow>> {
    let rows = c.query(
        &format!(
            "SELECT v.secret_id, v.version, v.op, v.path, v.key, v.owner, v.value, v.fp, v.comment, v.tags, v.link, v.at, v.purged_at IS NOT NULL, v.expires_at, {CLOSED} FROM versions v
             JOIN (SELECT secret_id, MAX(version) AS top FROM versions WHERE env_id = ? AND seq <= ? GROUP BY secret_id) t
               ON t.secret_id = v.secret_id AND v.version = t.top
             LEFT JOIN (SELECT DISTINCT secret_id FROM versions WHERE env_id = ? AND seq > ? AND what LIKE 'moved from %') m ON m.secret_id = v.secret_id
             WHERE v.env_id = ? ORDER BY v.path, v.key, v.owner, m.secret_id IS NOT NULL, v.seq DESC"
        ),
        params![env_id, seq, env_id, seq, env_id],
        |r| {
            let op: String = r.get(2)?;
            Ok((op, StateRow {
                secret_id: r.get(0)?,
                version: r.get(1)?,
                path: r.get(3)?,
                key: r.get(4)?,
                owner: r.get(5)?,
                value: r.get(6)?,
                fp: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                comment: r.get(8)?,
                tags: r.get(9)?,
                link: r.get(10)?,
                at: r.get(11)?,
                purged: r.get::<_, i64>(12)? != 0,
                expires_at: r.get(13)?,
                closed: r.get::<_, i64>(14)? != 0,
            }))
        },
    )?;
    let mut set: Vec<StateRow> = rows.into_iter().filter(|(op, _)| op == "set").map(|(_, r)| r).collect();
    set.dedup_by(|b, a| (&a.path, &a.key, &a.owner) == (&b.path, &b.key, &b.owner));
    Ok(set)
}

/// A managed credential's parts sealed into its link state.
/// An issued credential's link state: its parts sealed, its handle, when it was issued and when
/// the vendor ends it ([`Issued::expires_at`], which becomes the key's `expires_at`).
pub(crate) fn seal_parts(dek: &Dek, project: &str, issued: Issued, now: i64) -> Json {
    let id = names::new_id("crd", 16);
    let plain: BTreeMap<&str, &str> = issued.parts.iter().map(|(k, v)| (k.as_str(), v.expose())).collect();
    let plain = Value::new(serde_json::to_string(&plain).expect("JSON"));
    let sealed = STANDARD.encode(dek.seal(&format!("roll-secrets:credential:{project}:{id}"), &plain));
    let mut state = serde_json::json!({ "credential": id, "handle": issued.handle, "issued_at": now, "sealed": sealed });
    if let Some(t) = issued.expires_at {
        state["expires_at"] = t.into();
    }
    state
}

pub(crate) fn open_parts(dek: &Dek, project: &str, state: &Json) -> Result<BTreeMap<String, Value>> {
    let id = state.get("credential").and_then(Json::as_str).ok_or_else(|| Error::Internal("a credential without an id".into()))?;
    let sealed = state.get("sealed").and_then(Json::as_str).and_then(|s| STANDARD.decode(s).ok()).ok_or_else(|| Error::Internal("a credential without its parts".into()))?;
    let plain = dek.open(&format!("roll-secrets:credential:{project}:{id}"), &sealed)?;
    let parts: BTreeMap<String, String> = serde_json::from_str(plain.expose()).map_err(|_| Error::Internal("a credential's parts aren't JSON".into()))?;
    Ok(parts.into_iter().map(|(k, v)| (k, Value::new(v))).collect())
}

/// What a promote's lasting approval is asked for, in its refusal.
const PROMOTE_GATED: &str = "promoting values that wait on approval into another environment";

/// What a promotion writes ([`Secrets::promotion`]): its items, each key's stamp (its source row
/// and the target's own row, as they were read), the target's own version under each item (0:
/// none) for the write to check again, where the copied values live, the row each key is a copy of
/// (its id and version), and whether it's a change request there.
pub(crate) struct Promotion {
    pub items: Vec<Item>,
    pub stamps: BTreeMap<String, String>,
    pub versions: Vec<(usize, i64)>,
    pub sources: Sources,
    pub copies: BTreeMap<String, String>,
    /// The keys whose values it copies, each with its source's row: not a managed link's, which
    /// gets a credential of its own.
    pub copied: Vec<(String, String)>,
    pub guarded: bool,
}

/// Each environment a promotion's values live in (`from`, an import's, the base's): their folders
/// there and their keys.
pub(crate) type Sources = BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)>;

/// A promote out of `from` (into `to`) as lasting access to `env`, where the values it copies from
/// `paths` (their `keys`, or every key) live: `from` itself, or an environment `from` reads them
/// from. Made once, so its approval is used by that one copy.
fn promote_lasting(from: &str, env: &str, to: &str, paths: impl IntoIterator<Item = String>, keys: Option<Vec<String>>) -> crate::reveal_requests::Lasting {
    crate::reveal_requests::Lasting::new("promote", from, env, paths, keys, to)
}

pub(crate) fn plural(n: usize, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
}

/// A stored link's kind and ref (`link_refs`).
pub(crate) fn link_ref(link: &str) -> Option<(String, String)> {
    let l: serde_json::Value = serde_json::from_str(link).ok()?;
    Some((l.get("kind")?.as_str()?.to_string(), l.get("ref")?.as_str()?.to_string()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_certificate_dates_itself() {
        let cert = |y: i32| {
            let mut p = rcgen::CertificateParams::new(vec!["example.com".into()]).unwrap();
            p.not_after = rcgen::date_time_ymd(y, 3, 31);
            p.self_signed(&rcgen::KeyPair::generate().unwrap()).unwrap().pem()
        };
        // A chain: the earliest date counts. Text around it doesn't matter.
        let chain = format!("leaf and CA\n{}{}", cert(2031), cert(2029));
        assert_eq!(super::certificate_expiry(&chain), Some(1_869_609_600_000));
        assert_eq!(super::certificate_expiry("not a certificate"), None);
    }
}
