//! Syncs (docs/secrets.md, "Syncs"): one-way pushes of an environment's resolved values to a
//! platform outside roll, whenever they change. roll-secrets knows no platform: each kind is a
//! [`SyncTarget`] that rolld registers (`crates/rolld/src/syncs.rs`), as link providers are.
//!
//! Every node sweeps. A sync whose environment's digest moved is claimed with a compare-and-swap
//! on `running_until` before its target is called, so two nodes never push one sync at once. A
//! sync remembers a stamp per name it pushed (ids, versions, fingerprints: never a value), so a
//! push says what changed and what was removed.
//!
//! A certificate kind ([`SyncTarget::certificate`]: `aws-acm`, `azure-keyvault-cert`,
//! `cloudflare-cert`) pushes one managed `pki` key's certificate, private key and chain instead of
//! values, on issue and on every rotation, and keeps what the target calls it (`remote_id`: an ARN,
//! a certificate's id) so a renewal replaces the same one. Deleting the sync leaves it there (with
//! its private key, valid until the leaf ends) unless `remove=true` deletes it at the target first.

use crate::access::{Action, Caller, Everything, Scope, Takes};
use crate::read::Resolver;
use crate::{Error, Result, Secrets, Value, audit, envs, from_json, json, names};
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS syncs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    keys TEXT,
    prefix TEXT NOT NULL,
    secret BLOB,
    status TEXT NOT NULL,
    error TEXT,
    last_digest TEXT,
    state TEXT NOT NULL,
    last_synced_at INTEGER,
    running_until INTEGER NOT NULL,
    retry_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS syncs_project ON syncs (project_id, created_at);
";

/// How long a claimed push holds its sync before another node may take it over. A push renews
/// its hold every fifth of it while it runs ([`Secrets::push_sync`]), so only a node that stopped
/// is overtaken.
pub(crate) const HOLD_MS: i64 = 5 * 60_000;
/// How long the first failed push waits before it's tried again; each failure after it doubles
/// the wait, up to [`RETRY_MAX_MS`] (a target that asked for longer, `Retry-After`, gets that).
const RETRY_MS: i64 = 5 * 60_000;
const RETRY_MAX_MS: i64 = 6 * 3_600_000;
/// How long a sync may keep failing before it's paused, for an admin to resume once it's fixed.
const FAILING_PAUSE_MS: i64 = 24 * 3_600_000;
/// The error code of a credential its sync won't push with ([`Secrets::sync_credentials`]): the
/// sync pauses instead of retrying.
const CREDENTIAL_CHANGED: &str = "sync_credential";
/// What every reason roll pauses a sync for itself ends with (health's `sync_stopped`).
pub(crate) const ADMIN_RESUMES: &str = "an admin resumes it";
/// Syncs a project may have.
pub(crate) const PER_PROJECT: i64 = 50;
/// Pushes one sweep makes (the rest wait for the next one).
const PER_SWEEP: usize = 20;
/// How many syncs a sweep claims for checking at a time.
const CLAIM: usize = 25;
/// How long one sweep spends checking environments' digests before it stops.
const CHECK_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest target, as JSON.
const TARGET_MAX: usize = 4096;
/// The longest stored error.
const ERROR_MAX: usize = 500;

/// The project's resources on its canvas, as `(kind, ref)`.
pub type Resources = BTreeSet<(String, String)>;

/// A field of a kind's target, for the dashboard's form.
#[derive(Clone, Debug, Serialize)]
pub struct SyncField {
    pub name: &'static str,
    pub label: &'static str,
    pub required: bool,
    pub placeholder: &'static str,
}

/// One push to a target.
pub struct Push<'a> {
    pub sync: &'a str,
    pub project: &'a str,
    pub resources: &'a Resources,
    pub environment: &'a str,
    pub path: &'a str,
    pub digest: &'a str,
    /// Unix milliseconds.
    pub at: i64,
    /// Every synced name (prefix applied) and its resolved value; empty for kinds that take no
    /// values.
    pub values: &'a BTreeMap<String, Value>,
    /// Names whose value changed since the last push (every name on a forced push).
    pub changed: &'a [String],
    /// Names pushed before that are gone now: delete them at the target.
    pub removed: &'a [String],
    /// The sync's signing secret, for kinds that are [`SyncTarget::signed`].
    pub secret: Option<&'a Value>,
    /// The keys [`SyncTarget::credentials`] named and their resolved values (by roll's key).
    pub credentials: &'a BTreeMap<String, Value>,
    /// A session of the project's AWS role [`SyncTarget::aws_role`] named, for this push only.
    pub aws: Option<&'a crate::aws::Session>,
    /// An access token from the cloud [`SyncTarget::federation`] named, for this push only.
    pub cloud_token: Option<&'a Value>,
    /// The names this sync made at the target, for kinds that touch only those.
    pub owned: &'a Owned,
    /// What a kind that marks its objects (`managed-by=roll-secrets`) writes beside that mark as
    /// [`SYNC_MARK`]: this sync's project and place ([`sync_mark`]), so two syncs never take each
    /// other's objects for their own ([`Push::claims`]).
    pub mark: &'a str,
}

/// The tag, label or metadata key a marking kind writes [`Push::mark`] under.
pub const SYNC_MARK: &str = "roll-sync";

/// A sync's [`Push::mark`]: 32 hex digits of its project and place ([`SyncTarget::place`], with
/// its kind, environment and folder), fit for a Kubernetes or Google label. A sync made again at
/// the same place, or one edited back to it, has the same mark, as it adopts the same tombstone.
pub fn sync_mark(project: &str, place: &str) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("roll-secrets:sync-mark\0{project}\0{place}"));
    h[..16].iter().map(|b| format!("{b:02x}")).collect()
}

impl Push<'_> {
    /// The changed names this sync didn't make: a kind looks each up at the target (or lists the
    /// target once) before writing it, and hands what it found to [`Push::writable`].
    pub fn unowned(&self) -> Vec<&String> {
        self.changed.iter().filter(|n| !self.owned.owns(n)).collect()
    }

    /// The changed names this push may write: the sync's own, and those the target doesn't have.
    /// `there`: the names of [`Push::unowned`] the target holds (a variable roll didn't make),
    /// each left alone and named under "not synced" ("a variable of that name exists in `what` and
    /// roll didn't make it"). Every kind that keeps no mark of its own follows this rule: roll
    /// never overwrites, narrows or deletes what it didn't make.
    pub fn writable(&self, there: &BTreeSet<String>, what: &str) -> Vec<&String> {
        let theirs = |n: &String| !self.owned.owns(n) && there.contains(n);
        for n in self.changed.iter().filter(|n| theirs(n)) {
            self.owned.refuse(n, format!("a variable of that name exists in {what} and roll didn't make it"));
        }
        self.changed.iter().filter(|n| !theirs(n)).collect()
    }

    /// The removed names this push may delete at the target: only those the sync made.
    pub fn deletable(&self) -> Vec<&String> {
        self.removed.iter().filter(|n| self.owned.owns(n)).collect()
    }

    /// Whether an object a marking kind found at the target is this sync's: `managed` (it carries
    /// `managed-by=roll-secrets`) and its [`SYNC_MARK`], if any. `Err`: why it isn't (never a
    /// value), for [`Owned::refuse`] or, for a kind that writes one object, its error. One with
    /// the old mark alone (made before [`SYNC_MARK`]) counts as the sync's that writes it, as
    /// before; a kind that rewrites its marks on each write gives it this sync's then.
    pub fn claims(&self, managed: bool, mark: Option<&str>) -> std::result::Result<(), String> {
        match mark {
            _ if !managed => Err("exists and roll didn't create it (no managed-by=roll-secrets mark): roll never writes to it".into()),
            Some(m) if m != self.mark => Err(format!("exists and another roll sync made it (its {SYNC_MARK} is another project's, environment's, folder's or target's): roll never writes to another sync's")),
            _ => Ok(()),
        }
    }
}

/// The names a sync made at its target: every kind writes and deletes only those (never a
/// variable or secret roll didn't create). Read before each push and kept whatever the push's
/// outcome, so a name made before a failure stays the sync's. A sync from before this record
/// counts the names it had pushed (its stamps); a sync made again adopts its deleted
/// predecessor's (`sync_tombstones`). It also keeps a kind's notes about its target (a GitHub org
/// secret's repository list, by digest), so a push repeats a call only when what it sends changed.
#[derive(Debug, Default)]
pub struct Owned {
    before: BTreeSet<String>,
    added: Mutex<BTreeSet<String>>,
    deleted: Mutex<BTreeSet<String>>,
    refused: Mutex<BTreeMap<String, String>>,
    notes_before: BTreeMap<String, String>,
    notes: Mutex<BTreeMap<String, String>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Owned {
    pub fn new(names: impl IntoIterator<Item = String>) -> Owned {
        Owned { before: names.into_iter().collect(), ..Owned::default() }
    }
    /// With the notes the last push kept.
    pub fn with_notes(mut self, notes: BTreeMap<String, String>) -> Owned {
        self.notes_before = notes;
        self
    }
    /// What the last push noted under `key` (never a value: a digest, an id).
    pub fn note(&self, key: &str) -> Option<String> {
        locked(&self.notes).get(key).cloned().or_else(|| self.notes_before.get(key).cloned())
    }
    /// Note `value` under `key` for the next push (kept whatever this push's outcome).
    pub fn set_note(&self, key: &str, value: impl Into<String>) {
        locked(&self.notes).insert(key.to_string(), value.into());
    }
    /// The notes with this push's; `None`: it noted nothing new.
    fn notes_now(&self) -> Option<BTreeMap<String, String>> {
        let new = locked(&self.notes);
        if new.iter().all(|(k, v)| self.notes_before.get(k) == Some(v)) {
            return None;
        }
        let mut all = self.notes_before.clone();
        all.extend(new.iter().map(|(k, v)| (k.clone(), v.clone())));
        Some(all)
    }
    /// Whether this sync made `name` at its target.
    pub fn owns(&self, name: &str) -> bool {
        !locked(&self.deleted).contains(name) && (self.before.contains(name) || locked(&self.added).contains(name))
    }
    /// This push made (or wrote) `name` at the target.
    pub fn made(&self, name: &str) {
        locked(&self.deleted).remove(name);
        locked(&self.added).insert(name.to_string());
    }
    /// This push deleted `name` at the target.
    pub fn deleted(&self, name: &str) {
        locked(&self.added).remove(name);
        locked(&self.deleted).insert(name.to_string());
    }
    /// The target has a `name` this sync didn't make: left alone, and named under "not synced"
    /// with `why` (never a value) until it's gone there.
    pub fn refuse(&self, name: &str, why: impl Into<String>) {
        locked(&self.refused).insert(name.to_string(), why.into());
    }
    /// The names this push left alone, and why.
    pub fn refused(&self) -> BTreeMap<String, String> {
        locked(&self.refused).clone()
    }
    /// `names` with this push's changes; `false`: it made none.
    fn apply(&self, names: &mut BTreeSet<String>) -> bool {
        let (added, deleted) = (locked(&self.added), locked(&self.deleted));
        names.extend(added.iter().cloned());
        names.retain(|n| !deleted.contains(n));
        !added.is_empty() || !deleted.is_empty()
    }
}

/// What a certificate kind pushes: a managed `pki` key's current credential, PEM. Its `Debug`
/// shows none of it.
pub struct Certificate {
    /// roll's key the sync names.
    pub key: String,
    pub certificate: Value,
    pub private_key: Value,
    /// The issuing CA's certificate and every one above it up to the root.
    pub chain: Value,
}

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Certificate").field("key", &self.key).finish_non_exhaustive()
    }
}

