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
//! - A project's cache is bounded ([`LayerCache::evict`], [`evictions`]): what no build wrote or
//!   touched in [`KEEP_DAYS`] goes, then past [`DEFAULT_MAX_BYTES`] previews' manifests, then
//!   lasting environments', each with the layers no manifest left names. A manifest a build may
//!   be reading (written or touched within a build's longest run, or one a build in progress
//!   imports) stays, with every layer it names. It goes with the project's last service
//!   ([`LayerCache::purge`]), through storage's own delete path.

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
/// The largest manifest read to learn the layers it names; a larger one is taken to name every
/// layer touched within a build's run of its writing.
const MAX_MANIFEST_BYTES: u64 = 32 << 20;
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

/// What [`evictions`] decided: these keys go (manifests first), the rest stays.
#[derive(Debug, PartialEq)]
pub struct Eviction {
    pub keys: Vec<String>,
    /// The bytes left.
    pub left: u64,
}

/// What a project's builds use of its cache now, by manifest name (`<service>.<env>`,
/// `<service>`: [`crate::deploy::layer_manifests`]).
#[derive(Clone, Debug, Default)]
pub struct Use {
    /// Manifests a build in progress (or queued) imports: it may be reading their layers.
    pub reading: std::collections::BTreeSet<String>,
    /// Manifests of lasting environments; every other one (a preview's, a gone environment's)
    /// goes first under pressure.
    pub lasting: std::collections::BTreeSet<String>,
    /// A build's longest run (ms): what was written or touched within it may be a running
    /// build's, and a build touches every layer it names within its run.
    pub hold: i64,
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

    /// Everything under `project`'s prefix (at most [`MAX_LISTED`]), and whether there's more.
    pub async fn objects(&self, project: &str) -> anyhow::Result<(Vec<Object>, bool)> {
        self.listed(&Self::prefix(project)?).await
    }

