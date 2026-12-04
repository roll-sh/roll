//! A layer cache every node reads (docs/apps/README.md, "A layer cache every node reads"):
//! BuildKit's `type=s3` cache in roll storage, so a project's first build on another node, after
//! a takeover or on a builder made again starts from the layers its earlier builds made anywhere.
//!
//! - One bucket roll owns ([`BUCKET`], in the operator's account), each project under its own
//!   prefix (`<project>/`): blobs and manifests are never shared between projects, so a poisoned
//!   layer can't reach another tenant.
//! - Each build gets a session of its own from roll storage's role sessions: read and write on its
//!   project's prefix only (a session policy), as long as the build may take. BuildKit gets it from
//!   the docker CLI's environment, never argv, a build argument or a log.
//! - A closed environment's builds (a fork's) get none: its code would fill a cache trusted builds
//!   read, and could read layers that trusted builds made with secrets.
//! - A project's cache is bounded ([`LayerCache::evict`]): what no build wrote or touched in
//!   [`KEEP_DAYS`] goes, then past [`DEFAULT_MAX_BYTES`] the layers no recent build used, else all
//!   of it. It goes with the project's last service ([`LayerCache::purge`]), through storage's
//!   own delete path.

use anyhow::Context;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The bucket every project's cache is under, in the operator's account of roll storage.
pub const BUCKET: &str = "roll-apps-build-layers";
/// The role builds' sessions are minted from: write on [`BUCKET`] only, narrowed by each session's
/// policy to one project's prefix.
pub const ROLE: &str = "roll-apps-build-layers";
/// The longest session the role mints (a longer build's cache export fails, and is ignored).
pub const ROLE_MAX_SESSION_S: i64 = 12 * 3600;
/// Days a layer or manifest no build wrote or used is kept.
pub const KEEP_DAYS: i64 = 7;
/// What a project's cache holds at most, as each builder's local one (`maxUsedSpace` 5GB).
pub const DEFAULT_MAX_BYTES: u64 = 5 << 30;
/// Past the bound, layers last used this long before the newest manifest go first: a build
/// touches every layer it exports while it runs, so a recent build's layers are all newer.
const RECENT_BUILD_MS: i64 = 2 * 3_600_000;
/// The most objects one project's listing reads (a bound, not a size: a 5 GB cache of small
/// layers is far below it).
const MAX_LISTED: usize = 200_000;

/// roll storage's control plane (`/v1/storage/…`), as roll's own work in the operator's account:
/// rolld's in-process routes (they reach the metadata's owner on a fleet).
#[async_trait]
pub trait StorageControl: Send + Sync {
    /// `method path` with a JSON body: its status and JSON answer.
    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<(u16, Value)>;
}

/// One build's way into its project's cache: where (as rolld reaches it; the runtime rewrites it
/// for a builder) and a session for that prefix alone.
#[derive(Clone)]
pub struct Grant {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// `<project>/`.
    pub prefix: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant").field("endpoint", &self.endpoint).field("bucket", &self.bucket).field("prefix", &self.prefix).finish_non_exhaustive()
    }
}

impl Grant {
    /// What a build's log must never show.
    pub fn secrets(&self) -> Vec<String> {
        vec![self.secret_access_key.clone(), self.session_token.clone()]
    }
}

/// An object of a project's cache, as listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    pub key: String,
    pub size: u64,
    /// Unix ms.
    pub modified: i64,
}

/// What [`evictions`] decided.
#[derive(Debug, PartialEq)]
pub enum Eviction {
    /// These keys go (manifests first), the rest stays: its bytes.
    Keys(Vec<String>, u64),
    /// Everything under the prefix goes.
    All,
}

pub struct LayerCache {
    control: Arc<dyn StorageControl>,
    endpoint: String,
    max_bytes: u64,
    /// The storage's region, once the bucket and role are known to be there.
    region: tokio::sync::Mutex<Option<String>>,
}

impl LayerCache {
    /// Builds reach roll storage's S3 API at `endpoint` (this node's listener).
    pub fn new(control: Arc<dyn StorageControl>, endpoint: impl Into<String>) -> LayerCache {
        LayerCache { control, endpoint: endpoint.into().trim_end_matches('/').to_string(), max_bytes: DEFAULT_MAX_BYTES, region: tokio::sync::Mutex::new(None) }
    }

    /// Each project's cache bounded at `n` bytes instead of [`DEFAULT_MAX_BYTES`].
    pub fn with_max_bytes(mut self, n: u64) -> LayerCache {
        self.max_bytes = n;
        self
    }