/// One kind of outside platform. Calls block (they run on the store's blocking threads). Errors
/// name keys and the target, never a value.
pub trait SyncTarget: Send + Sync {
    fn kind(&self) -> &str;
    fn label(&self) -> &str;
    fn fields(&self) -> &[SyncField];
    /// Whether pushes carry values (`false`: key names only, nothing is resolved).
    fn values(&self) -> bool {
        true
    }
    /// Whether the sync gets a signing secret, made at creation and shown once.
    fn signed(&self) -> bool {
        false
    }
    /// Keys of the sync's own environment and folder that the target needs as credentials (a
    /// platform's API token, named in the target): resolved at each push, never stored in the
    /// sync and never pushed themselves.
    fn credentials(&self, target: &Json) -> Vec<String> {
        let _ = target;
        vec![]
    }
    /// A kind a product's own route makes (`Secrets::create_product_sync`), never `POST …/syncs`:
    /// the product checked its side (roll search: who may change the cluster). It isn't offered
    /// in `GET …/syncs`, and `reveal` on the folder is enough to make, run or delete one, as
    /// reading the value and pasting it into the product would be (`admin` may delete one too:
    /// it doesn't include `reveal`, and stopping a sync sends nothing).
    fn internal(&self) -> bool {
        false
    }
    /// A target this kind can push to, for this project: on create and before every push.
    fn check(&self, project: &str, resources: &Resources, target: &Json) -> Result<()>;
    /// Why the platform won't take `name` (prefix applied), if it won't: a name it keeps for
    /// itself. Asked on create and preview for the names the sync would push then; `push` refuses
    /// one added later.
    fn refuses(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }
    /// `name` as the platform compares names: two names that fold to one are one variable there
    /// (GitHub's secrets ignore case), so a sync that would push both is refused (409).
    fn fold(&self, name: &str) -> String {
        name.to_string()
    }
    /// Where exactly this target writes, for a sync made again to adopt what its deleted
    /// predecessor made there (`sync_tombstones`): the target's fields but the keys that hold its
    /// credentials (`*_key`), URLs by host only. A kind whose fields say more than where (GitHub's
    /// `repos`) names the place itself.
    fn place(&self, target: &Json) -> String {
        default_place(target)
    }
    fn push(&self, target: &Json, push: &Push<'_>) -> Result<()>;
    /// A kind that pushes one managed `pki` key's certificate, private key and chain instead of
    /// values: its sync names that key alone in `keys`, and pushes go to
    /// [`SyncTarget::push_certificate`].
    fn certificate(&self) -> bool {
        false
    }
    /// The project AWS role (`…/aws-roles`, by name) whose STS session a push needs: roll assumes
    /// it for each push ([`Push::aws`]), so no long-lived AWS key is kept for the sync.
    fn aws_role(&self, target: &Json) -> Option<String> {
        let _ = target;
        None
    }
    /// The cloud a push signs in to with roll's issuer (workload identity federation for Google,
    /// a federated credential for Azure): roll signs a token whose subject is the sync's own
    /// ([`crate::issuer::sync_subject`]) and exchanges it for each push ([`Push::cloud_token`]), so
    /// no cloud key is kept for the sync.
    fn federation(&self, target: &Json) -> Option<crate::clouds::Account> {
        let _ = target;
        None
    }
    /// A target that signs in to a cloud with a key stored in roll ([`SyncTarget::credentials`])
    /// where it could sign in without one: what to use instead, for health (`stored_cloud_key`).
    fn stored_cloud_key(&self, target: &Json) -> Option<&'static str> {
        let _ = target;
        None
    }
    /// Push a certificate. `remote`: what the target called it after the last push (`None` the
    /// first time, or after it was deleted there). Answers what it's called now, kept for the next.
    /// Errors name the target and the platform's status, never the key or the certificate.
    fn push_certificate(&self, target: &Json, push: &Push<'_>, cert: &Certificate, remote: Option<&str>) -> Result<String> {
        let _ = (target, push, cert, remote);
        Err(Error::BadRequest(format!("{} syncs don't push certificates", self.kind())))
    }
    /// Delete what [`SyncTarget::push_certificate`] called `remote` at the target, for a sync
    /// deleted with `remove=true` (`push` carries credentials and the AWS session only). Already
    /// gone is done. A target that keeps it because something still serves it answers
    /// [`Error::Conflict`]. Errors as for a push: never the key.
    fn remove_certificate(&self, target: &Json, push: &Push<'_>, remote: &str) -> Result<()> {
        let _ = (target, push, remote);
        Err(Error::BadRequest(format!("{} syncs leave what they pushed at the target", self.kind())))
    }
}

/// [`SyncTarget::place`]'s default: the target's fields, sorted, but `*_key`s (which key holds a
/// credential isn't where), each string trimmed.
pub fn default_place(target: &Json) -> String {
    let mut out = BTreeMap::new();
    for (k, v) in target.as_object().into_iter().flatten().filter(|(k, _)| !k.ends_with("_key")) {
        let v = match v {
            Json::String(s) => s.trim().to_string(),
            Json::Array(a) => {
                let mut items: Vec<String> = a.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), |s| s.trim().to_string())).collect();
                items.sort();
                items.join(",")
            }
            Json::Null => continue,
            other => other.to_string(),
        };
        out.insert(k.clone(), v);
    }
    json(&out)
}

/// Two of `names` that are one name at the target ([`SyncTarget::fold`]), if any.
fn folded_pair<'a>(target: &dyn SyncTarget, names: impl IntoIterator<Item = &'a String>) -> Option<(String, String)> {
    let mut seen: BTreeMap<String, &String> = BTreeMap::new();
    for n in names {
        if let Some(other) = seen.insert(target.fold(n), n)
            && other != n
        {
            return Some((other.clone(), n.clone()));
        }
    }
    None
}

/// A sync whose names collide at the target: 409, naming the pair.
fn collision(target: &dyn SyncTarget, (a, b): (String, String)) -> Error {
    Error::Conflict("conflict", format!("{a} and {b} are one name at {}, which ignores case: removing one would delete the other's value; rename one, or leave one out with keys", target.kind()))
}

/// How long a deleted sync's names wait for a sync made again to the same place to adopt them.
pub const TOMBSTONE_DAYS: i64 = 30;

pub(crate) const TOMBSTONES: &str = "
CREATE TABLE IF NOT EXISTS sync_tombstones (
    project_id TEXT NOT NULL,
    place TEXT NOT NULL,
    sync_id TEXT NOT NULL,
    names TEXT NOT NULL,
    deleted_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, place, sync_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sync_tombstones_at ON sync_tombstones (deleted_at);
";

/// A sync as lasting access to what it pushes (docs/secrets.md, "Approved reveals"): its kind,
/// folder, keys and where it pushes them, with no credential in it. Its URLs are shown by host, and
/// the whole target is bound (a digest), so an approval for one path of a host isn't for another.
fn sync_lasting(ring: &crate::Keyring, t: &dyn SyncTarget, environment: &str, path: &str, keys: &Option<Vec<String>>, target: &Json) -> crate::reveal_requests::Lasting {
    let mut shown = target.clone();
    mask_target(&mut shown);
    crate::reveal_requests::Lasting::new("sync", t.kind(), environment, [path.to_string()], keys.clone(), t.place(&shown)).binding(ring, &json(target))
}

impl Secrets {
    /// A stored sync as lasting access (`lasting.rs`), from its target with its URLs opened (shown by
    /// host, bound whole).
    pub(crate) fn sync_lasting_of(&self, kind: &str, environment: &str, path: &str, keys: &Option<Vec<String>>, target: &Json) -> Result<crate::reveal_requests::Lasting> {
        let ring = self.keys()?;
        Ok(match self.syncs.get(kind) {
            Ok(t) => sync_lasting(ring, &**t, environment, path, keys, target),
            Err(_) => {
                let mut shown = target.clone();
                mask_target(&mut shown);
                crate::reveal_requests::Lasting::new("sync", kind, environment, [path.to_string()], keys.clone(), default_place(&shown)).binding(ring, &json(target))
            }
        })
    }
}

/// A tombstone's place: the kind, the sync's environment and folder, and exactly where its target
/// writes ([`SyncTarget::place`], from the target with its URLs by host only).
fn tomb_place(t: &dyn SyncTarget, environment: &str, path: &str, target: &Json) -> String {
    let mut shown = target.clone();
    mask_target(&mut shown);
    let place = t.place(&shown);
    json(&[t.kind(), environment, path, place.as_str()])
}

/// The kinds rolld registered, and the local fake their outside hosts go to instead, if any.
#[derive(Clone, Default)]
pub struct Syncs(BTreeMap<String, Arc<dyn SyncTarget>>, Option<String>);

impl std::fmt::Debug for Syncs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

impl Syncs {
    pub fn register(&mut self, t: Arc<dyn SyncTarget>) {
        self.0.insert(t.kind().to_string(), t);
    }

    pub fn get(&self, kind: &str) -> Result<&Arc<dyn SyncTarget>> {
        self.0.get(kind).ok_or_else(|| Error::BadRequest(format!("{kind} syncs aren't available on this server")))
    }

    pub fn kinds(&self) -> impl Iterator<Item = &Arc<dyn SyncTarget>> {
        self.0.values()
    }

    /// Every sync's outside host is `base`, a local fake (rolld's `ROLL_SECRETS_SYNC_FAKE`, local
    /// development only): Health says so (`syncs_faked`).
    pub fn faked(&mut self, base: &str) {
        self.1 = Some(base.to_string());
    }

    pub fn fake(&self) -> Option<&str> {
        self.1.as_deref()
    }
}

/// A sync, as the API shows it.
#[derive(Serialize)]
pub struct SecretSync {
    pub id: String,
    pub environment: String,
    pub path: String,
    pub kind: String,
    pub target: Json,
    pub keys: Option<Vec<String>>,
    pub prefix: String,
    /// How a key is named at the target ([`render`]): `{{prefix}}{{key}}` when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// A key removed in roll (deleted, or left out of `keys`) stays at the target.
    pub keep_removed: bool,
    /// `pending` (not pushed since it was made), `ok` or `error`.
    pub status: String,
    pub error: Option<String>,
    pub last_digest: Option<String>,
    pub last_synced_at: Option<i64>,
    /// Names at the target.
    pub synced: usize,
    pub signed: bool,
    pub created_at: i64,
    pub created_by: String,
    /// When an incident's cut-off paused it (`…/reach/cut-off`), and why: it pushes nothing until
    /// an admin resumes it (`PATCH …/syncs/{id}`).
    pub paused_at: Option<i64>,
    pub paused_why: Option<String>,
    /// A run `POST …/syncs/{id}/run` queued that hasn't pushed yet: the 2-second pass pushes every
    /// key, then `last_synced_at` (or `error`) says how it went.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    /// A certificate kind's: what the target calls what it pushed (an ACM certificate's ARN, a
    /// Key Vault certificate's latest version, a Cloudflare custom certificate's id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
    /// A sync that signs in with roll's issuer ([`SyncTarget::federation`]): the subject its
    /// cloud's trust names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Only in the answer that made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<String>,
}

/// Never the signing secret.
impl std::fmt::Debug for SecretSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretSync")
            .field("id", &self.id)
            .field("environment", &self.environment)
            .field("path", &self.path)
            .field("kind", &self.kind)
            .field("target", &self.target)
            .field("keys", &self.keys)
            .field("prefix", &self.prefix)
            .field("status", &self.status)
            .field("error", &self.error)
            .field("last_digest", &self.last_digest)
            .field("last_synced_at", &self.last_synced_at)
            .field("synced", &self.synced)
            .field("signed", &self.signed)
            .field("created_at", &self.created_at)
            .field("created_by", &self.created_by)
            .field("paused_at", &self.paused_at)
            .field("paused_why", &self.paused_why)
            .field("queued", &self.queued)
            .field("remote_id", &self.remote_id)
            .field("subject", &self.subject)
            .field("signing_secret", &crate::crypto::redacted(&self.signing_secret))
            .finish()
    }
}

