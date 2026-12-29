//! roll packages: an OCI registry under roll code's owners (docs/packages/README.md; the HTTP
//! contract is docs/packages/http-api.md).
//!
//! - The store is one `code_sql` database ([`schema`]); blobs and upload parts are objects in
//!   `pg_storage::Objects` under `packages/b/`, one object per blob, never rewritten.
//! - `/v2` ([`registry`]) is the OCI Distribution API with Docker's token authentication;
//!   `/v1/packages` ([`api`]) is the dashboard's, `roll packages`' and MCP's.
//! - Who an owner, a caller and a repo are come through [`Owners`] and [`Credentials`], which
//!   rolld implements; nothing about a caller is ever cached.
//! - Garbage collection, retention, the trash and metering are [`jobs`], run on one node.

pub mod api;
pub mod fake;
pub mod jobs;
mod meter;
pub mod owners;
pub mod registry;
pub mod schema;
mod store;
mod uploads;

pub use owners::{Caller, Credentials, Identity, Meter, OwnerInfo, Owners, Perm, RepoInfo, Subject};
pub use store::PackageRow;

use parking_lot::RwLock;
use std::sync::Arc;

/// Registry tokens and capabilities start with this (checksummed: `roll_auth::credentials`).
pub const TOKEN_PREFIX: &str = "rlpk_";
/// The token an anonymous caller gets: it stands for nobody and is stored nowhere.
pub const ANONYMOUS_TOKEN: &str = "rlpk_anonymous";
/// Registry tokens live this long (roll apps' pull logins an hour).
pub const TOKEN_SECONDS: i64 = 300;
pub const APP_TOKEN_SECONDS: i64 = 3600;
/// A blob redirect's capability.
pub const BLOB_CAPABILITY_SECONDS: i64 = 600;
/// An upload untouched this long is dropped.
pub const UPLOAD_IDLE_MS: i64 = 24 * 3600 * 1000;
/// The trash keeps a package this long.
pub const TRASH_DAYS: i64 = 7;
/// Quarantine before an unreferenced blob (or an unreferenced link) goes.
pub const QUARANTINE_MS: i64 = 24 * 3600 * 1000;
pub const MAX_PARTS: i64 = 10_000;

#[derive(Clone, Debug)]
pub struct Config {
    /// `ROLL_PACKAGES_URL`: what image names start with, and where the realm is.
    pub url: String,
    /// `ROLL_PACKAGES_DATA_URL`: where uploads and big reads go (a capability in the URL).
    pub data_url: Option<String>,
    /// The dashboard's URL (`ROLL_WEB_URL`): a version's `org.opencontainers.image.source` names a
    /// repo there.
    pub web_url: String,
    /// `ROLL_PACKAGES_MAX_BLOB_BYTES`.
    pub max_blob_bytes: u64,
    /// `ROLL_PACKAGES_MAX_UPLOADS`: open uploads an owner.
    pub max_uploads: i64,
    /// `ROLL_PACKAGES_ANON_RATE`: anonymous manifest requests an address a minute.
    pub anon_rate: u32,
    /// `ROLL_PACKAGES_MINT_RATE`: registry tokens a credential mints a minute (registry clients
    /// keep theirs for its five minutes; a client that asks before every request needs more).
    pub mint_rate: u32,
}

impl Config {
    pub fn new(url: &str, web_url: &str) -> Config {
        Config { url: url.trim_end_matches('/').to_string(), data_url: None, web_url: web_url.trim_end_matches('/').to_string(), max_blob_bytes: 10 << 30, max_uploads: 200, anon_rate: 600, mint_rate: 60 }
    }

    /// What image names start with: the URL's host and port.
    pub fn host(&self) -> String {
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, r)| r);
        rest.split('/').next().unwrap_or(rest).to_string()
    }

    pub fn realm(&self) -> String {
        format!("{}/v2/token", self.url)
    }
}

/// Called after a tag moves: `(full name, tag, digest)` (roll apps follows tags with it).
pub type TagHook = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

pub struct Packages {
    pub config: Config,
    pub db: code_sql::Db,
    pub objects: pg_storage::Objects,
    pub owners: Arc<dyn Owners>,
    pub credentials: Arc<dyn Credentials>,
    meter: RwLock<Option<Arc<dyn Meter>>>,
    pub(crate) counters: meter::Counters,
    pub(crate) limits: meter::Limits,
    tag_hooks: RwLock<Vec<TagHook>>,
    /// The clock, settable in tests.
    clock: RwLock<Option<i64>>,
}

impl Packages {
    /// Open over `db` (its schema made) and `objects`.
    pub fn open(config: Config, db: code_sql::Db, objects: pg_storage::Objects, owners: Arc<dyn Owners>, credentials: Arc<dyn Credentials>) -> anyhow::Result<Arc<Packages>> {
        db.ensure_schema(schema::DDL)?;
        Ok(Arc::new(Packages { config, db, objects, owners, credentials, meter: RwLock::new(None), counters: Default::default(), limits: Default::default(), tag_hooks: RwLock::new(Vec::new()), clock: RwLock::new(None) }))
    }

    /// Billing, when it's on.
    pub fn set_meter(&self, m: Arc<dyn Meter>) {
        *self.meter.write() = Some(m);
    }

    pub(crate) fn meter(&self) -> Option<Arc<dyn Meter>> {
        self.meter.read().clone()
    }

    pub fn on_tag(&self, hook: TagHook) {
        self.tag_hooks.write().push(hook);
    }

    pub(crate) fn tagged(&self, full_name: &str, tag: &str, digest: &str) {
        for h in self.tag_hooks.read().iter() {
            h(full_name, tag, digest);
        }
    }

    pub fn now(&self) -> i64 {
        self.clock.read().unwrap_or_else(code_sql::now_ms)
    }