    /// Everything under `prefix` (at most [`MAX_LISTED`]), and whether there's more.
    async fn listed(&self, prefix: &str) -> anyhow::Result<(Vec<Object>, bool)> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let (page, next) = self.page(prefix, cursor.as_deref()).await?;
            out.extend(page);
            cursor = next;
            if cursor.is_none() || out.len() >= MAX_LISTED {
                return Ok((out, cursor.is_some()));
            }
        }
    }

    /// One page (1,000 at most) of the objects under `prefix` after `cursor`, and the next
    /// page's cursor. Nothing when the bucket doesn't exist yet.
    async fn page(&self, prefix: &str, cursor: Option<&str>) -> anyhow::Result<(Vec<Object>, Option<String>)> {
        let mut path = format!("/v1/storage/buckets/{BUCKET}/objects?limit=1000&prefix={}", enc(prefix));
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", enc(c)));
        }
        let page = match self.call("GET", &path, None).await? {
            (404, _) => return Ok((Vec::new(), None)),
            (s, v) if !(200..300).contains(&s) => anyhow::bail!("listing the layer cache: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
            (_, v) => v,
        };
        let objects = page
            .get("objects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|o| Some(Object { key: o.get("key")?.as_str()?.to_string(), size: o.get("size")?.as_u64()?, modified: o.get("last_modified")?.as_i64()? }))
            .collect();
        Ok((objects, page.get("next_cursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string)))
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

    /// `project`'s cache brought within its bounds ([`evictions`]), reading the manifests that
    /// may stay to learn the layers they name: the bytes it holds after. One past
    /// [`MAX_LISTED`] objects goes by [`LayerCache::evict_paged`].
    pub async fn evict(&self, project: &str, now: i64, uses: &Use) -> anyhow::Result<u64> {
        let (objects, more) = self.objects(project).await?;
        if more {
            return self.evict_paged(project, now, uses).await;
        }
        let named = self.named(project, &objects, now, uses).await?;
        let Eviction { keys, left } = evictions(&objects, &named, now, KEEP_DAYS * 86_400_000, self.max_bytes, uses);
        self.delete(&keys).await?;
        Ok(left)
    }

    /// The layers each manifest of `objects` that may stay names ([`evictions`]' `named`).
    async fn named(&self, project: &str, objects: &[Object], now: i64, uses: &Use) -> anyhow::Result<std::collections::HashMap<String, Option<Vec<String>>>> {
        let keep = KEEP_DAYS * 86_400_000;
        let mut named = std::collections::HashMap::new();
        for m in objects.iter().filter(|o| manifest(&o.key) && (o.modified >= now - keep.max(uses.hold) || uses.reading.contains(manifest_name(&o.key)))) {
            named.insert(m.key.clone(), self.manifest_layers(project, m).await?);
        }
        Ok(named)
    }

    async fn delete(&self, keys: &[String]) -> anyhow::Result<()> {
        for chunk in keys.chunks(1000) {
            self.ok("POST", &format!("/v1/storage/buckets/{BUCKET}/delete"), Some(json!({ "keys": chunk }))).await?;
        }
        Ok(())
    }

    /// [`LayerCache::evict`] for a cache too large to list at once. Its manifests are listed on
    /// their own (`manifests/`: one per environment and preview), so what they name is known
    /// whole; those [`evictions`] lets go go first. Then `blobs/` a page at a time: a layer no
    /// manifest left names and nobody touched within [`KEEP_DAYS`] goes; past the bound, a second
    /// pass takes the ones untouched within a build's run too. Manifests themselves go only by
    /// age here: dropping them by size needs every layer's size at once.
    async fn evict_paged(&self, project: &str, now: i64, uses: &Use) -> anyhow::Result<u64> {
        let prefix = Self::prefix(project)?;
        let (manifests, more) = self.listed(&format!("{prefix}manifests/")).await?;
        if more {
            tracing::warn!(project, listed = manifests.len(), "apps: the project's layer cache has more manifests than a pass lists: nothing is evicted from it");
            return Ok(manifests.iter().map(|o| o.size).sum());
        }
        let keep = KEEP_DAYS * 86_400_000;
        let named = self.named(project, &manifests, now, uses).await?;
        let gone = evictions(&manifests, &named, now, keep, u64::MAX, uses).keys;
        self.delete(&gone).await?;
        let kept: Vec<&Object> = manifests.iter().filter(|m| !gone.contains(&m.key)).collect();
        let wanted: std::collections::HashSet<&str> = kept.iter().filter_map(|m| named.get(&m.key)?.as_ref()).flatten().map(String::as_str).collect();
        // One that can't be read names every layer touched since its build began.
        let since = kept.iter().filter(|m| !matches!(named.get(&m.key), Some(Some(_)))).map(|m| m.modified - uses.hold).min();
        // The layers left after taking those nobody named or touched since `after`: their bytes.
        let pass = async |after: i64| -> anyhow::Result<u64> {
            let (mut left, mut cursor) = (0u64, None);
            loop {
                let (page, next) = self.page(&format!("{prefix}blobs/"), cursor.as_deref()).await?;
                let (keeping, going): (Vec<Object>, Vec<Object>) = page.into_iter().partition(|l| wanted.contains(l.key.as_str()) || since.is_some_and(|t| l.modified >= t) || l.modified >= after);
                self.delete(&going.into_iter().map(|l| l.key).collect::<Vec<_>>()).await?;
                left += keeping.iter().map(|l| l.size).sum::<u64>();
                match next {
                    Some(n) => cursor = Some(n),
                    None => return Ok(left),
                }
            }
        };
        let manifest_bytes = kept.iter().map(|m| m.size).sum::<u64>();
        let mut bytes = manifest_bytes + pass(now - keep).await?;
        if bytes > self.max_bytes {
            bytes = manifest_bytes + pass(now - uses.hold).await?;
        }
        if bytes > self.max_bytes {
            tracing::warn!(project, bytes, "apps: the project's layer cache is past its bound with every layer a manifest names: its manifests go by age only at this size");
        }
        Ok(bytes)
    }

    /// The layers manifest `m` names (`<prefix>blobs/<digest>`), or None when it can't be read
    /// as BuildKit's cache config (too large, or another format).
    async fn manifest_layers(&self, project: &str, m: &Object) -> anyhow::Result<Option<Vec<String>>> {
        if m.size > MAX_MANIFEST_BYTES {
            return Ok(None);
        }
        let prefix = Self::prefix(project)?;
        let v = match self.call("GET", &format!("/v1/storage/buckets/{BUCKET}/download?key={}", enc(&m.key)), None).await? {
            // Gone meanwhile: it names nothing.
            (404, _) => return Ok(Some(Vec::new())),
            (s, v) if !(200..300).contains(&s) => anyhow::bail!("reading a layer cache manifest: {s} {}", v.get("error").and_then(Value::as_str).unwrap_or("")),
            (_, v) => v,
        };
        let Some(layers) = v.get("layers").and_then(Value::as_array) else { return Ok(None) };
        Ok(layers.iter().map(|l| l.get("blob").and_then(Value::as_str).map(|d| format!("{prefix}blobs/{d}"))).collect())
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

/// The manifest's name (after `manifests/`).
fn manifest_name(key: &str) -> &str {
    key.split_once("/manifests/").map_or("", |(_, n)| n)
}

/// What a project's cache loses at `now`, given the layers each manifest still within reach
/// names (`named`; None: it couldn't be read, so it's taken to name every layer touched within
/// [`Use::hold`] before it was written, as its build touched each one it names).
///
/// 1. What no build wrote or touched within `keep` goes.
/// 2. Past `max` bytes: layers no manifest names (left by older versions of them), then
///    previews' manifests, then lasting environments', oldest first, each with the layers no
///    other manifest left names.
///
/// What a build may be reading never goes: a manifest written or touched within [`Use::hold`]
/// or one a build in progress imports ([`Use::reading`]), every layer it names, and every layer
/// touched within [`Use::hold`] (a running build's, its manifest not written yet). So the cache
/// can stay over `max` until those builds end. Manifests go before layers, so a build that reads
/// one while the rest goes finds its layers or no manifest at all.
pub fn evictions(objects: &[Object], named: &std::collections::HashMap<String, Option<Vec<String>>>, now: i64, keep: i64, max: u64, uses: &Use) -> Eviction {
    use std::collections::HashSet;
    let recent = |o: &Object| o.modified >= now - uses.hold;
    let held = |m: &Object| recent(m) || uses.reading.contains(manifest_name(&m.key));
    let (manifests, layers): (Vec<&Object>, Vec<&Object>) = objects.iter().partition(|o| manifest(&o.key));
    // The layers each manifest names.
    let names = |m: &Object| -> HashSet<&str> {
        match named.get(&m.key) {
            Some(Some(keys)) => keys.iter().map(String::as_str).collect(),
            _ => layers.iter().filter(|l| l.modified >= m.modified - uses.hold).map(|l| l.key.as_str()).collect(),
        }
    };
    let mut kept: Vec<&Object> = manifests.iter().copied().filter(|m| held(m) || m.modified >= now - keep).collect();
    let mut gone: Vec<&Object> = manifests.iter().copied().filter(|m| !kept.iter().any(|k| k.key == m.key)).collect();
    // A layer stays while a kept manifest names it or it was touched recently enough.
    let layers_left = |kept: &[&Object], recent_enough: &dyn Fn(&Object) -> bool| -> Vec<&Object> {
        let wanted: HashSet<&str> = kept.iter().flat_map(|m| names(m)).collect();
        layers.iter().copied().filter(|l| wanted.contains(l.key.as_str()) || recent_enough(l)).collect()
    };
    let bytes = |kept: &[&Object], ls: &[&Object]| kept.iter().chain(ls).map(|o| o.size).sum::<u64>();
    let mut left = layers_left(&kept, &|l: &Object| l.modified >= now - keep);
    if bytes(&kept, &left) > max {
        // Layers no manifest names go first; then manifests, previews' before lasting ones'.
        left = layers_left(&kept, &recent);
        let mut order: Vec<&Object> = kept.iter().copied().filter(|m| !held(m)).collect();
        order.sort_by_key(|m| (uses.lasting.contains(manifest_name(&m.key)), m.modified));
        for m in order {
            if bytes(&kept, &left) <= max {
                break;
            }
            kept.retain(|k| k.key != m.key);
            gone.push(m);
            left = layers_left(&kept, &recent);
        }
    }
    let staying: HashSet<&str> = left.iter().map(|l| l.key.as_str()).collect();
    let mut keys: Vec<String> = gone.iter().map(|m| m.key.clone()).collect();
    keys.extend(layers.iter().filter(|l| !staying.contains(l.key.as_str())).map(|l| l.key.clone()));
    Eviction { keys, left: bytes(&kept, &left) }
}

/// A build's longest read of its cache (ms): its session lasts its timeout plus 15 minutes
/// (`deploy.rs`), so no build reads longer.
fn build_hold(timeout: Duration) -> i64 {
    (timeout + Duration::from_secs(15 * 60)).as_millis() as i64
}

impl crate::Apps {
    /// What the project's builds use of its cache ([`Use`]): the manifests its builds in progress
    /// import, and its lasting environments'.
    async fn layer_uses(self: &std::sync::Arc<Self>, services: &[&crate::store::ServiceRow], envs: &[crate::store::EnvRow]) -> crate::Result<Use> {
        let mut uses = Use { hold: build_hold(self.cfg.build_timeout), ..Use::default() };
        for svc in services {
            let ephemeral = |env: &str| envs.iter().find(|e| e.service == svc.id && e.name == env).is_none_or(|e| e.ephemeral);
            for e in envs.iter().filter(|e| e.service == svc.id && !e.ephemeral) {
                uses.lasting.extend(crate::deploy::layer_manifests(&svc.id, &e.name, false).0);
            }
            let id = svc.id.clone();
            for d in self.db(move |s| s.pending_deployments(&id)).await? {
                uses.reading.extend(crate::deploy::layer_manifests(&svc.id, &d.environment, ephemeral(&d.environment)).0);
            }
        }
        Ok(uses)
    }

    /// Whether `project`'s cache is a gone project's, asked again just before it's emptied: the
    /// pass's list of services was read before it, so a project made since (its first build
    /// writing layers now) isn't in it. Nothing written within a build's run is a gone project's.
    async fn layer_cache_gone(self: &std::sync::Arc<Self>, cache: &LayerCache, project: &str, now: i64) -> bool {
        let p = project.to_string();
        let Ok(services) = self.db(move |s| s.services(Some(&p))).await else { return false };
        if !services.is_empty() {
            return false;
        }
        let hold = build_hold(self.cfg.build_timeout);
        matches!(cache.objects(project).await, Ok((objects, _)) if !objects.iter().any(|o| o.modified >= now - hold))
    }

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
                    && self.layer_cache_gone(&cache, &project, now).await
                    && let Err(e) = cache.purge(&project).await
                {
                    tracing::warn!(project, error = %e, "apps: a gone project's layer cache couldn't be emptied");
                }
                continue;
            };
            if !self.owns(&first.id) {
                continue;
            }
            let Ok(uses) = self.layer_uses(&ours, &envs).await else { continue };
            let bytes = match cache.evict(&project, now, &uses).await {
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
    fn eviction_goes_by_age_then_previews_first_and_never_what_a_build_reads() {
        let (hour, day) = (3_600_000, 86_400_000);
        let now = 100 * day;
        let keep = 7 * day;
        let named = |v: &[(&str, &[&str])]| v.iter().map(|(m, ls)| (m.to_string(), Some(ls.iter().map(|l| l.to_string()).collect()))).collect::<std::collections::HashMap<_, _>>();
        let keys = |v: &[&str]| v.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let uses = Use { lasting: ["svc".to_string(), "svc.production".to_string()].into(), hold: hour, ..Use::default() };
        // Within bounds: only what's past a week goes, its manifest first.
        let objects = [o("p/blobs/sha256:a", 10, now - 8 * day), o("p/manifests/svc", 1, now - 8 * day), o("p/blobs/sha256:b", 10, now - day), o("p/manifests/svc.pv-1", 1, now - day)];
        let m = named(&[("p/manifests/svc.pv-1", &["p/blobs/sha256:b"])]);
        assert_eq!(evictions(&objects, &m, now, keep, 100, &uses), Eviction { keys: keys(&["p/manifests/svc", "p/blobs/sha256:a"]), left: 11 });
        // Over the bound: a preview's manifest and the layers only it names go before production's,
        // although production's is older; a layer both name stays.
        let objects = [
            o("p/manifests/svc.production", 1, now - 3 * day),
            o("p/blobs/sha256:prod", 40, now - 3 * day),
            o("p/blobs/sha256:base", 10, now - 3 * day),
            o("p/manifests/svc.pv-2", 1, now - 2 * hour),
            o("p/blobs/sha256:pv", 40, now - 2 * hour),
            o("p/blobs/sha256:loose", 5, now - 2 * hour),
        ];
        let m = named(&[("p/manifests/svc.production", &["p/blobs/sha256:prod", "p/blobs/sha256:base"]), ("p/manifests/svc.pv-2", &["p/blobs/sha256:pv", "p/blobs/sha256:base"])]);
        assert_eq!(evictions(&objects, &m, now, keep, 60, &uses), Eviction { keys: keys(&["p/manifests/svc.pv-2", "p/blobs/sha256:pv", "p/blobs/sha256:loose"]), left: 51 });
        // Tighter still: production's goes next.
        assert_eq!(evictions(&objects, &m, now, keep, 50, &uses), Eviction { keys: keys(&["p/manifests/svc.pv-2", "p/manifests/svc.production", "p/blobs/sha256:prod", "p/blobs/sha256:base", "p/blobs/sha256:pv", "p/blobs/sha256:loose"]), left: 0 });
        // A build in progress imported production's manifest: it stays with every layer it
        // names, even over the bound; so does a manifest written within a build's run, and a
        // layer touched within it (a running build's, its manifest not written yet).
        let reading = Use { reading: ["svc.production".to_string()].into(), ..uses.clone() };
        assert_eq!(evictions(&objects, &m, now, keep, 1, &reading), Eviction { keys: keys(&["p/manifests/svc.pv-2", "p/blobs/sha256:pv", "p/blobs/sha256:loose"]), left: 51 });
        let fresh = Use { hold: 3 * hour, ..uses.clone() };
        assert_eq!(evictions(&objects, &m, now, keep, 1, &fresh), Eviction { keys: keys(&["p/manifests/svc.production", "p/blobs/sha256:prod"]), left: 56 });
        // A manifest that can't be read is taken to name every layer touched since its build began.
        let unread: std::collections::HashMap<String, Option<Vec<String>>> = [("p/manifests/svc.production".to_string(), None)].into();
        assert_eq!(evictions(&objects, &unread, now, keep, 1, &reading).keys, keys(&["p/manifests/svc.pv-2"]));
        assert_eq!(evictions(&[], &m, now, keep, 50, &uses), Eviction { keys: Vec::new(), left: 0 });
    }

    /// A cache past what one listing holds is still bounded: its manifests listed on their own,
    /// then its layers page by page, every old one no manifest names going, never one it does.
    #[tokio::test]
    async fn a_cache_past_one_listing_is_evicted_page_by_page() {
        const PAGES: usize = MAX_LISTED / 1000 + 1;
        struct Big(parking_lot::Mutex<Vec<String>>);
        #[async_trait]
        impl StorageControl for Big {
            async fn call(&self, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<(u16, Value)> {
                if method == "POST" {
                    self.0.lock().extend(body.unwrap()["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_string()));
                    return Ok((200, json!({})));
                }
                if path.contains("/download?") {
                    return Ok((200, json!({ "layers": [{ "blob": "sha256:0-0" }] })));
                }
                if path.contains("prefix=p%2Fmanifests%2F") {
                    return Ok((200, json!({ "objects": [{ "key": "p/manifests/svc.production", "size": 1, "last_modified": 100 * 86_400_000_i64 }] })));
                }
                let n: usize = path.split("cursor=").nth(1).map_or(0, |c| c.parse().unwrap());
                let objects: Vec<Value> = (0..1000).map(|i| json!({ "key": format!("p/blobs/sha256:{n}-{i}"), "size": 1, "last_modified": 0 })).collect();
                Ok((200, json!({ "objects": objects, "next_cursor": (n + 1 < PAGES).then(|| (n + 1).to_string()) })))
            }
        }
        let storage = Arc::new(Big(parking_lot::Mutex::new(Vec::new())));
        let cache = LayerCache::new(storage.clone(), "http://storage.invalid");
        assert_eq!(cache.evict("p", 100 * 86_400_000, &Use::default()).await.unwrap(), 2, "the manifest and the layer it names");
        let deleted = storage.0.lock();
        assert_eq!(deleted.len(), PAGES * 1000 - 1);
        assert!(!deleted.iter().any(|k| k == "p/blobs/sha256:0-0" || k.contains("manifests")));
    }
}