/// What a sync would do, before it exists (`POST …/syncs/preview`): names only.
#[derive(Debug, Serialize, PartialEq)]
pub struct SyncPreview {
    /// The names it would push, prefix applied.
    pub names: Vec<String>,
    /// The keys it reads its platform credentials from (never pushed).
    pub credentials: Vec<String>,
    /// Credential keys the folder doesn't set: the first push would fail.
    pub missing_credentials: Vec<String>,
    /// Keys `keys` lists that the folder doesn't have.
    pub unknown_keys: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSync {
    pub environment: String,
    #[serde(default)]
    pub path: Option<String>,
    pub kind: String,
    pub target: Json,
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    #[serde(default)]
    pub prefix: Option<String>,
    /// How a key is named at the target, beyond `prefix`: `{{prefix}}_{{key}}`,
    /// `{{environment}}__{{key}}` ([`check_template`]).
    #[serde(default)]
    pub template: Option<String>,
    /// Keep a key removed in roll at the target instead of deleting it there.
    #[serde(default)]
    pub keep_removed: bool,
}

/// The template a sync without one names keys by: `prefix` then the key.
pub const DEFAULT_TEMPLATE: &str = "{{prefix}}{{key}}";

/// A key-name template's variables: the key, the sync's prefix, its environment's slug, and that
/// slug upper-cased with `-` as `_` (`pr-1` → `PR_1`).
const TEMPLATE_VARS: &[&str] = &["key", "prefix", "environment", "ENVIRONMENT"];

/// A key-name template, checked: 1–128 characters, `{{key}}` exactly once, only
/// [`TEMPLATE_VARS`] between braces, and literal text of `[A-Za-z0-9_.-/]` (each target checks its
/// own names too, on create and at each push).
pub fn check_template(t: &str) -> Result<()> {
    let bad = |why: &str| Error::BadRequest(format!("template {why}: {{{{key}}}} once, with {{{{prefix}}}}, {{{{environment}}}} or {{{{ENVIRONMENT}}}} and A-Z a-z 0-9 _ . - / between them, 128 characters at most"));
    if t.is_empty() || t.len() > 128 {
        return Err(bad("is empty or too long"));
    }
    let (mut rest, mut keys) = (t, 0);
    while let Some(open) = rest.find("{{") {
        let literal = &rest[..open];
        if !literal.chars().all(|c| c.is_ascii_alphanumeric() || "_.-/".contains(c)) {
            return Err(bad(&format!("has {literal:?} outside braces")));
        }
        let close = rest[open..].find("}}").ok_or_else(|| bad("has an unclosed {{"))? + open;
        let var = rest[open + 2..close].trim();
        if !TEMPLATE_VARS.contains(&var) {
            return Err(bad(&format!("names {var:?}")));
        }
        keys += usize::from(var == "key");
        rest = &rest[close + 2..];
    }
    if !rest.chars().all(|c| c.is_ascii_alphanumeric() || "_.-/".contains(c)) {
        return Err(bad(&format!("has {rest:?} outside braces")));
    }
    if keys != 1 {
        return Err(bad("doesn't name {{key}} exactly once"));
    }
    Ok(())
}

/// `key`'s name at the target under template `t` (checked: [`check_template`]).
pub fn render(t: &str, prefix: &str, environment: &str, key: &str) -> String {
    let upper = environment.to_ascii_uppercase().replace('-', "_");
    let mut out = String::with_capacity(t.len() + key.len());
    let mut rest = t;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find("}}").map(|c| c + open) else { break };
        out.push_str(match rest[open + 2..close].trim() {
            "key" => key,
            "prefix" => prefix,
            "environment" => environment,
            "ENVIRONMENT" => &upper,
            _ => "",
        });
        rest = &rest[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Whether a key's name says its value is a credential (`*_TOKEN`, `*_SECRET`, `*_PASSWORD`…, not
/// `*_URL` or `*_ID`): what a target that can store a value it never gives back (Vercel's
/// `sensitive`) treats as one by default.
pub fn credential_name(name: &str) -> bool {
    crate::strength::credential_key(name)
}

/// `PATCH …/syncs/{id}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncChange {
    pub paused: bool,
}

/// `PUT …/syncs/{id}`: a sync's target and options, edited under its id, so its subject (which a
/// cloud's trust names) and its audit trail stay. Its kind, environment and folder stay too. A URL
/// shown by host only (`https://hooks.example.com/…`) stands for the one the sync has.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncEdit {
    pub target: Json,
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub keep_removed: bool,
}

/// A sync's definition, checked as making it checks it ([`Secrets::checked_sync`]).
struct Definition {
    path: String,
    keys: Option<Vec<String>>,
    prefix: String,
    template: Option<String>,
    stored_cloud_key: Option<&'static str>,
    /// The lasting approvals it was made under, for its write to record.
    lasted: crate::lasting::Lasted,
}

/// A kind the server offers (`GET …/syncs`).
#[derive(Debug, Serialize)]
pub struct SyncKind {
    pub kind: String,
    pub label: String,
    pub values: bool,
    pub signed: bool,
    /// It pushes one managed `pki` key's certificate (named alone in `keys`).
    pub certificate: bool,
    pub fields: Vec<SyncField>,
}

/// A sync as stored.
struct Row {
    info: SecretSync,
    project: String,
    state: BTreeMap<String, String>,
    sealed: Option<Vec<u8>>,
    /// Which version of each credential key it pushes with (`cred_pins`; `None` from before them).
    pins: Option<BTreeMap<String, String>>,
    /// Failed pushes in a row, and since when.
    failures: i64,
    failing_since: Option<i64>,
}

const COLUMNS: &str = "s.id, e.slug, s.path, s.kind, s.target, s.keys, s.prefix, s.secret, s.status, s.error, s.last_digest, s.state, s.last_synced_at, s.created_at, s.created_by, s.project_id, s.paused_at, s.paused_why, s.remote_id, s.template, s.keep_removed, s.forced, s.cred_pins, s.failures, s.failing_since";
/// The column after [`COLUMNS`].
const AFTER: usize = 25;

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    let state: BTreeMap<String, String> = from_json(&r.get::<_, String>(11)?);
    let sealed: Option<Vec<u8>> = r.get(7)?;
    Ok(Row {
        info: SecretSync {
            id: r.get(0)?,
            environment: r.get(1)?,
            path: r.get(2)?,
            kind: r.get(3)?,
            target: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
            keys: r.get::<_, Option<String>>(5)?.and_then(|k| serde_json::from_str(&k).ok()),
            prefix: r.get(6)?,
            template: r.get(19)?,
            keep_removed: r.get::<_, i64>(20)? != 0,
            status: r.get(8)?,
            error: r.get(9)?,
            last_digest: r.get(10)?,
            last_synced_at: r.get(12)?,
            synced: state.len(),
            signed: sealed.is_some(),
            created_at: r.get(13)?,
            created_by: r.get(14)?,
            paused_at: r.get(16)?,
            paused_why: r.get(17)?,
            queued: r.get::<_, i64>(21)? != 0,
            remote_id: r.get(18)?,
            subject: None,
            signing_secret: None,
        },
        project: r.get(15)?,
        state,
        sealed,
        pins: r.get::<_, Option<String>>(22)?.map(|p| from_json(&p)),
        failures: r.get(23)?,
        failing_since: r.get(24)?,
    })
}

/// The associated data of a sync's signing secret.
pub(crate) fn secret_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:sync:{project}:{id}")
}

/// The associated data of a sync's target's URLs (`syncs.urls`).
pub(crate) fn urls_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:sync-urls:{project}:{id}")
}

/// Sync `id`'s sealed URLs (`syncs.urls`), opened into its stored `target`: the target as made.
pub(crate) fn open_urls_into(dek: &crate::crypto::Dek, project: &str, id: &str, sealed: &[u8], target: &mut Json) -> Result<()> {
    let opened: BTreeMap<String, String> = serde_json::from_str(dek.open(&urls_aad(project, id), sealed)?.expose()).unwrap_or_default();
    if let Some(o) = target.as_object_mut() {
        for (k, u) in opened {
            o.insert(k, Json::String(u));
        }
    }
    Ok(())
}

/// Whether a target's URL is shown by host only (`mask_target`): a token's backup restores it so.
fn is_masked(u: &str) -> bool {
    u.ends_with("/…")
}

/// A target's URLs (a deploy hook's or a chat's, often credentials themselves), taken out to be
/// sealed: each left by host only in `target`. URLs already by host only stay.
fn take_urls(target: &mut Json) -> BTreeMap<String, String> {
    let mut urls = BTreeMap::new();
    if let Some(o) = target.as_object_mut() {
        for (k, v) in o.iter_mut() {
            if (k == "url" || k.ends_with("_url"))
                && let Some(u) = v.as_str().filter(|u| !is_masked(u))
            {
                urls.insert(k.clone(), u.to_string());
                *v = Json::String(format!("https://{}/…", names::url_host(u)));
            }
        }
    }
    urls
}