    /// Tests move the clock (GC, retention, metering).
    pub fn set_now(&self, ms: Option<i64>) {
        *self.clock.write() = ms;
    }

    /// Both routers.
    pub fn router(self: &Arc<Self>) -> axum::Router {
        registry::router(self.clone()).merge(api::router(self.clone()))
    }

    /// A package's full name as rules name it (`acme/shop/web`, lowercase), when it exists (in the
    /// trash too): roll-access's resolver for kind `package`. `None`: no such package (404).
    pub fn full_name_of(&self, name: &str) -> anyhow::Result<Option<String>> {
        let name = name.to_ascii_lowercase();
        let Some((owner, rest)) = name.split_once('/') else { return Ok(None) };
        let Some(o) = self.owners.owner(owner).map_err(|e| anyhow::anyhow!("{e}"))? else { return Ok(None) };
        Ok(self.db.read(|c| store::package(c, &o.id, rest))?.map(|p| format!("{}/{}", o.name, p.name)))
    }

    /// How many packages an owner holds, the trash's included (an org holding any can't be
    /// deleted).
    pub fn count_of_owner(&self, owner_id: &str) -> anyhow::Result<i64> {
        Ok(self.db.read(|c| c.query_row("SELECT COUNT(*) FROM packages WHERE owner_id = ?", [owner_id], |r| r.get::<_, i64>(0)))?)
    }

    /// What a caller may do to an owner's packages now.
    pub(crate) async fn perm(&self, caller: &Caller, owner_id: &str) -> Result<Perm, String> {
        self.owners.permission(&caller.subject, owner_id).await
    }

    /// Whether a package is public now (following its repo's visibility when it does).
    pub(crate) fn public(&self, p: &PackageRow) -> bool {
        self.effective_visibility(p) == "public"
    }

    pub(crate) fn effective_visibility(&self, p: &PackageRow) -> &'static str {
        if p.follows_repo
            && let Some(repo) = &p.repo_id
        {
            return match self.owners.repo_by_id(repo) {
                Ok(Some(r)) if r.public && r.owner_id == p.owner_id => "public",
                _ => "private",
            };
        }
        if p.visibility == "public" { "public" } else { "private" }
    }

    /// May `caller` do `action` to package `full_name` (of owner `owner_id`; `p` when it exists)?
    /// The owner's permission, a public package's read for anyone, and a grant's rules on top.
    pub(crate) async fn may(&self, caller: &Caller, owner_id: &str, full_name: &str, p: Option<&PackageRow>, action: roll_auth::scope::Action) -> Result<bool, String> {
        let public = match p {
            Some(p) => self.public_now(p),
            None => false,
        };
        if action == roll_auth::scope::Action::Read && public {
            return Ok(true);
        }
        let perm = self.perm(caller, owner_id).await?;
        Ok(self.may_with(caller, perm, full_name, p, action))
    }

    /// [`Packages::may`] with the caller's permission on the owner already asked.
    pub(crate) fn may_with(&self, caller: &Caller, perm: Perm, full_name: &str, p: Option<&PackageRow>, action: roll_auth::scope::Action) -> bool {
        use roll_auth::scope::Action as A;
        if action == A::Read && p.is_some_and(|p| self.public_now(p)) {
            return true;
        }
        let need = match action {
            A::Read => Perm::Read,
            A::Write => Perm::Write,
            _ => Perm::Admin,
        };
        perm >= need && grant_allows(caller, full_name, action)
    }

    /// Published, not in the trash, and public now.
    pub(crate) fn public_now(&self, p: &PackageRow) -> bool {
        p.deleted_at.is_none() && p.published_at.is_some() && self.public(p)
    }

    /// The registry token or capability store's hash of a secret.
    pub(crate) fn hash(secret: &str) -> String {
        use roll_crypto::sha2::Digest;
        hex::encode(roll_crypto::sha2::Sha256::digest(secret.as_bytes()))
    }
}

/// What a caller's grant (if any) says about `action` on `full_name`: only `allow` counts (a
/// registry client can't wait for a person to approve).
pub(crate) fn grant_allows(caller: &Caller, full_name: &str, action: roll_auth::scope::Action) -> bool {
    match &caller.grant {
        None => true,
        Some(g) => g.allows(&package_resource(full_name), action) == roll_auth::scope::Outcome::Allow,
    }
}

/// A package as roll-access's rules name it.
pub fn package_resource(full_name: &str) -> roll_auth::scope::Resource {
    roll_auth::scope::Resource { product: "packages".into(), id: Some(full_name.to_string()), ..Default::default() }
}

/// `prefix` and random lowercase base32.
pub(crate) fn new_id(prefix: &str, n: usize) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = vec![0u8; n];
    roll_crypto::random(&mut b);
    format!("{prefix}{}", b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect::<String>())
}

/// A fresh blob object key: `packages/b/<12 hex of ms><20 hex random>`, so its age is in its name.
pub(crate) fn new_blob_key(now: i64) -> String {
    let mut b = [0u8; 10];
    roll_crypto::random(&mut b);
    format!("{BLOB_PREFIX}{:012x}{}", now.max(0), hex::encode(b))
}

pub(crate) const BLOB_PREFIX: &str = "packages/b/";

/// When an object under [`BLOB_PREFIX`] was made, from its key.
pub(crate) fn blob_key_ms(key: &str) -> Option<i64> {
    let rest = key.rsplit('/').next()?;
    i64::from_str_radix(rest.get(..12)?, 16).ok()
}

/// `YYYY-MM-DD` of a time, UTC.
pub(crate) fn day_of(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%d").to_string()
}

pub(crate) fn hour_of(ms: i64) -> i64 {
    ms - ms.rem_euclid(3_600_000)
}