    /// A project's prefix: its id (letters, digits, `_` and `-` only, so no project's is another's
    /// start or a path), then `/`.
    pub fn prefix(project: &str) -> anyhow::Result<String> {
        anyhow::ensure!((1..=64).contains(&project.len()) && project.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'), "{project:?} can't name a cache prefix");
        Ok(format!("{project}/"))
    }

    /// The session policy of `project`'s builds: its objects read and written (a multipart
    /// upload's parts too; BuildKit's touch is a copy onto itself), and listing under its prefix,
    /// so a layer that isn't there is a 404, not a 403. Nothing else in the bucket.
    pub fn policy(project: &str) -> anyhow::Result<Value> {
        let prefix = Self::prefix(project)?;
        Ok(json!({
            "Version": "2012-10-17",
            "Statement": [
                { "Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject", "s3:AbortMultipartUpload", "s3:ListMultipartUploadParts"], "Resource": format!("arn:aws:s3:::{BUCKET}/{prefix}*") },
                { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": format!("arn:aws:s3:::{BUCKET}"), "Condition": { "StringLike": { "s3:prefix": format!("{prefix}*") } } },
            ],
        }))
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<(u16, Value)> {
        self.control.call(method, path, body).await
    }

    /// `method path` that must succeed: its answer. Storage's errors name resources, never a
    /// credential.
    async fn ok(&self, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        let (status, v) = self.call(method, path, body).await?;
        anyhow::ensure!((200..300).contains(&status), "{method} {}: {status} {}", path.split('?').next().unwrap_or(path), v.get("error").and_then(Value::as_str).unwrap_or(""));
        Ok(v)
    }

    /// The bucket and the role there (made once; the bucket must be the operator's own, never
    /// one of the same name in a tenant's account), and the storage's region.
    async fn ready(&self) -> anyhow::Result<String> {
        let mut region = self.region.lock().await;
        if let Some(r) = &*region {
            return Ok(r.clone());
        }
        let info = self.ok("GET", "/v1/storage", None).await?;
        match self.call("GET", &format!("/v1/storage/buckets/{BUCKET}"), None).await? {
            (200, _) => {}
            (404, _) => {
                self.ok("POST", "/v1/storage/buckets", Some(json!({ "name": BUCKET }))).await.context("the layer cache's bucket (its name may be another account's)")?;
            }
            (s, v) => anyhow::bail!("the layer cache's bucket: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
        }
        match self.call("GET", &format!("/v1/storage/roles/{ROLE}"), None).await? {
            (200, _) => {}
            (404, _) => {
                let spec = json!({ "name": ROLE, "description": "roll apps: builds' layer caches, one project's prefix a session", "permission": "write", "buckets": [BUCKET], "max_session_s": ROLE_MAX_SESSION_S });
                self.ok("POST", "/v1/storage/roles", Some(spec)).await.context("the layer cache's role")?;
            }
            (s, v) => anyhow::bail!("the layer cache's role: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
        }
        let r = info.get("region").and_then(Value::as_str).unwrap_or("us-east-1").to_string();
        *region = Some(r.clone());
        Ok(r)
    }

    /// A session for `project`'s prefix alone, lasting `ttl` (at least a minute, at most the
    /// role's [`ROLE_MAX_SESSION_S`]).
    pub async fn grant(&self, project: &str, ttl: Duration) -> anyhow::Result<Grant> {
        let policy = Self::policy(project)?;
        let region = self.ready().await?;
        let duration = (ttl.as_secs() as i64).clamp(60, ROLE_MAX_SESSION_S);
        let body = json!({ "session_name": "roll-apps-build", "duration_s": duration, "policy": policy, "source_identity": project });
        let s = self.ok("POST", &format!("/v1/storage/roles/{ROLE}/sessions"), Some(body)).await.context("a session for the layer cache")?;
        let field = |k: &str| s.get(k).and_then(Value::as_str).map(str::to_string).ok_or_else(|| anyhow::anyhow!("the layer cache's session has no {k}"));
        Ok(Grant {
            endpoint: self.endpoint.clone(),
            region,
            bucket: BUCKET.to_string(),
            prefix: Self::prefix(project)?,
            access_key_id: field("access_key_id")?,
            secret_access_key: field("secret_access_key")?,
            session_token: field("session_token")?,
        })
    }

    /// Everything under `project`'s prefix (at most [`MAX_LISTED`]).
    pub async fn objects(&self, project: &str) -> anyhow::Result<Vec<Object>> {
        let prefix = Self::prefix(project)?;
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut path = format!("/v1/storage/buckets/{BUCKET}/objects?limit=1000&prefix={}", enc(&prefix));
            if let Some(c) = &cursor {
                path.push_str(&format!("&cursor={}", enc(c)));
            }
            let page = match self.call("GET", &path, None).await? {
                (404, _) => return Ok(Vec::new()),
                (s, v) if !(200..300).contains(&s) => anyhow::bail!("listing the layer cache: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
                (_, v) => v,
            };
            for o in page.get("objects").and_then(Value::as_array).into_iter().flatten() {
                if let (Some(key), Some(size), Some(modified)) = (o.get("key").and_then(Value::as_str), o.get("size").and_then(Value::as_u64), o.get("last_modified").and_then(Value::as_i64)) {
                    out.push(Object { key: key.to_string(), size, modified });
                }
            }
            cursor = page.get("next_cursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string);
            if cursor.is_none() || out.len() >= MAX_LISTED {
                return Ok(out);
            }
        }
    }

    /// The projects with a prefix in the bucket.
    pub async fn projects(&self) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut path = format!("/v1/storage/buckets/{BUCKET}/objects?limit=1000&delimiter=%2F");
            if let Some(c) = &cursor {
                path.push_str(&format!("&cursor={}", enc(c)));
            }
            let page = match self.call("GET", &path, None).await? {
                (404, _) => return Ok(Vec::new()),
                (s, v) if !(200..300).contains(&s) => anyhow::bail!("listing the layer cache: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
                (_, v) => v,
            };
            out.extend(page.get("prefixes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter_map(|p| p.strip_suffix('/')).map(str::to_string));
            cursor = page.get("next_cursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string);
            if cursor.is_none() || out.len() >= MAX_LISTED {
                return Ok(out);
            }
        }
    }

    /// `project`'s cache brought within its bounds ([`evictions`]): the bytes it holds after.
    pub async fn evict(&self, project: &str, now: i64) -> anyhow::Result<u64> {
        let objects = self.objects(project).await?;
        match evictions(&objects, now, KEEP_DAYS * 86_400_000, self.max_bytes) {
            Eviction::All => {
                self.purge(project).await?;
                Ok(0)
            }
            Eviction::Keys(keys, left) => {
                for chunk in keys.chunks(1000) {
                    self.ok("POST", &format!("/v1/storage/buckets/{BUCKET}/delete"), Some(json!({ "keys": chunk }))).await?;
                }
                Ok(left)
            }
        }
    }

    /// Everything under `project`'s prefix deleted (its last service gone).
    pub async fn purge(&self, project: &str) -> anyhow::Result<()> {
        let prefix = Self::prefix(project)?;
        match self.call("POST", &format!("/v1/storage/buckets/{BUCKET}/delete"), Some(json!({ "prefix": prefix }))).await? {
            (404, _) => Ok(()),
            (s, _) if (200..300).contains(&s) => Ok(()),
            (s, v) => anyhow::bail!("emptying the layer cache: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
        }
    }
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Whether `key` is one of BuildKit's manifests (`<prefix>manifests/<name>`), which name layers.
fn manifest(key: &str) -> bool {
    key.split_once('/').is_some_and(|(_, rest)| rest.starts_with("manifests/"))
}

/// What a project's cache loses at `now`: what's older than `keep` (no build wrote or touched it:
/// BuildKit touches each layer it exports), then, past `max` bytes, everything older than the
/// newest manifest's build ([`RECENT_BUILD_MS`]), else all of it. Manifests go before layers, so
/// a build that reads one while the rest goes finds its layers or no manifest at all.
pub fn evictions(objects: &[Object], now: i64, keep: i64, max: u64) -> Eviction {
    let mut gone: Vec<&Object> = objects.iter().filter(|o| o.modified < now - keep).collect();
    let mut left: Vec<&Object> = objects.iter().filter(|o| o.modified >= now - keep).collect();
    let bytes = |v: &[&Object]| v.iter().map(|o| o.size).sum::<u64>();
    if bytes(&left) > max {
        let Some(newest) = left.iter().filter(|o| manifest(&o.key)).map(|o| o.modified).max() else { return Eviction::All };
        let (old, recent): (Vec<&Object>, Vec<&Object>) = left.into_iter().partition(|o| o.modified < newest - RECENT_BUILD_MS);
        if bytes(&recent) > max {
            return Eviction::All;
        }
        gone.extend(old);
        left = recent;
    }
    gone.sort_by_key(|o| !manifest(&o.key));
    Eviction::Keys(gone.into_iter().map(|o| o.key.clone()).collect(), bytes(&left))
}

impl crate::Apps {
    /// Each project's layer cache within its bounds, and metered (`stored_gb_hours`, as `layers`,
    /// shared by its services, each hour once): on the node that owns the project's first service,
    /// so a fleet lists each project once an hour. A project with no service left (its purge
    /// failed, or happened while storage was down) is emptied.
    pub(crate) async fn layer_cache_pass(self: &std::sync::Arc<Self>, services: &[crate::store::ServiceRow], now: i64) {
        let Some(cache) = self.layer_cache.get().cloned() else { return };
        let projects = match cache.projects().await {
            Ok(p) => p,
            Err(e) => return tracing::warn!(error = %e, "apps: the layer cache couldn't be listed"),
        };
        let Ok((deleted, envs)) = self.db(|s| Ok((s.deleted_services(None)?, s.all_environments()?))).await else { return };
        for project in projects {
            let mut ours: Vec<&crate::store::ServiceRow> = services.iter().filter(|s| s.project == project).collect();
            ours.sort_by(|a, b| a.id.cmp(&b.id));
            let Some(first) = ours.first() else {
                if !deleted.iter().any(|(s, _)| s.project == project)
                    && let Err(e) = cache.purge(&project).await
                {
                    tracing::warn!(project, error = %e, "apps: a gone project's layer cache couldn't be emptied");
                }
                continue;
            };
            if !self.owns(&first.id) {
                continue;
            }
            let bytes = match cache.evict(&project, now).await {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(project, error = %e, "apps: the project's layer cache couldn't be bounded");
                    continue;
                }
            };
            if bytes == 0 {
                continue;
            }
            let share = bytes as f64 / 1e9 / ours.len() as f64;
            for svc in ours {
                // The service's lasting environment, else any.
                let mut its: Vec<&crate::store::EnvRow> = envs.iter().filter(|e| e.service == svc.id).collect();
                its.sort_by_key(|e| e.ephemeral);
                let Some(env) = its.first() else { continue };
                let (sid, e) = (svc.id.clone(), env.name.clone());
                let _ = self.db(move |s| s.meter_stored(&sid, &e, "layers", now / 3_600_000, share)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(key: &str, size: u64, modified: i64) -> Object {
        Object { key: key.into(), size, modified }
    }

    #[test]
    fn a_prefix_is_one_projects_alone() {
        assert_eq!(LayerCache::prefix("prj_abc").unwrap(), "prj_abc/");
        for bad in ["", "prj/a", "..", "prj_a*", "a b", &"a".repeat(65)] {
            assert!(LayerCache::prefix(bad).is_err(), "{bad}");
        }
        let p = LayerCache::policy("prj_a").unwrap().to_string();
        assert!(p.contains("roll-apps-build-layers/prj_a/*") && p.contains(r#""s3:prefix":"prj_a/*""#), "{p}");
    }

    #[test]
    fn eviction_goes_by_age_then_by_size_manifests_first() {
        let day = 86_400_000;
        let now = 100 * day;
        let keep = 7 * day;
        // Within bounds: only what's past a week goes, its manifest first.
        let objects = [o("p/blobs/sha256:a", 10, now - 8 * day), o("p/manifests/svc", 1, now - 8 * day), o("p/blobs/sha256:b", 10, now - day), o("p/manifests/svc.pv-1", 1, now - day)];
        assert_eq!(evictions(&objects, now, keep, 100), Eviction::Keys(vec!["p/manifests/svc".into(), "p/blobs/sha256:a".into()], 11));
        // Over the bound: layers older than the newest build go too.
        let objects = [o("p/blobs/sha256:old", 60, now - 3 * day), o("p/manifests/old", 1, now - 3 * day), o("p/blobs/sha256:new", 30, now - 60_000), o("p/manifests/new", 1, now)];
        assert_eq!(evictions(&objects, now, keep, 50), Eviction::Keys(vec!["p/manifests/old".into(), "p/blobs/sha256:old".into()], 31));
        // The newest build alone past it, or no manifest at all: everything.
        assert_eq!(evictions(&objects, now, keep, 20), Eviction::All);
        assert_eq!(evictions(&[o("p/blobs/sha256:x", 60, now)], now, keep, 50), Eviction::All);
        assert_eq!(evictions(&[], now, keep, 50), Eviction::Keys(Vec::new(), 0));
    }
}