/// What a name was when it was pushed: the secret, its version, fingerprint and link (no value).
fn stamp(e: &crate::read::Entry) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("{}\0{}\0{}\0{}\0{}", e.env, e.row.id, e.row.version, e.row.fp, e.row.link.as_ref().map(json).unwrap_or_default()));
    h[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// A sync as it's shown: a URL in its target (a deploy hook's or a chat's, which are often
/// credentials themselves) only by its host.
fn masked(mut s: SecretSync) -> SecretSync {
    mask_target(&mut s.target);
    s
}

/// A target's URLs by host only (`masked`, and a token's backup). Answers whether it had any.
pub(crate) fn mask_target(target: &mut Json) -> bool {
    let mut any = false;
    if let Some(o) = target.as_object_mut() {
        for (k, v) in o.iter_mut() {
            if (k == "url" || k.ends_with("_url"))
                && let Some(u) = v.as_str()
            {
                *v = Json::String(format!("https://{}/…", names::url_host(u)));
                any = true;
            }
        }
    }
    any
}

/// Why a sync from a token's backup waits: it came without its signing secret and with its
/// target's URLs by host only, so it can't push until it's made again (resuming it is refused).
pub(crate) const NO_CREDENTIAL: &str = "restored without its credential: set it again (a token's backup carries no sync's signing secret or URLs; make the sync again)";

fn clip(s: String) -> String {
    if s.len() <= ERROR_MAX {
        return s;
    }
    let mut end = ERROR_MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// What one push did, for the record.
/// A push's claim on its sync ([`Secrets::claim_sync`]).
#[derive(Clone, Copy)]
struct Claim {
    /// The claim's generation: the push records its outcome only while the sync still has it.
    generation: i64,
    /// Overtaken pushes counted when it was claimed: a recorded push has seen them.
    lost: i64,
    /// One overtaken since the last recorded push may have left older values at the target:
    /// every key goes again.
    full: bool,
}

struct Outcome {
    digest: String,
    state: BTreeMap<String, String>,
    keys: Vec<String>,
    summary: String,
    /// Keys left out (unresolved references, dynamic links), as an error naming them.
    problems: Option<String>,
    /// What a certificate kind's target calls what it pushed.
    remote: Option<String>,
    /// The credential versions it pushed with, pinned for the next push (`None`: it read none).
    pins: Option<BTreeMap<String, String>>,
}

impl Secrets {
    pub fn sync_kinds(&self) -> Vec<SyncKind> {
        self.syncs.kinds().filter(|t| !t.internal()).map(|t| SyncKind { kind: t.kind().into(), label: t.label().into(), values: t.values(), signed: t.signed(), certificate: t.certificate(), fields: t.fields().to_vec() }).collect()
    }

    /// The project's syncs in environments the caller can read.
    pub fn list_syncs(&self, project: &str, caller: &Caller) -> Result<Vec<SecretSync>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? ORDER BY s.created_at"), [project], row))?;
        Ok(rows.into_iter().map(|r| self.shown(project, masked(r.info))).filter(|s| caller.allows(Action::Read, &Scope::at(project, &s.environment, &s.path))).collect())
    }

    /// What `create_sync` with `n` would push, without creating it or calling the platform: the
    /// target checked, the names (from the folder's keys, its `keys` and `prefix`, never a
    /// credential of any of the folder's syncs), and what's missing. Names only.
    pub fn preview_sync(&self, project: &str, n: &NewSync, caller: &Caller) -> Result<SyncPreview> {
        let path = names::path(n.path.as_deref().unwrap_or("/"))?;
        let target = self.syncs.get(&n.kind)?.clone();
        if target.internal() {
            return Err(Error::BadRequest(format!("{} syncs are made by the product they push to", n.kind)));
        }
        caller.need(Action::Admin, &Scope::at(project, &n.environment, &path))?;
        self.project(project)?;
        target.check(project, &self.members(project)?, &n.target)?;
        if target.certificate() {
            self.certificate_key(project, &n.environment, &path, &n.keys, n.prefix.as_deref(), &n.kind, caller)?;
            if n.template.is_some() {
                return Err(Error::BadRequest(format!("a {} sync has no template: it pushes a certificate, not names", n.kind)));
            }
        }
        if let Some(t) = &n.template {
            check_template(t)?;
        }
        let template = n.template.as_deref().unwrap_or(DEFAULT_TEMPLATE);
        let creds: BTreeSet<String> = target.credentials(&n.target).into_iter().collect();
        let others: Vec<(String, Json)> = self.db.read(|c| {
            c.query("SELECT s.kind, s.target FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND e.slug = ? AND s.path = ?", params![project, n.environment, path], |x| {
                Ok((x.get::<_, String>(0)?, serde_json::from_str::<Json>(&x.get::<_, String>(1)?).unwrap_or(Json::Null)))
            })
        })?;
        let all_creds: BTreeSet<String> = others.iter().filter_map(|(k, t)| self.syncs.get(k).ok().map(|tg| tg.credentials(t))).flatten().chain(creds.iter().cloned()).collect();
        let view: Vec<_> = self.view(project, &n.environment, &path, caller, true, Action::Read)?.into_iter().filter(|e| e.row.owner.is_empty()).collect();
        // A credential is only ever the folder's own key (`sync_credentials`).
        let own: BTreeSet<String> = view.iter().filter(|e| e.source == crate::read::Source::Own).map(|e| e.row.key.clone()).collect();
        let have: BTreeSet<String> = view.into_iter().map(|e| e.row.key).collect();
        let prefix = n.prefix.clone().unwrap_or_default();
        let names: Vec<String> = have.iter().filter(|k| !all_creds.contains(*k) && n.keys.as_ref().is_none_or(|ks| ks.contains(k))).map(|k| render(template, &prefix, &n.environment, k)).collect();
        if let Some(why) = names.iter().find_map(|n| target.refuses(n)) {
            return Err(Error::BadRequest(why));
        }
        if let Some(pair) = folded_pair(&*target, &names) {
            return Err(collision(&*target, pair));
        }
        let unknown_keys = n.keys.iter().flatten().filter(|k| !have.contains(*k)).cloned().collect();
        let missing_credentials = creds.iter().filter(|k| !own.contains(*k)).cloned().collect();
        Ok(SyncPreview { names, credentials: creds.into_iter().collect(), missing_credentials, unknown_keys })
    }

    pub fn create_sync(&self, project: &str, n: NewSync, caller: &Caller) -> Result<SecretSync> {
        self.make_sync(project, n, caller, false)
    }

    /// A sync of an [`SyncTarget::internal`] kind, made by its product's own route (which
    /// checked the caller on its side): `reveal` on the folder is enough.
    pub fn create_product_sync(&self, project: &str, n: NewSync, caller: &Caller) -> Result<SecretSync> {
        self.make_sync(project, n, caller, true)
    }

    /// What making or running a sync of `kind` needs: `admin` (it sends values out of roll),
    /// `reveal` for a product's own kind. Deleting one needs the same, or `admin` for a product's
    /// own kind too (`admin` doesn't include `reveal`, and stopping a sync sends nothing).
    fn sync_needs(&self, kind: &str) -> Action {
        match self.syncs.get(kind) {
            Ok(t) if t.internal() => Action::Reveal,
            _ => Action::Admin,
        }
    }

    /// A sync's definition checked, as making or editing one checks it: who may (`sync_needs`
    /// there), its target (the kind's own check, its cloud's trust, an untrusted environment), its
    /// keys, prefix and template, and the names it would push (the platform's own rules, two that
    /// are one there).
    fn checked_sync(&self, project: &str, n: &NewSync, caller: &Caller, internal: bool) -> Result<Definition> {
        let path = names::path(n.path.as_deref().unwrap_or("/"))?;
        let target = self.syncs.get(&n.kind)?.clone();
        match (target.internal(), internal) {
            (true, false) => return Err(Error::BadRequest(format!("{} syncs are made by the product they push to", n.kind))),
            (false, true) => return Err(Error::BadRequest(format!("{} syncs are made through roll secrets", n.kind))),
            _ => {}
        }
        let at = Scope::at(project, &n.environment, &path);
        // Lasting access, which a look approval never pays for: asked once the definition is known.
        caller.need_ungated(self.sync_needs(&n.kind), &at)?;
        self.project(project)?;
        if !n.target.is_object() || json(&n.target).len() > TARGET_MAX {
            return Err(Error::BadRequest(format!("target is a JSON object of at most {TARGET_MAX} bytes")));
        }
        let keys = match n.keys.clone() {
            Some(k) if k.is_empty() => {
                return Err(Error::BadRequest("keys lists at least one key (leave it out to sync every key)".into()));
            }
            Some(k) if k.len() > 500 => {
                return Err(Error::BadRequest("keys lists at most 500 keys".into()));
            }
            Some(k) => {
                k.iter().try_for_each(|k| names::key(k))?;
                Some(k.into_iter().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>())
            }
            None => None,
        };
        let prefix = n.prefix.clone().unwrap_or_default();
        if prefix.len() > 64 || !prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(Error::BadRequest("prefix is at most 64 characters of [A-Za-z0-9_]".into()));
        }
        if let Some(t) = &n.template {
            check_template(t)?;
        }
        let template = n.template.clone().filter(|t| t != DEFAULT_TEMPLATE);
        target.check(project, &self.members(project)?, &n.target)?;
        if target.certificate() {
            self.certificate_key(project, &n.environment, &path, &keys, Some(&prefix), &n.kind, caller)?;
            if template.is_some() || n.keep_removed {
                return Err(Error::BadRequest(format!("a {} sync has no template or keep_removed: it pushes one certificate", n.kind)));
            }
        }
        let federation = target.federation(&n.target);
        if target.aws_role(&n.target).is_some() || federation.is_some() {
            self.keyless_environment(project, &n.environment, &n.kind)?;
        }
        if let Some(account) = &federation {
            self.check_sync_trust(project, account)?;
        }
        for k in target.credentials(&n.target) {
            names::key(&k)?;
            if keys.as_ref().is_some_and(|ks| ks.contains(&k)) {
                return Err(Error::BadRequest(format!("{k} is the sync's credential: it's never pushed, so leave it out of keys")));
            }
        }
        // Names the platform keeps for itself: the listed keys, else the folder's keys now.
        let creds = target.credentials(&n.target);
        let wanted: Vec<String> = match &keys {
            Some(ks) => ks.clone(),
            None => self.view(project, &n.environment, &path, caller, true, Action::Read)?.into_iter().filter(|e| e.row.owner.is_empty()).map(|e| e.row.key).collect(),
        };
        let named = template.as_deref().unwrap_or(DEFAULT_TEMPLATE);
        let rendered: Vec<String> = wanted.iter().filter(|k| !creds.contains(*k)).map(|k| render(named, &prefix, &n.environment, k)).collect();
        if let Some(why) = rendered.iter().find_map(|n| target.refuses(n)) {
            return Err(Error::BadRequest(why));
        }
        if let Some(pair) = folded_pair(&*target, &rendered) {
            return Err(collision(&*target, pair));
        }
        if target.values() {
            self.kept_values(project, &n.environment, &path, keys.as_deref(), caller)?;
        }
        let lasted = caller.need_lasting(&at.takes(Takes::Nothing), "choosing where a sync pushes values as you", sync_lasting(self.keys()?, &*target, &n.environment, &path, &keys, &n.target))?;
        // A product's own syncs aren't a project's choice: roll secrets' policy covers the rest.
        Ok(Definition { path, keys, prefix, template, stored_cloud_key: target.stored_cloud_key(&n.target), lasted })
    }

    /// The versions of a sync's credential keys in its folder now (its own keys only), pinned as
    /// what `caller`, who may make the sync, chose: when it's made, edited or resumed.
    fn credential_pins(&self, project: &str, slug: &str, path: &str, creds: &[String], caller: &Caller) -> Result<BTreeMap<String, String>> {
        if creds.is_empty() {
            return Ok(BTreeMap::new());
        }
        let entries = self.view(project, slug, path, caller, true, Action::Read)?;
        Ok(entries.iter().filter(|e| e.row.owner.is_empty() && e.source == crate::read::Source::Own && creds.contains(&e.row.key)).map(|e| (e.row.key.clone(), format!("{}:{}", e.row.id, e.row.version))).collect())
    }

    fn make_sync(&self, project: &str, n: NewSync, caller: &Caller, internal: bool) -> Result<SecretSync> {
        let Definition { path, keys, prefix, template, stored_cloud_key, lasted } = self.checked_sync(project, &n, caller, internal)?;
        let target = self.syncs.get(&n.kind)?.clone();
        let dek = self.project(project)?;
        let pins = self.credential_pins(project, &n.environment, &path, &target.credentials(&n.target), caller)?;
        let by = self.maker_of(caller)?;
        let id = names::new_id("syn", 16);
        let secret = target.signed().then(|| Value::new(names::new_id("whsec", 40)));
        let sealed = secret.as_ref().map(|s| dek.seal(&secret_aad(project, &id), s));
        // Its URLs sealed with the project's key, bound to the sync; the target keeps their hosts.
        let mut stored = n.target.clone();
        let urls = take_urls(&mut stored);
        let urls = (!urls.is_empty()).then(|| dek.seal(&urls_aad(project, &id), &Value::new(json(&urls))));
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if !internal {
                crate::guardrails::read(c)?.sync(&n.kind, stored_cloud_key)?;
            }
            let env = envs::by_slug(c, project, &n.environment)?;
            let count: i64 = c.query_row("SELECT COUNT(*) FROM syncs WHERE project_id = ?", [project], |r| r.get(0))?;
            if count >= PER_PROJECT {
                return Err(Error::Conflict("conflict", format!("a project has at most {PER_PROJECT} syncs")));
            }
            c.wake("roll_secrets_syncs");
            c.execute(
                "INSERT INTO syncs (id, project_id, env_id, path, kind, target, keys, prefix, secret, status, error, last_digest, state, last_synced_at, running_until, retry_at, created_at, created_by, urls, template, keep_removed, made, cred_pins)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', NULL, NULL, '{}', NULL, 0, 0, ?, ?, ?, ?, ?, '[]', ?)",
                params![id, project, env.id, path, n.kind, json(&stored), keys.as_ref().map(json), prefix, sealed, now, by, urls, template, i64::from(n.keep_removed), json(&pins)],
            )?;
            lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "sync", &id, Some(&env.id))?;
            audit::record(c, self.keys()?, project, caller, "sync.create", Some(&n.environment), Some(&path), keys.as_deref().unwrap_or_default(), &format!("created {} sync {id}", n.kind), now)
        })?;
        Ok(self.shown(project, masked(SecretSync {
            id,
            environment: n.environment,
            path,
            kind: n.kind,
            target: n.target,
            keys,
            prefix,
            template,
            keep_removed: n.keep_removed,
            status: "pending".into(),
            error: None,
            last_digest: None,
            last_synced_at: None,
            synced: 0,
            signed: secret.is_some(),
            created_at: now,
            created_by: by,
            paused_at: None,
            paused_why: None,
            queued: false,
            remote_id: None,
            subject: None,
            signing_secret: secret.map(|s| s.expose().to_string()),
        })))
    }

    fn sync_row(&self, project: &str, id: &str) -> Result<Row> {
        let mut r = self
            .db
            .read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.id = ? AND s.project_id = ?"), [id, project], row).optional())?
            .ok_or_else(|| Error::NotFound(format!("no sync {id}")))?;
        self.open_urls(&mut r)?;
        Ok(r)
    }

    /// A sync's target with its URLs: opened from `urls`. A sync made before they were sealed has
    /// them in `target`: they're sealed now (once), and stay in `r` as they were.
    fn open_urls(&self, r: &mut Row) -> Result<()> {
        let urls: Option<Vec<u8>> = self.db.read(|c| c.query_row("SELECT urls FROM syncs WHERE id = ?", [&r.info.id], |x| x.get(0)).optional())?.flatten();
        let dek = self.project(&r.project)?;
        match urls {
            Some(ct) => open_urls_into(&dek, &r.project, &r.info.id, &ct, &mut r.info.target)?,
            None => {
                let mut stored = r.info.target.clone();
                let urls = take_urls(&mut stored);
                if !urls.is_empty() {
                    let sealed = dek.seal(&urls_aad(&r.project, &r.info.id), &Value::new(json(&urls)));
                    self.db.write(|c| c.execute("UPDATE syncs SET urls = ?, target = ? WHERE id = ? AND urls IS NULL", params![sealed, json(&stored), r.info.id]))?;
                }
            }
        }
        Ok(())
    }

    /// Delete a sync. What it pushed stays at the target, unless `remove` (certificate kinds only):
    /// then the certificate it pushed is deleted there first, as the sync's maker, outside any
    /// write and while the sync is held from pushes. The sync goes only once that succeeded;
    /// otherwise it stays with the target's error.
    pub fn delete_sync(&self, project: &str, id: &str, remove: bool, caller: &Caller) -> Result<()> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let r = self.sync_row(project, id)?;
        // Ending one is never a guardrail's to stop.
        let scope = Scope::at(project, &r.info.environment, &r.info.path).takes(Takes::Nothing);
        if !caller.allows(Action::Admin, &scope) {
            caller.need_ungated(self.sync_needs(&r.info.kind), &scope)?;
        }
        let certificate = self.syncs.get(&r.info.kind).is_ok_and(|t| t.certificate());
        if remove && !certificate {
            return Err(Error::BadRequest(format!("remove=true is for certificate syncs: a {} sync leaves what it pushed at the target", r.info.kind)));
        }
        let what = match (&r.info.remote_id, remove) {
            (Some(remote), true) => {
                let hold = self.db.now_ms()? + HOLD_MS;
                let now = self.db.now_ms()?;
                let held = self.db.write(|c| c.execute("UPDATE syncs SET running_until = ? WHERE id = ? AND running_until <= ?", params![hold, id, now]))?;
                if held != 1 {
                    return Err(Error::Conflict("running", format!("sync {id} is being pushed right now: try again in a moment")));
                }
                if let Err(e) = self.remove_pushed(&r, remote) {
                    self.db.write(|c| c.execute("UPDATE syncs SET status = 'error', error = ?, running_until = 0 WHERE id = ? AND running_until = ?", params![clip(format!("removing {remote}: {e}")), id, hold]))?;
                    return Err(e);
                }
                format!(" and removed {remote} from the target")
            }
            (Some(remote), false) => format!("; {remote} stays at the target"),
            (None, _) => String::new(),
        };
        // What it made at its target waits for a sync made again to the same place (the docs'
        // remedy for a stopped sync, a Terraform replace, a restore) to adopt it.
        let place = self.syncs.get(&r.info.kind).ok().map(|t| tomb_place(&**t, &r.info.environment, &r.info.path, &r.info.target));
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let mut kept = String::new();
            if let Some(place) = &place {
                let made: Option<String> = c.query_row("SELECT made FROM syncs WHERE id = ?", [id], |x| x.get(0)).optional()?.flatten();
                let names = made.map_or_else(|| r.state.keys().cloned().collect(), |j| from_json::<BTreeSet<String>>(&j));
                if !names.is_empty() {
                    c.execute(
                        "INSERT INTO sync_tombstones (project_id, place, sync_id, names, deleted_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (project_id, place, sync_id) DO NOTHING",
                        params![project, place, id, json(&names), now],
                    )?;
                    kept = format!("; the {} it made there wait {TOMBSTONE_DAYS} days for a sync made again to the same place", crate::write::plural(names.len(), "name"));
                }
            }
            c.execute("DELETE FROM syncs WHERE id = ?", [id])?;
            crate::lasting::forget(c, "sync", id, None)?;
            audit::record(c, self.keys()?, project, caller, "sync.delete", Some(&r.info.environment), Some(&r.info.path), &[], &format!("deleted {} sync {id}{what}{kept}", r.info.kind), now)
        })
    }

    /// Delete a certificate sync's `remote` at its target, as its maker: the platform credentials
    /// and AWS session a push would have, nothing else.
    fn remove_pushed(&self, r: &Row, remote: &str) -> Result<()> {
        let (project, env, path) = (r.project.as_str(), r.info.environment.as_str(), r.info.path.as_str());
        let target = self.syncs.get(&r.info.kind)?.clone();
        let caller = self.sync_caller(r)?;
        caller.need(Action::Reveal, &Scope::at(project, env, path))?;
        let dek = self.project(project)?;
        let resources = self.members(project)?;
        target.check(project, &resources, &r.info.target)?;
        let creds = target.credentials(&r.info.target);
        let credentials = match creds.is_empty() {
            true => BTreeMap::new(),
            false => {
                let all: Vec<_> = self.view(project, env, path, &caller, true, Action::Reveal)?.into_iter().filter(|e| e.row.owner.is_empty()).collect();
                let mut resolver = Resolver::new(self, project, env, &dek, &caller, true, &caller.principal)?;
                resolver.no_dynamic = true;
                let (credentials, _) = self.sync_credentials(&mut resolver, &dek, &all, &creds, r)?;
                resolver.finish(env)?;
                credentials
            }
        };
        let (session, cloud_token) = self.sign_in(&*target, r)?;
        let values = BTreeMap::new();
        let push = Push {
            sync: &r.info.id,
            project,
            resources: &resources,
            environment: env,
            path,
            digest: "",
            at: self.db.now_ms()?,
            values: &values,
            changed: &[],
            removed: &[],
            secret: None,
            credentials: &credentials,
            aws: session.as_ref(),
            cloud_token: cloud_token.as_ref(),
            owned: &Owned::default(),
            mark: &sync_mark(project, &tomb_place(&*target, env, path, &r.info.target)),
        };
        target.remove_certificate(&r.info.target, &push, remote)
    }

    /// Pause or resume a sync (`PATCH …/syncs/{id}`). Resuming marks it due: what changed while it
    /// was paused goes out on the next pass.
    pub fn update_sync(&self, project: &str, id: &str, change: SyncChange, caller: &Caller) -> Result<SecretSync> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let r = self.sync_row(project, id)?;
        // Nor pausing one.
        let scope = Scope::at(project, &r.info.environment, &r.info.path).takes(if change.paused { Takes::Nothing } else { Takes::ByAct });
        // Resuming what a cut-off paused is the incident's admin's call (the sync's maker may be
        // who it was cut off from). Otherwise pausing or resuming needs what running the kind
        // does (`reveal` for a product's kind, as making, running or deleting one does), or admin.
        if !change.paused && r.info.paused_why.as_deref() == Some(NO_CREDENTIAL) {
            return Err(Error::Conflict("conflict", format!("sync {id} was {NO_CREDENTIAL}")));
        }
        if !change.paused && r.info.paused_why.is_some() {
            caller.need(Action::Admin, &scope)?;
        } else if !caller.allows(Action::Admin, &scope) {
            caller.need_ungated(self.sync_needs(&r.info.kind), &scope)?;
        }
        let mut lasted = None;
        if !change.paused {
            self.kept_pushes(project, &r.info, caller)?;
            let ring = self.keys()?;
            let l = self.syncs.get(&r.info.kind).map(|t| sync_lasting(ring, &**t, &r.info.environment, &r.info.path, &r.info.keys, &r.info.target));
            lasted = Some(match l {
                Ok(l) => caller.need_lasting(&scope.takes(Takes::Nothing), "resuming a sync that pushes values as its maker", l)?,
                Err(_) => {
                    caller.need_registration(&scope, "resuming a sync that pushes values as its maker")?;
                    crate::lasting::Lasted::default()
                }
            });
        }
        // One restored from a backup has no maker: whoever resumes it (an admin, as it's paused
        // with a reason) becomes it (backup.rs).
        let maker = if !change.paused && r.info.created_by.is_empty() { self.maker_of(caller)? } else { String::new() };
        // Resuming is choosing its credentials as they are now: whoever resumes may make the sync.
        let creds = self.syncs.get(&r.info.kind).map(|t| t.credentials(&r.info.target)).unwrap_or_default();
        let pins = if change.paused { None } else { Some(self.credential_pins(project, &r.info.environment, &r.info.path, &creds, caller)?) };
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let what = match change.paused {
                true => {
                    c.execute("UPDATE syncs SET paused_at = ?, paused_why = NULL WHERE id = ? AND paused_at IS NULL", params![now, id])?;
                    "paused"
                }
                false => {
                    c.wake("roll_secrets_syncs");
                    c.execute(
                        "UPDATE syncs SET paused_at = NULL, paused_why = NULL, checked_at = NULL, retry_at = 0, failures = 0, failing_since = NULL, cred_pins = ?, created_by = CASE WHEN created_by = '' THEN ? ELSE created_by END WHERE id = ?",
                        params![pins.as_ref().map(json), maker, id],
                    )?;
                    if let Some(lasted) = &lasted {
                        let env_id: String = c.query_row("SELECT env_id FROM syncs WHERE id = ?", [id], |x| x.get(0))?;
                        lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "sync", id, Some(&env_id))?;
                    }
                    "resumed"
                }
            };
            audit::record(c, self.keys()?, project, caller, "sync.update", Some(&r.info.environment), Some(&r.info.path), &[], &format!("{what} {} sync {id}", r.info.kind), now)
        })?;
        Ok(self.shown(project, masked(self.sync_row(project, id)?.info)))
    }

    /// [`Secrets::kept_values`] of what sync `s` pushes: nothing for a kind that takes no values.
    fn kept_pushes(&self, project: &str, s: &SecretSync, caller: &Caller) -> Result<()> {
        match self.syncs.get(&s.kind) {
            Ok(t) if !t.values() => Ok(()),
            _ => self.kept_values(project, &s.environment, &s.path, s.keys.as_deref(), caller),
        }
    }

    /// Queue a push of every key, whatever the digest says (`POST …/syncs/{id}/run`, 202): the
    /// 2-second pass pushes it (on any node), so a slow target never holds the request. The sync
    /// answers `queued: true` until then; its `last_synced_at` or `error` then says how it went. A
    /// failing sync's wait ends too. One already queued stays queued once.
    pub fn run_sync(&self, project: &str, id: &str, caller: &Caller) -> Result<SecretSync> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let r = self.sync_row(project, id)?;
        let scope = Scope::at(project, &r.info.environment, &r.info.path);
        caller.need_ungated(self.sync_needs(&r.info.kind), &scope)?;
        caller.need_registration(&scope, "forcing a push of a sync that pushes values as its maker")?;
        self.kept_pushes(project, &r.info, caller)?;
        if r.info.paused_at.is_some() {
            return Err(Error::Conflict("paused", format!("sync {id} is paused: resume it first")));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.wake("roll_secrets_syncs");
            c.execute("UPDATE syncs SET forced = 1, checked_at = NULL, retry_at = 0 WHERE id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "sync.run", Some(&r.info.environment), Some(&r.info.path), &[], &format!("queued a push of every key of {} sync {id}", r.info.kind), now)
        })?;
        Ok(self.shown(project, masked(self.sync_row(project, id)?.info)))
    }

    /// Edit a sync's target and options under its id (`PUT …/syncs/{id}`), checked as making it
    /// is, by whoever may make it (`reveal` too, for a kind that pushes values): its subject and
    /// audit trail stay. Choosing where it pushes is making it: the editor becomes its maker, so it
    /// pushes at their rights from then on, never the previous maker's to a target they didn't
    /// choose. A target that writes somewhere else leaves what the sync made at the old place as a
    /// deleted sync would (a tombstone, which a sync there adopts), and starts afresh at the new
    /// one. Its credentials are pinned as they are now. 409 `running` while a push holds it. It's
    /// due at once.
    pub fn edit_sync(&self, project: &str, id: &str, edit: SyncEdit, caller: &Caller) -> Result<SecretSync> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let r = self.sync_row(project, id)?;
        let target = self.syncs.get(&r.info.kind)?.clone();
        if target.internal() {
            return Err(Error::BadRequest(format!("{} syncs are edited by the product they push to: make it again there", r.info.kind)));
        }
        if r.info.paused_why.as_deref() == Some(NO_CREDENTIAL) {
            return Err(Error::Conflict("conflict", format!("sync {id} was {NO_CREDENTIAL}")));
        }
        // A URL shown by host only stands for the sync's own (opened from `urls`).
        let mut wanted = edit.target;
        if let (Some(o), Some(old)) = (wanted.as_object_mut(), r.info.target.as_object()) {
            for (k, v) in o.iter_mut() {
                if (k == "url" || k.ends_with("_url"))
                    && v.as_str().is_some_and(is_masked)
                    && let Some(u) = old.get(k)
                {
                    *v = u.clone();
                }
            }
        }
        let n = NewSync { environment: r.info.environment.clone(), path: Some(r.info.path.clone()), kind: r.info.kind.clone(), target: wanted, keys: edit.keys, prefix: edit.prefix, template: edit.template, keep_removed: edit.keep_removed };
        let Definition { path, keys, prefix, template, stored_cloud_key, lasted } = self.checked_sync(project, &n, caller, false)?;
        // It pushes what its maker may reveal: the editor, who must be able to.
        if target.values() {
            caller.need_ungated(Action::Reveal, &Scope::at(project, &n.environment, &path))?;
        }
        let by = self.maker_of(caller)?;
        let dek = self.project(project)?;
        let pins = self.credential_pins(project, &n.environment, &path, &target.credentials(&n.target), caller)?;
        let (was, now_at) = (tomb_place(&*target, &n.environment, &path, &r.info.target), tomb_place(&*target, &n.environment, &path, &n.target));
        let mut stored = n.target.clone();
        let urls = take_urls(&mut stored);
        let urls = (!urls.is_empty()).then(|| dek.seal(&urls_aad(project, id), &Value::new(json(&urls))));
        let mut what = vec![];
        if was != now_at {
            what.push("its target".to_string());
        }
        for (field, changed) in [("keys", keys != r.info.keys), ("prefix", prefix != r.info.prefix), ("template", template != r.info.template), ("keep_removed", n.keep_removed != r.info.keep_removed)] {
            if changed {
                what.push(field.to_string());
            }
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            crate::guardrails::read(c)?.sync(&n.kind, stored_cloud_key)?;
            let running: Option<i64> = c.query_row("SELECT running_until FROM syncs WHERE id = ? AND project_id = ?", [id, project], |x| x.get(0)).optional()?;
            match running {
                None => return Err(Error::NotFound(format!("no sync {id}"))),
                Some(until) if until > now => return Err(Error::Conflict("running", format!("sync {id} is being pushed right now: try again in a moment"))),
                Some(_) => {}
            }
            let mut kept = String::new();
            if was != now_at {
                // As deleting it would: what it made at the old place waits there for a sync made
                // again to it, and it starts with nothing of its own at the new one.
                let made: Option<String> = c.query_row("SELECT made FROM syncs WHERE id = ?", [id], |x| x.get(0)).optional()?.flatten();
                let names = made.map_or_else(|| r.state.keys().cloned().collect(), |j| from_json::<BTreeSet<String>>(&j));
                if !names.is_empty() {
                    c.execute(
                        "INSERT INTO sync_tombstones (project_id, place, sync_id, names, deleted_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (project_id, place, sync_id) DO UPDATE SET names = excluded.names, deleted_at = excluded.deleted_at",
                        params![project, was, id, json(&names), now],
                    )?;
                    kept = format!("; the {} it made at the old target wait {TOMBSTONE_DAYS} days for a sync made again there", crate::write::plural(names.len(), "name"));
                }
                c.execute("UPDATE syncs SET made = '[]', state = '{}', notes = NULL, remote_id = NULL, last_digest = NULL WHERE id = ?", [id])?;
            }
            c.wake("roll_secrets_syncs");
            c.execute(
                "UPDATE syncs SET target = ?, keys = ?, prefix = ?, template = ?, keep_removed = ?, urls = ?, cred_pins = ?, created_by = ?, checked_at = NULL, retry_at = 0, failures = 0, failing_since = NULL WHERE id = ?",
                params![json(&stored), keys.as_ref().map(json), prefix, template, i64::from(n.keep_removed), urls, json(&pins), by, id],
            )?;
            let env_id: String = c.query_row("SELECT env_id FROM syncs WHERE id = ?", [id], |x| x.get(0))?;
            lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "sync", id, Some(&env_id))?;
            let maker = match r.info.created_by == by {
                true => String::new(),
                false => format!("; its maker is now {by} (was {})", if r.info.created_by.is_empty() { "nobody" } else { &r.info.created_by }),
            };
            let summary = match what.is_empty() {
                true => format!("edited {} sync {id}: nothing changed but its credentials' versions, pinned again{maker}", n.kind),
                false => format!("edited {} sync {id}: {}{kept}{maker}", n.kind, what.join(", ")),
            };
            audit::record(c, self.keys()?, project, caller, "sync.update", Some(&n.environment), Some(&path), keys.as_deref().unwrap_or_default(), &summary, now)
        })?;
        Ok(self.shown(project, masked(self.sync_row(project, id)?.info)))
    }

    /// Claim a sync for one push: `Some` when this caller won it.
    /// The claim also checks the digest the caller read: a node that read the row before another
    /// pushed and released it doesn't push the same change twice. Each claim is a new generation:
    /// a push records its outcome only while it still holds its own, so one that outlived its
    /// hold, and was overtaken, never overwrites the newer push's record.
    fn claim_sync(&self, id: &str, read_digest: Option<&str>) -> Result<Option<Claim>> {
        let now = self.db.now_ms()?;
        let hold = now + self.sync_hold_ms();
        let seen = read_digest.unwrap_or("");
        self.db.write(|c| {
            // A queued run is this push's now (a failure queues it again).
            let n = c.execute(
                "UPDATE syncs SET running_until = ?, generation = generation + 1, forced = 0 WHERE id = ? AND paused_at IS NULL AND running_until <= ? AND COALESCE(last_digest, '') = ?",
                params![hold, id, now, seen],
            )?;
            if n != 1 {
                return Ok(None);
            }
            let (generation, lost, lost_seen): (i64, i64, i64) = c.query_row("SELECT generation, lost, lost_seen FROM syncs WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok::<_, Error>(Some(Claim { generation, lost, full: lost > lost_seen }))
        })
    }

    /// How long a push holds its sync ([`HOLD_MS`]), shorter in tests of the hold.
    fn sync_hold_ms(&self) -> i64 {
        self.sync_hold_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Tests: how long a push holds its sync before another node may take it over.
    #[doc(hidden)]
    pub fn set_sync_hold_ms(&self, ms: i64) {
        self.sync_hold_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// Who a sync resolves as: its maker's access, looked up now ([`Secrets::maker_caller`]),
    /// named `sync:<id>`.
    fn sync_caller(&self, r: &Row) -> Result<Caller> {
        self.maker_caller(&r.info.created_by, &format!("sync:{}", r.info.id)).map_err(|e| match e {
            Error::Forbidden(_) => Error::Forbidden(format!("{} made this sync and can't reach secrets any more: make the sync again", r.info.created_by)),
            e => e,
        })
    }

    /// Only the syncs a change marked due (`checked_at` NULL). The write wakes this
    /// worker so changes needn't wait for the full sweep.
    pub fn sweep_due_syncs(&self) -> Result<(usize, usize)> {
        let now = self.db.now_ms()?;
        let due = self.db.read(|c| c.query_row("SELECT 1 FROM syncs WHERE checked_at IS NULL AND paused_at IS NULL AND retry_at <= ? AND running_until <= ? LIMIT 1", params![now, now], |_| Ok(())).optional())?;
        if due.is_none() {
            return Ok((0, 0));
        }
        // Only those a change marked: the rest wait for the sweep, so steady writes never turn
        // this into a scan of every sync.
        self.sweep_syncs_from(true)
    }

    /// One pass over the syncs (the sweeper): push those whose environment changed.
    /// Returns (pushed, failed).
    pub(crate) fn sweep_syncs(&self) -> Result<(usize, usize)> {
        // Syncs of deleted environments and projects go with them.
        self.db.write(|c| c.execute("DELETE FROM syncs WHERE env_id NOT IN (SELECT id FROM environments)", ()))?;
        // What deleted syncs made waits TOMBSTONE_DAYS for a sync made again, then it's forgotten
        // (it stays at the target, as it did when the sync was deleted).
        let expired = self.db.now_ms()? - TOMBSTONE_DAYS * 86_400_000;
        self.db.write(|c| c.execute("DELETE FROM sync_tombstones WHERE deleted_at < ?", [expired]))?;
        self.sweep_syncs_from(false)
    }

    /// Check and push syncs, least recently checked first (`due_only`: only those a change marked).
    fn sweep_syncs_from(&self, due_only: bool) -> Result<(usize, usize)> {
        let now = self.db.now_ms()?;
        let marked = if due_only { " AND s.checked_at IS NULL" } else { "" };
        // A deleted project's syncs wait out its recovery window (deleted.rs).
        let live = crate::deleted::live("s.project_id");
        let (mut pushed, mut failed) = (0, 0);
        // A digest of a large folder takes a tenth of a second: a sweep checks for so long, and
        // the next one goes on from the least recently checked. Claim a few at a time so the
        // immediate and periodic sweeps can run together without checking the same syncs.
        let started = std::time::Instant::now();
        // Claimed but not reached: their turn is given back.
        let mut unreached: Vec<(String, Option<i64>)> = vec![];
        'sweep: loop {
            if pushed + failed >= PER_SWEEP || started.elapsed() >= CHECK_BUDGET {
                break;
            }
            let batch: Vec<(Row, Option<i64>, bool)> = self.db.write(|c| {
                // Least recently checked first: every sync gets its turn, however many there are.
                let rows = c.query(
                    &format!("SELECT {COLUMNS}, s.checked_at, CASE WHEN s.lost > s.lost_seen THEN 1 ELSE 0 END FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.paused_at IS NULL AND {live} AND s.running_until <= ? AND s.retry_at <= ? AND COALESCE(s.checked_at, 0) < ?{marked} ORDER BY COALESCE(s.checked_at, 0), s.id LIMIT {CLAIM}"),
                    params![now, now, now],
                    |r| Ok((row(r)?, r.get::<_, Option<i64>>(AFTER)?, r.get::<_, i64>(AFTER + 1)? != 0)),
                )?;
                for (r, ..) in &rows {
                    c.execute("UPDATE syncs SET checked_at = ? WHERE id = ?", params![now, r.info.id])?;
                }
                Ok::<_, Error>(rows)
            })?;
            if batch.is_empty() {
                break;
            }
            let mut batch = batch.into_iter();
            while let Some((r, was, overtaken)) = batch.next() {
                if pushed + failed >= PER_SWEEP || started.elapsed() >= CHECK_BUDGET {
                    unreached.push((r.info.id, was));
                    unreached.extend(batch.map(|(r, was, _)| (r.info.id, was)));
                    break 'sweep;
                }
                // Only a sync whose environment changed, or that never ran. One whose creator lost
                // access fails here, and waits out `retry_at` like any failed push.
                let digest = self.sync_caller(&r).and_then(|c| self.digest(&r.project, &r.info.environment, &r.info.path, &c));
                // Unchanged, unless an overtaken push may have left older values at the target, or
                // a run was queued (`…/run`: every key).
                let forced = r.info.queued;
                if let Ok(d) = &digest
                    && r.info.last_digest.as_deref() == Some(d.as_str())
                    && !overtaken
                    && !forced
                {
                    continue;
                }
                let Some(claim) = self.claim_sync(&r.info.id, r.info.last_digest.as_deref())? else {
                    continue;
                };
                match self.push_sync(r, claim, digest.ok(), forced) {
                    true => pushed += 1,
                    false => failed += 1,
                }
            }
        }
        if !unreached.is_empty() {
            self.db.write(|c| {
                for (id, was) in &unreached {
                    c.execute("UPDATE syncs SET checked_at = ? WHERE id = ? AND checked_at = ?", params![was, id, now])?;
                }
                Ok::<_, Error>(())
            })?;
        }
        Ok((pushed, failed))
    }

    /// Push a claimed sync and record what happened. `true`: it pushed.
    fn push_sync(&self, mut r: Row, claim: Claim, digest: Option<String>, force: bool) -> bool {
        // Its target's URLs, opened (sealed at rest).
        if let Err(e) = self.open_urls(&mut r) {
            tracing::warn!(project = %r.project, sync = %r.info.id, "a sync's target couldn't be opened: {e}");
            return false;
        }
        // Within what its maker may do. Not a runtime: a sync's target is one its maker chose and
        // may read back (a webhook sealed to their key, a cluster of theirs), so sensitive keys
        // stay out (named under "not synced"; the target keeps what it had). And only while they
        // may still make it (`admin`, a product's kind `reveal`), as an export is read only while
        // its maker may still share the folder: a demoted maker's feed ends.
        let scope = Scope::at(&r.project, &r.info.environment, &r.info.path);
        let needs = self.sync_needs(&r.info.kind);
        let caller = self.sync_caller(&r).and_then(|c| match c.allows(needs, &scope) {
            true => Ok(c),
            false => Err(Error::Forbidden(format!("{} may no longer {} {}:{}, which this sync takes: make the sync again", r.info.created_by, needs.as_str(), r.info.environment, r.info.path))),
        });
        if let Err(Error::Forbidden(why)) = &caller {
            self.note_unreachable(&r.project, &r.info.environment, &r.info.path, &r.info.created_by, &format!("sync:{}", r.info.id), why);
        }
        // Its lasting approval ended (lasting.rs): it pushes nothing until its maker renews it.
        let caller = caller.and_then(|c| match self.lasting_lapsed("sync", &r.info.id, None)? {
            Some(why) => Err(Error::Forbidden(why)),
            None => Ok(c),
        });
        // What the sync made at its target (its stamps' names for one from before the record), and
        // what a deleted sync of this project made at exactly the same place (same kind, folder
        // and target) in the last TOMBSTONE_DAYS: a sync made again (a stopped one's remedy, a
        // Terraform replace, a restore) adopts it, so a rotated value still reaches it. Never
        // another project's or another place's.
        let place = self.syncs.get(&r.info.kind).ok().map(|t| tomb_place(&**t, &r.info.environment, &r.info.path, &r.info.target));
        let since = self.db.now_ms().unwrap_or_default() - TOMBSTONE_DAYS * 86_400_000;
        let stored = self.db.read(|c| {
            let row = c.query_row("SELECT made, notes FROM syncs WHERE id = ?", [&r.info.id], |x| Ok((x.get::<_, Option<String>>(0)?, x.get::<_, Option<String>>(1)?))).optional()?;
            let tombs: Vec<(String, String)> = match &place {
                Some(place) => c.query("SELECT sync_id, names FROM sync_tombstones WHERE project_id = ? AND place = ? AND deleted_at >= ? ORDER BY sync_id", params![r.project, place, since], |x| Ok((x.get(0)?, x.get(1)?)))?,
                None => vec![],
            };
            Ok::<_, Error>((row, tombs))
        });
        let made = |m: Option<String>| m.map_or_else(|| r.state.keys().cloned().collect(), |j| from_json::<BTreeSet<String>>(&j));
        let (owned, adopted) = match stored {
            Ok((row, tombs)) => {
                let (m, notes) = row.unwrap_or_default();
                let mine = made(m);
                let adopted: Vec<(String, BTreeSet<String>)> = tombs.into_iter().map(|(id, names)| (id, from_json::<BTreeSet<String>>(&names))).collect();
                let names: BTreeSet<String> = mine.into_iter().chain(adopted.iter().flat_map(|(_, n)| n.iter().cloned())).collect();
                (Owned::new(names).with_notes(notes.map(|n| from_json(&n)).unwrap_or_default()), adopted)
            }
            Err(e) => {
                tracing::warn!(project = %r.project, sync = %r.info.id, "a sync's names couldn't be read: {e}");
                return false;
            }
        };
        let mark = sync_mark(&r.project, place.as_deref().unwrap_or_default());
        let outcome = self.while_held(&r.info.id, claim, || caller.and_then(|caller| self.push_once(&r, &caller, digest, force, claim.full, &owned, &mark)));
        let now = self.db.now_ms().unwrap_or_default();
        let (project, id, env, path) = (r.project.as_str(), r.info.id.as_str(), r.info.environment.as_str(), r.info.path.as_str());
        // A failure: what it says, and whether it's news (the first, or another error than the
        // last), which alone is audited and sent as `sync.failed`; the next try waits longer each
        // time, and a sync failing for a day pauses. A credential it won't push with pauses it now.
        let failed = outcome.as_ref().err().map(|e| {
            let error = clip(e.to_string());
            let failures = r.failures + 1;
            let since = r.failing_since.unwrap_or(now);
            let wait = RETRY_MS.saturating_mul(1 << (failures - 1).clamp(0, 20)).min(RETRY_MAX_MS);
            let wait = match e {
                Error::Throttled(_, asked) => wait.max(*asked),
                _ => wait,
            };
            let pause = match e {
                Error::Conflict(CREDENTIAL_CHANGED, why) => Some(clip(format!("{why}: {ADMIN_RESUMES} to push with it"))),
                _ if now - since >= FAILING_PAUSE_MS => Some(clip(format!("failing since {}: {error}; {ADMIN_RESUMES} once it's fixed", crate::deleted::utc(since)))),
                _ => None,
            };
            let news = pause.is_some() || r.info.status != "error" || r.info.error.as_deref() != Some(error.as_str());
            (error, failures, since, now + wait, pause, news)
        });
        let actor = Caller::acting(format!("sync:{id}"), Arc::new(Everything));
        let ok = outcome.is_ok();
        crate::metrics::Counters::add(if ok { &self.counters.syncs_pushed } else { &self.counters.sync_failures }, 1);
        let res = self.db.write(|c| {
            // What the target calls the certificate, whether or not the hold was still ours: it
            // exists there either way, and the next push replaces that one.
            if let Ok(Outcome { remote: Some(remote), .. }) = &outcome {
                c.execute("UPDATE syncs SET remote_id = ? WHERE id = ?", params![remote, id])?;
            }
            // The names it made or deleted there, the same way, whatever the outcome: applied to
            // the record as it is now (a newer push may have changed it).
            if let Some(m) = c.query_row("SELECT made FROM syncs WHERE id = ?", [id], |x| x.get::<_, Option<String>>(0)).optional()? {
                let mut names = made(m);
                // A deleted sync's names it adopted are its own from now on (its tombstone goes).
                let mut took = 0;
                for (from, theirs) in &adopted {
                    let gone = c.execute("DELETE FROM sync_tombstones WHERE project_id = ? AND place = ? AND sync_id = ?", params![project, place, from])?;
                    if gone == 1 {
                        took += theirs.iter().filter(|n| names.insert((*n).clone())).count();
                        audit::record(c, self.keys()?, project, &actor, "sync.adopt", Some(env), Some(path), &[], &format!("adopted {} that deleted sync {from} made at the same {} target", crate::write::plural(theirs.len(), "name"), r.info.kind), now)?;
                    }
                }
                if owned.apply(&mut names) || took > 0 {
                    c.execute("UPDATE syncs SET made = ? WHERE id = ?", params![json(&names), id])?;
                }
            }
            if let Some(notes) = owned.notes_now() {
                c.execute("UPDATE syncs SET notes = ? WHERE id = ?", params![json(&notes), id])?;
            }
            // Plain binds only (each statement runs on Postgres too): what's optional is a statement
            // of its own, fenced by the same generation.
            let ours = match (&outcome, &failed) {
                (Ok(o), _) => {
                    let n = c.execute(
                        "UPDATE syncs SET status = ?, error = ?, last_digest = ?, state = ?, last_synced_at = ?, running_until = 0, retry_at = 0, lost_seen = ?, failures = 0, failing_since = NULL WHERE id = ? AND generation = ?",
                        params![if o.problems.is_some() { "error" } else { "ok" }, o.problems, o.digest, json(&o.state), now, claim.lost, id, claim.generation],
                    )?;
                    if let Some(pins) = o.pins.as_ref().filter(|_| n == 1) {
                        c.execute("UPDATE syncs SET cred_pins = ? WHERE id = ? AND generation = ?", params![json(pins), id, claim.generation])?;
                    }
                    n
                }
                // Never a value: target errors name keys and the target. A queued run stays queued.
                (Err(_), Some((error, failures, since, retry, pause, _))) => {
                    let n = c.execute(
                        "UPDATE syncs SET status = 'error', error = ?, running_until = 0, retry_at = ?, failures = ?, failing_since = ? WHERE id = ? AND generation = ?",
                        params![error, retry, failures, since, id, claim.generation],
                    )?;
                    if n == 1 && force {
                        c.wake("roll_secrets_syncs");
                        c.execute("UPDATE syncs SET forced = 1 WHERE id = ? AND generation = ?", params![id, claim.generation])?;
                    }
                    if let Some(why) = pause.as_ref().filter(|_| n == 1) {
                        c.execute("UPDATE syncs SET paused_at = ?, paused_why = ? WHERE id = ? AND generation = ?", params![now, why, id, claim.generation])?;
                    }
                    n
                }
                (Err(_), None) => 0,
            } == 1;
            // Overtaken (it outlived its hold, and a newer push claimed the sync): its record is
            // the newer push's, but its values may have reached the target after the newer one's.
            // The next push sends every key again, and the sync is due for it now.
            if !ours && outcome.as_ref().map_or(true, |o| !o.keys.is_empty()) {
                c.wake("roll_secrets_syncs");
                c.execute("UPDATE syncs SET lost = lost + 1, checked_at = NULL WHERE id = ?", [id])?;
            }
            // The audit row whether or not the hold was still ours: values went out either way.
            match (&outcome, &failed) {
                (Ok(o), _) if !o.keys.is_empty() || force => audit::record(c, self.keys()?, project, &actor, "sync.push", Some(env), Some(path), &o.keys, &o.summary, now)?,
                (Ok(_), _) => {}
                // Which keys reached the target before it failed isn't known: the row says so. Only
                // news is: a sync failing the same way again is counted (`failures`), not repeated.
                (Err(e), Some((error, failures, _, retry, pause, true))) => {
                    let event = crate::events::Event::new(crate::events::Kind::SyncFailed, serde_json::json!({ "sync": id, "target": r.info.kind, "reason": error, "paused": pause.is_some() }));
                    let next = match pause {
                        Some(why) => format!("; paused: {why}"),
                        None => format!("; tried again at {} (failure {failures} in a row)", crate::deleted::utc(*retry)),
                    };
                    let parts = match e {
                        Error::Conflict(CREDENTIAL_CHANGED, _) => "",
                        _ => " (values may have reached the target in part)",
                    };
                    audit::record_event(c, self.keys()?, project, &actor, "sync.push", Some(env), Some(path), &[], &clip(format!("{} sync failed{parts}: {e}{next}", r.info.kind)), now, event)?
                }
                (Err(_), _) => {}
            }
            Ok::<_, Error>(())
        });
        if let Err(e) = res {
            tracing::warn!(sync = %id, "recording a sync's push failed: {e}");
        }
        if let Err(e) = &outcome {
            tracing::warn!(sync = %id, kind = %r.info.kind, "a sync's push failed: {e}");
        }
        ok
    }

    /// Run `push` while renewing `claim`'s hold every fifth of it (a compare-and-swap on its
    /// generation), so a push that takes longer than one hold is never overtaken while it runs;
    /// one whose node stops is, once its last hold ends. Renewing stops once the sync isn't this
    /// push's any more.
    fn while_held<T>(&self, id: &str, claim: Claim, push: impl FnOnce() -> T) -> T {
        let hold = self.sync_hold_ms();
        let every = std::time::Duration::from_millis(u64::try_from(hold / 5).unwrap_or(1).max(1));
        std::thread::scope(|s| {
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            s.spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(every) {
                    let renewed = self.db.now_ms().map_err(Error::from).and_then(|now| Ok(self.db.write(|c| c.execute("UPDATE syncs SET running_until = ? WHERE id = ? AND generation = ?", params![now + hold, id, claim.generation]))?));
                    match renewed {
                        Ok(1) => {}
                        Ok(_) => break,
                        Err(e) => tracing::warn!(sync = %id, "renewing a push's hold failed: {e}"),
                    }
                }
            });
            let out = push();
            drop(stop);
            out
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn push_once(&self, r: &Row, caller: &Caller, digest: Option<String>, force: bool, full: bool, owned: &Owned, mark: &str) -> Result<Outcome> {
        let (project, env, path) = (r.project.as_str(), r.info.environment.as_str(), r.info.path.as_str());
        let target = self.syncs.get(&r.info.kind)?.clone();
        // A kind that takes no values (`notify`) resolves and reveals nothing: its maker needs
        // `read`, and its stamps come from the rows (id, version, fingerprint, link).
        let reveals = target.values();
        let reading = if reveals { Action::Reveal } else { Action::Read };
        caller.need(reading, &Scope::at(project, env, path))?;
        let digest = match digest {
            Some(d) => d,
            None => self.digest(project, env, path, caller)?,
        };
        let dek = self.project(project)?;
        let resources = self.members(project)?;
        target.check(project, &resources, &r.info.target)?;
        let creds = target.credentials(&r.info.target);
        // No sync pushes a platform credential, whichever sync of this folder it belongs to.
        let others: Vec<(String, Json)> = self.db.read(|c| {
            c.query("SELECT s.kind, s.target FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND e.slug = ? AND s.path = ?", params![project, env, path], |x| {
                Ok((x.get::<_, String>(0)?, serde_json::from_str::<Json>(&x.get::<_, String>(1)?).unwrap_or(Json::Null)))
            })
        })?;
        let all_creds: BTreeSet<String> = others.iter().filter_map(|(k, t)| self.syncs.get(k).ok().map(|tg| tg.credentials(t))).flatten().chain(creds.iter().cloned()).collect();
        let all: Vec<_> = self.view(project, env, path, caller, true, reading)?.into_iter().filter(|e| e.row.owner.is_empty()).collect();
        let entries: Vec<_> = all.iter().filter(|e| !all_creds.contains(&e.row.key) && r.info.keys.as_ref().is_none_or(|k| k.contains(&e.row.key))).collect();
        let template = r.info.template.as_deref().unwrap_or(DEFAULT_TEMPLATE);
        let name = |k: &str| render(template, &r.info.prefix, env, k);
        let mut stamps: BTreeMap<String, String> = entries.iter().map(|e| (name(&e.row.key), stamp(e))).collect();
        // Two keys that are one name at the target (it ignores case): removing one would delete
        // the other's value there. Nothing is pushed until one is renamed or left out.
        if let Some(pair) = folded_pair(&*target, stamps.keys()) {
            return Err(collision(&*target, pair));
        }
        let mut values = BTreeMap::new();
        let mut problems = vec![];
        let mut skipped = BTreeSet::new();
        let mut resolver = Resolver::new(self, project, env, &dek, caller, true, &caller.principal)?;
        resolver.no_dynamic = true;
        // Every entry resolves, values or not: its stamp takes the resolved value's fingerprint,
        // so a change that only comes through a reference is pushed too. A kind that takes no
        // values resolves none.
        for e in entries.iter().filter(|_| reveals) {
            match resolver.entry(e) {
                (v, None) => {
                    let n = name(&e.row.key);
                    if let Some(st) = stamps.get_mut(&n) {
                        st.push(':');
                        st.push_str(&dek.fingerprint(v.expose()));
                    }
                    if target.values() && !target.certificate() {
                        values.insert(n, v);
                    }
                }
                (_, Some(p)) => {
                    problems.push(format!("{}: {p}", e.row.key));
                    // Not pushed: the target keeps what it had, and the key counts as
                    // changed until it resolves.
                    let n = name(&e.row.key);
                    match r.state.get(&n) {
                        Some(old) => stamps.insert(n.clone(), old.clone()),
                        None => stamps.remove(&n),
                    };
                    skipped.insert(n);
                }
            }
        }
        let changed: Vec<String> = stamps.iter().filter(|(n, s)| !skipped.contains(*n) && (force || full || r.state.get(*n) != Some(s))).map(|(n, _)| n.clone()).collect();
        // A name the platform won't take (added since the sync was made): the push says which.
        if let Some(why) = changed.iter().find_map(|n| target.refuses(n)) {
            return Err(Error::BadRequest(why));
        }
        // Gone from roll: deleted at the target, unless the sync keeps removed names (they leave
        // its stamps either way, so a key that comes back is pushed again).
        let removed: Vec<String> = if r.info.keep_removed { vec![] } else { r.state.keys().filter(|n| !stamps.contains_key(*n)).cloned().collect() };
        let mut state = stamps;
        let not_synced = |problems: &[String]| (!problems.is_empty()).then(|| clip(format!("not synced: {}", problems.join("; "))));
        // A certificate's key the resolver refused (a sensitive one) is never pushed, a forced
        // `…/run` included: its private key would leave roll past the refusal.
        let refused = target.certificate() && r.info.keys.as_ref().and_then(|k| k.first()).is_some_and(|k| skipped.contains(&name(k)));
        if (changed.is_empty() && removed.is_empty() && !force) || refused {
            resolver.finish(env)?;
            return Ok(Outcome { digest, state, keys: vec![], summary: String::new(), problems: not_synced(&problems), remote: None, pins: None });
        }
        let (credentials, pins) = self.sync_credentials(&mut resolver, &dek, &all, &creds, r)?;
        // Dynamic links are refused, so nothing is issued; record anything that was.
        resolver.finish(env)?;
        let secret = r.sealed.as_ref().map(|ct| dek.open(&secret_aad(project, &r.info.id), ct)).transpose()?;
        // A certificate kind's key, checked again (its link may have changed since the sync was
        // made), and its credential's parts.
        let cert = match target.certificate() {
            true => Some(self.certificate_parts(project, env, path, r, &entries, &dek)?),
            false => None,
        };
        let (session, cloud_token) = self.sign_in(&*target, r)?;
        let now = self.db.now_ms()?;
        let push = Push {
            sync: &r.info.id,
            project,
            resources: &resources,
            environment: env,
            path,
            digest: &digest,
            at: now,
            values: &values,
            changed: &changed,
            removed: &removed,
            secret: secret.as_ref(),
            credentials: &credentials,
            aws: session.as_ref(),
            cloud_token: cloud_token.as_ref(),
            owned,
            mark,
        };
        let remote = match &cert {
            Some(cert) => Some(target.push_certificate(&r.info.target, &push, cert, r.info.remote_id.as_deref())?),
            None => {
                target.push(&r.info.target, &push)?;
                None
            }
        };
        // The audit log names roll's keys, not the target's names.
        // A removed name's key is gone from the folder: the name stands for it.
        let by_name: BTreeMap<String, &str> = entries.iter().map(|e| (name(&e.row.key), e.row.key.as_str())).collect();
        let key_of = |n: &String| by_name.get(n).map_or_else(|| n.clone(), |k| k.to_string());
        // Names the target has that the sync didn't make: not pushed, like an unresolved key.
        let refused = owned.refused();
        for (n, why) in &refused {
            problems.push(format!("{}: {why}", key_of(n)));
            match r.state.get(n) {
                Some(old) => state.insert(n.clone(), old.clone()),
                None => state.remove(n),
            };
        }
        let changed: Vec<String> = changed.into_iter().filter(|n| !refused.contains_key(n)).collect();
        let summary = match (&remote, target.values()) {
            (Some(remote), _) => format!("pushed {}'s certificate to {} ({remote})", cert.as_ref().map(|c| c.key.as_str()).unwrap_or_default(), r.info.kind),
            (None, true) => format!("pushed {} to {}", crate::write::plural(changed.len(), "value"), r.info.kind),
            (None, false) => format!("told {} about {}", r.info.kind, crate::write::plural(changed.len(), "changed key")),
        };
        let summary = if removed.is_empty() { summary } else { format!("{summary}, removed {}", removed.len()) };
        let keys = changed.iter().chain(&removed).map(key_of).collect();
        Ok(Outcome { digest, state, keys, summary, problems: not_synced(&problems), remote, pins: Some(pins) })
    }

    /// Syncs whose target still holds a key tagged `sensitive` since (pushed before it was), for
    /// health. Names only, of the folders `caller` may read.
    pub(crate) fn sensitive_at_targets(&self, project: &str, caller: &Caller) -> Result<Vec<HeldSensitive>> {
        let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? ORDER BY s.id"), [project], row))?;
        let mut out = vec![];
        for r in rows {
            let (env, path) = (r.info.environment.as_str(), r.info.path.as_str());
            let takes_values = self.syncs.get(&r.info.kind).is_ok_and(|t| t.values());
            if r.state.is_empty() || !takes_values || !caller.allows(Action::Read, &Scope::at(project, env, path)) {
                continue;
            }
            let template = r.info.template.as_deref().unwrap_or(DEFAULT_TEMPLATE);
            let Ok(entries) = self.view(project, env, path, caller, true, Action::Read) else { continue };
            let held: Vec<(String, String)> = entries
                .iter()
                .filter(|e| e.row.owner.is_empty() && names::sensitive(&e.row.tags))
                .map(|e| (e.row.key.clone(), render(template, &r.info.prefix, env, &e.row.key)))
                .filter(|(_, name)| r.state.contains_key(name))
                .collect();
            if !held.is_empty() {
                out.push(HeldSensitive { environment: r.info.environment, path: r.info.path, sync: r.info.id, kind: r.info.kind, held });
            }
        }
        Ok(out)
    }

    /// The platform's own credentials a sync names, resolved, and the version of each it pushes
    /// with (pinned for the next push, `cred_pins`).
    ///
    /// A credential decides where a sync's values go (whose AWS account, which Vercel team, which
    /// CA its TLS trusts), so it's only what whoever may make the sync chose:
    /// - a key of the sync's own environment and folder, set as a value: never imported (another
    ///   project's export included), inherited from a base, or a reference, which whoever writes
    ///   there would choose;
    /// - in the version pinned when the sync was made, edited or resumed (for a sync from before
    ///   pins, or a credential set after it was made, one written before the sync), or one written
    ///   since by a person, token or the operator that may make the sync now ([`Secrets::may_make_sync`]:
    ///   `admin` there), or linked by one (a link's rotations are its linker's choice).
    ///
    /// Any other version (a `write`-only token's, a key-scoped rule's, an answer to a secret
    /// request) could point the sync at its writer's own account: nothing is pushed with it, and
    /// the sync pauses ([`CREDENTIAL_CHANGED`]) until an admin resumes it, which pins what's there.
    fn sync_credentials(&self, resolver: &mut Resolver<'_>, dek: &crate::crypto::Dek, all: &[crate::read::Entry], creds: &[String], r: &Row) -> Result<(BTreeMap<String, Value>, BTreeMap<String, String>)> {
        use crate::read::Source;
        let (project, env, path, kind) = (r.project.as_str(), &r.info.environment, &r.info.path, &r.info.kind);
        let mut credentials = BTreeMap::new();
        let mut pins = BTreeMap::new();
        for k in creds {
            let e = all.iter().find(|e| e.row.key == *k).ok_or_else(|| Error::BadRequest(format!("{k} (the {kind} sync's credential) isn't set in {env}:{path}")))?;
            let from = match &e.source {
                Source::Own => None,
                Source::Import { environment, path, project: Some(p) } => Some(format!("project {p}'s {environment}:{path}, which this folder imports")),
                Source::Import { environment, path, project: None } => Some(format!("{environment}:{path}, which this folder imports")),
                Source::Base { environment } => Some(format!("{environment}, this environment's base")),
            };
            if let Some(from) = from {
                return Err(Error::BadRequest(format!("{k} (the {kind} sync's credential) comes from {from}: a sync's credential is a key of its own environment and folder, so nobody writing elsewhere chooses where it pushes; set {k} in {env}:{path}")));
            }
            if !e.row.references(dek, project).is_empty() {
                return Err(Error::BadRequest(format!("{k} (the {kind} sync's credential) is a reference: a sync's credential is a value set in {env}:{path} itself, so nobody writing where it points chooses where it pushes")));
            }
            let pin = format!("{}:{}", e.row.id, e.row.version);
            let pinned = match r.pins.as_ref().and_then(|p| p.get(k)) {
                Some(p) => *p == pin,
                None => e.row.updated_at <= r.info.created_at,
            };
            let by = if e.row.link.is_some() { &e.row.linked_by } else { &e.row.updated_by };
            if !pinned && !self.may_make_sync(r, by)? {
                return Err(Error::Conflict(CREDENTIAL_CHANGED, format!("{k}, the {kind} sync's credential, was changed by {by}, who may not make this sync (admin on {env}:{path}), so it isn't pushed with")));
            }
            match resolver.entry(e) {
                (v, None) if !v.expose().is_empty() => credentials.insert(k.clone(), v),
                (_, None) => {
                    return Err(Error::BadRequest(format!("{k} (the {kind} sync's credential) is empty in {env}:{path}")));
                }
                (_, Some(p)) => {
                    return Err(Error::BadRequest(format!("{k} (the {kind} sync's credential): {p}")));
                }
            };
            pins.insert(k.clone(), pin);
        }
        Ok((credentials, pins))
    }

    /// Whether `by` (who wrote or linked a credential: `secrets.updated_by`, `linked_by`) may make
    /// sync `r` now: a person, a token or the operator whose access now includes what making it
    /// takes on its folder. roll's own writers (an answer to a secret request, a share's opener)
    /// never are.
    fn may_make_sync(&self, r: &Row, by: &str) -> Result<bool> {
        if by != "operator" && !crate::access::is_person(by) && !by.starts_with("token:") {
            return Ok(false);
        }
        match self.maker_caller(by, &format!("sync:{}", r.info.id)) {
            Ok(c) => Ok(c.allows(self.sync_needs(&r.info.kind), &Scope::at(&r.project, &r.info.environment, &r.info.path))),
            Err(Error::Forbidden(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A sync as the API shows it: a federated one's subject.
    fn shown(&self, project: &str, mut s: SecretSync) -> SecretSync {
        if self.syncs.get(&s.kind).is_ok_and(|t| t.federation(&s.target).is_some()) {
            s.subject = Some(crate::issuer::sync_subject(project, &s.id));
        }
        s
    }

    /// What a sync signs in to its cloud with for one push (or delete), when it keeps no key: its
    /// AWS role's session, or the cloud's token for roll's issuer's. Both only in memory.
    fn sign_in(&self, target: &dyn SyncTarget, r: &Row) -> Result<(Option<crate::aws::Session>, Option<Value>)> {
        let (project, env) = (r.project.as_str(), r.info.environment.as_str());
        let (role, federation) = (target.aws_role(&r.info.target), target.federation(&r.info.target));
        if role.is_some() || federation.is_some() {
            self.keyless_environment(project, env, &r.info.kind)?;
        }
        let session = role.map(|role| self.sync_aws_session(project, &role, &r.info.id)).transpose()?;
        let token = federation.map(|account| self.sync_cloud_token(project, &r.info.id, &account)).transpose()?;
        Ok((session, token))
    }

    /// A sync that signs in as the project (its AWS role, or roll's issuer for its own subject)
    /// pushes from an environment that isn't an untrusted one: code nobody vetted never acts as
    /// the project in a customer's cloud. Asked on create and before every push.
    fn keyless_environment(&self, project: &str, slug: &str, kind: &str) -> Result<()> {
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        if env.kind == envs::Kind::Ephemeral && !env.trusted {
            return Err(Error::BadRequest(format!("{slug} is an untrusted environment: a {kind} sync signing in as the project (a role or roll's issuer) would act in your cloud for code nobody vetted; use a stored key there")));
        }
        Ok(())
    }

    /// A certificate kind's sync, on create and preview: it names one key of its own folder, linked
    /// `managed` to a project CA or a public certificate, with no prefix; its maker may reveal it; and its environment isn't
    /// an untrusted one (code nobody vetted never sends a private key out of roll).
    #[allow(clippy::too_many_arguments)]
    fn certificate_key(&self, project: &str, slug: &str, path: &str, keys: &Option<Vec<String>>, prefix: Option<&str>, kind: &str, caller: &Caller) -> Result<()> {
        let key = match keys.as_deref() {
            Some([key]) => key,
            _ => return Err(Error::BadRequest(format!("a {kind} sync names one key in keys: the one linked to the certificate"))),
        };
        if prefix.is_some_and(|p| !p.is_empty()) {
            return Err(Error::BadRequest(format!("a {kind} sync has no prefix: it pushes a certificate, not names")));
        }
        caller.need(Action::Reveal, &Scope::at(project, slug, path))?;
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        if env.kind == envs::Kind::Ephemeral && !env.trusted {
            return Err(Error::BadRequest(format!("{slug} is an untrusted environment: a {kind} sync would send a private key out of roll from code nobody vetted")));
        }
        let entries = self.view(project, slug, path, caller, true, Action::Reveal)?;
        let e = entries.iter().find(|e| e.row.key == *key && e.row.owner.is_empty()).ok_or_else(|| Error::BadRequest(format!("{key} isn't in {slug}:{path}")))?;
        managed_pki(e, kind)?;
        self.no_sensitive_holder(project, &e.row.id, key, kind)
    }

    /// A certificate sync pushes its key's whole credential, private key included, which every key
    /// linked to the same certificate shares: refused when any of them is `sensitive` (only roll's
    /// runtimes get one, and a sync's target is its maker's). Asked on create and before each push.
    fn no_sensitive_holder(&self, project: &str, secret_id: &str, key: &str, kind: &str) -> Result<()> {
        let holders: Vec<(String, String, String)> = self.db.read(|c| {
            let state: Option<String> = c.query_row("SELECT link_state FROM secrets WHERE id = ?", [secret_id], |x| x.get(0)).optional()?.flatten();
            let Some(credential) = state.and_then(|s| serde_json::from_str::<Json>(&s).ok()).and_then(|s| s.get("credential").and_then(Json::as_str).map(String::from)) else {
                return Ok::<_, Error>(vec![]);
            };
            let rows: Vec<(String, String, String)> = c.query(
                "SELECT key, tags, link_state FROM secrets WHERE project_id = ? AND link_state LIKE ?",
                params![project, format!("%{credential}%")],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
            )?;
            Ok(rows.into_iter().filter(|(_, _, s)| serde_json::from_str::<Json>(s).ok().and_then(|s| s.get("credential").and_then(Json::as_str).map(|c| c == credential)).unwrap_or(false)).collect())
        })?;
        match holders.iter().find(|(_, tags, _)| names::sensitive(&from_json::<Vec<String>>(tags))) {
            Some((other, ..)) if other == key => Err(Error::BadRequest(format!("{key} is sensitive: a {kind} sync would send its private key out of roll, and only roll's runtimes get it"))),
            Some((other, ..)) => Err(Error::BadRequest(format!("{key} shares its certificate's credential with {other}, which is sensitive: a {kind} sync would send that private key out of roll"))),
            None => Ok(()),
        }
    }

    /// The certificate, key and chain of the one key a certificate sync names, opened from its
    /// managed credential.
    fn certificate_parts(&self, project: &str, slug: &str, path: &str, r: &Row, entries: &[&crate::read::Entry], dek: &crate::crypto::Dek) -> Result<Certificate> {
        let key = r.info.keys.as_ref().and_then(|k| k.first()).ok_or_else(|| Error::BadRequest(format!("a {} sync names one key", r.info.kind)))?;
        let e = entries.iter().find(|e| e.row.key == *key).ok_or_else(|| Error::BadRequest(format!("{key} isn't in {slug}:{path} any more: the {} sync has no certificate to push", r.info.kind)))?;
        managed_pki(e, &r.info.kind)?;
        self.no_sensitive_holder(project, &e.row.id, key, &r.info.kind)?;
        let state: Option<String> = self.db.read(|c| c.query_row("SELECT link_state FROM secrets WHERE id = ?", [&e.row.id], |x| x.get(0)).optional())?.flatten();
        let state: Json = state.and_then(|s| serde_json::from_str(&s).ok()).ok_or_else(|| Error::BadRequest(format!("{key} has no certificate yet")))?;
        let mut parts = crate::write::open_parts(dek, project, &state)?;
        let mut part = |name: &str| parts.remove(name).ok_or_else(|| Error::Internal(format!("{key}'s credential has no {name}")));
        let (certificate, private_key) = (part("certificate")?, part("private_key")?);
        let chain = part("ca_chain").or_else(|_| part("ca"))?;
        Ok(Certificate { key: key.clone(), certificate, private_key, chain })
    }
}

/// A sync whose target still holds keys tagged `sensitive` after it pushed them.
pub(crate) struct HeldSensitive {
    pub environment: String,
    pub path: String,
    pub sync: String,
    pub kind: String,
    /// Each key, and its name at the target.
    pub held: Vec<(String, String)>,
}

/// A key a certificate sync pushes: the folder's own, linked `managed` to a project CA or to a
/// publicly trusted certificate (each renewal is a rotation, so it's pushed again).
fn managed_pki(e: &crate::read::Entry, kind: &str) -> Result<()> {
    let ok = e.source == crate::read::Source::Own && e.row.link.as_ref().is_some_and(|l| (l.kind == crate::pki::KIND || l.kind == crate::public_certs::KIND) && l.mode == crate::links::Mode::Managed);
    if !ok {
        return Err(Error::BadRequest(format!("a {kind} sync pushes a key of its own folder linked managed to a project CA (pki) or a public certificate (public_cert): {} isn't one", e.row.key)));
    }
    Ok(())
}

/// A live link's resource changed its credential: the syncs of projects that link it check their
/// digests next (in the transaction that records the change).
pub(crate) fn due_for_source(c: &code_sql::Conn<'_>, kind: &str, r#ref: &str) -> code_sql::Result<usize> {
    // The projects linked to it, by key (link_refs), in the caller's one write.
    let n = c.execute(
        "UPDATE syncs SET checked_at = NULL WHERE checked_at IS NOT NULL AND project_id IN (SELECT project_id FROM link_refs WHERE link_kind = ? AND link_ref = ?)",
        params![kind, r#ref],
    )?;
    if n > 0 { c.wake("roll_secrets_syncs"); }
    Ok(n)
}
