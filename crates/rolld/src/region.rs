//! roll in several regions (docs/secrets/multi-region.md): the node's region settings, a read
//! region's forward to the home, and the home's beacon. Off unless `ROLL_REGION` is set: a single
//! node and a one-region fleet add no route, no layer and no work.
//!
//! - **At the home** (`ROLL_REGION` = `ROLL_HOME_REGION`): the `secrets:beacon` singleton bumps
//!   roll secrets' beacon every second, [`roll_region::BEACON_PATH`] answers its `seq` to a signed
//!   ask, and a hop a read region signed is taken with the client address it carries. A hop's
//!   signature never stands for the caller: the gate checks the caller's own credential again.
//! - **In a read region**: the system database is the region's replica, opened read-only for
//!   every product ([`code_sql::read_only_server`]); roll secrets serves what its table says is
//!   local while the node is fresh, and everything else goes to the home as it came
//!   ([`Forward`]). No other product runs there.
//!
//! The hops' key is derived from the deployment key (`roll_region::Keys`, where the reason is
//! written down): a region needs one.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use clap::Args;
use roll_region::spool::Mark;
use roll_region::{ANSWER_MAX, BEACON_PATH, BODY_MAX, Keys, Served};
use std::sync::Arc;
use std::time::Duration;

/// A forward that can't connect within this answers 503 `home_unreachable` (4.7).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// …nor one the home doesn't answer within this.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// The beacon's ask is small and asked every second: it gives up sooner.
const BEACON_TIMEOUT: Duration = Duration::from_secs(2);
/// The beacon's answer is a few bytes (its `merged` names this node's spool runs).
const BEACON_MAX: usize = 16 << 10;
/// Spool runs a beacon ask names at most (a node has one per product that spools).
const MARKS_MAX: usize = 8;
/// Bytes of hop bodies the home holds at once: eight of the largest. Only a hop whose signature
/// checked out is read ([`Keys::verify_head`]: the body's digest is a signed header), so a forged
/// one never takes from it; past it, signed bodies wait their turn.
const HOP_BODIES_MAX: usize = 8 * BODY_MAX;
/// A hop's body is read within this, or the hop is refused with 408 (and lets go of what it held).
const HOP_BODY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Args, Clone, Default)]
pub struct RegionArgs {
    /// This node's region (docs/secrets/multi-region.md). Unset: one region, and nothing of
    /// regions runs.
    #[arg(id = "roll_region", long = "region", env = "ROLL_REGION")]
    pub region: Option<String>,
    /// The home region: the one region that writes.
    #[arg(id = "roll_home_region", long = "home-region", env = "ROLL_HOME_REGION")]
    pub home: Option<String>,
    /// Every region, comma-separated `name=https://internal-url`: where the other regions' nodes
    /// reach that region's API over the link between regions (the home's is the one forwarded to).
    #[arg(id = "roll_regions", long = "regions", env = "ROLL_REGIONS")]
    pub regions: Option<String>,
    /// Each read region's spool (docs/secrets/multi-region.md, 4.4), comma-separated
    /// `region=s3://bucket[/prefix][?region=…&endpoint=…]` or `region=file:/absolute/path`: a store
    /// in that region's own account. Its nodes write their reads' audit rows there; the home merges
    /// every one listed. A read region without one answers reads of values at the home.
    #[arg(id = "roll_region_spool", long = "region-spool", env = "ROLL_REGION_SPOOL")]
    pub spool: Option<String>,
}

/// The region settings, checked.
#[derive(Clone, Debug)]
pub struct Settings {
    /// This node's region.
    pub me: String,
    pub home: String,
    /// Where the home's API is reached (no trailing `/`).
    pub home_url: String,
    /// Every region's name (`ROLL_REGIONS`): the home takes hops only from these.
    pub regions: Vec<String>,
    /// Each read region's spool store (`ROLL_REGION_SPOOL`).
    pub spools: Vec<(String, pg_storage::StorageConfig)>,
}

impl Settings {
    /// `None` without `ROLL_REGION`; an error for settings that don't make one deployment.
    pub fn resolve(a: &RegionArgs) -> anyhow::Result<Option<Settings>> {
        let given = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let (me, home, list, spool) = (given(&a.region), given(&a.home), given(&a.regions), given(&a.spool));
        let Some(me) = me else {
            anyhow::ensure!(home.is_none() && list.is_none() && spool.is_none(), "ROLL_HOME_REGION, ROLL_REGIONS and ROLL_REGION_SPOOL need ROLL_REGION, this node's region");
            return Ok(None);
        };
        let home = home.ok_or_else(|| anyhow::anyhow!("ROLL_REGION needs ROLL_HOME_REGION: the region that writes"))?;
        let list = list.ok_or_else(|| anyhow::anyhow!("ROLL_REGION needs ROLL_REGIONS: name=https://internal-url for each region"))?;
        let mut regions: Vec<(String, String)> = Vec::new();
        for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (name, url) = entry.split_once('=').ok_or_else(|| anyhow::anyhow!("ROLL_REGIONS: {entry:?} isn't name=url"))?;
            let (name, url) = (name.trim(), url.trim().trim_end_matches('/'));
            anyhow::ensure!(name_ok(name), "ROLL_REGIONS: {name:?} isn't a region name (letters, digits and -)");
            anyhow::ensure!(!regions.iter().any(|(n, _)| n == name), "ROLL_REGIONS names {name} twice");
            check_url(url).map_err(|why| anyhow::anyhow!("ROLL_REGIONS: {name}'s URL {why}"))?;
            regions.push((name.to_string(), url.to_string()));
        }
        for (what, name) in [("ROLL_REGION", &me), ("ROLL_HOME_REGION", &home)] {
            anyhow::ensure!(regions.iter().any(|(n, _)| n == name), "{what} is {name}, which ROLL_REGIONS doesn't list");
        }
        let home_url = regions.iter().find(|(n, _)| *n == home).map(|(_, u)| u.clone()).expect("checked above");
        let mut spools: Vec<(String, pg_storage::StorageConfig)> = Vec::new();
        for entry in spool.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (name, store) = entry.split_once('=').ok_or_else(|| anyhow::anyhow!("ROLL_REGION_SPOOL: {entry:?} isn't region=store"))?;
            let name = name.trim();
            anyhow::ensure!(regions.iter().any(|(n, _)| n == name), "ROLL_REGION_SPOOL names {name}, which ROLL_REGIONS doesn't list");
            anyhow::ensure!(name != home, "ROLL_REGION_SPOOL names the home ({name}): only read regions spool");
            anyhow::ensure!(!spools.iter().any(|(n, _)| n == name), "ROLL_REGION_SPOOL names {name} twice");
            spools.push((name.to_string(), spool_store(store.trim()).map_err(|why| anyhow::anyhow!("ROLL_REGION_SPOOL: {name}'s store {why}"))?));
        }
        let regions = regions.into_iter().map(|(n, _)| n).collect();
        Ok(Some(Settings { me, home, home_url, regions, spools }))
    }

    pub fn is_home(&self) -> bool {
        self.me == self.home
    }

    /// `region`'s spool store, if it has one.
    pub fn spool_of(&self, region: &str) -> Option<&pg_storage::StorageConfig> {
        self.spools.iter().find(|(n, _)| n == region).map(|(_, s)| s)
    }
}

/// A spool's store: `s3://bucket[/prefix][?region=…&endpoint=…]`, or `file:/absolute/path` (one
/// machine's directory: tests, and a read region of one node).
fn spool_store(s: &str) -> Result<pg_storage::StorageConfig, String> {
    if let Some(path) = s.strip_prefix("file:") {
        let path = std::path::PathBuf::from(path);
        return if path.is_absolute() { Ok(pg_storage::StorageConfig::Local(path)) } else { Err("must be file: and an absolute path".into()) };
    }
    let rest = s.strip_prefix("s3://").ok_or("must be s3://bucket[/prefix] or file:/path")?;
    let (loc, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (bucket, prefix) = loc.split_once('/').map_or((loc, None), |(b, p)| (b, Some(p.trim_matches('/').to_string()).filter(|p| !p.is_empty())));
    if bucket.is_empty() {
        return Err("names no bucket".into());
    }
    let (mut region, mut endpoint) = (None, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("region", v)) if !v.is_empty() => region = Some(v.to_string()),
            Some(("endpoint", v)) if !v.is_empty() => endpoint = Some(v.to_string()),
            _ => return Err(format!("has {pair:?}: only region= and endpoint=")),
        }
    }
    Ok(pg_storage::StorageConfig::S3 { bucket: bucket.to_string(), region, endpoint, prefix })
}

/// A spool on `pg_storage::Objects` (the region's own bucket, or a directory), for roll-region's
/// blocking writer and merger: each call waits on the runtime it was opened on.
pub struct SpoolObjects {
    objects: pg_storage::Objects,
    rt: tokio::runtime::Handle,
}

impl SpoolObjects {
    pub fn open(config: &pg_storage::StorageConfig) -> anyhow::Result<SpoolObjects> {
        Ok(SpoolObjects { objects: pg_storage::Objects::new_durable(config)?, rt: tokio::runtime::Handle::current() })
    }
}

impl roll_region::spool::Store for SpoolObjects {
    fn put_new(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        self.rt.block_on(self.objects.put_new(key, Bytes::copy_from_slice(bytes))).map(|v| v.is_some()).map_err(|e| e.to_string())
    }

    fn get(&self, key: &str, max: usize) -> Result<roll_region::spool::Fetched, String> {
        use roll_region::spool::Fetched;
        self.rt.block_on(async {
            let Some(size) = self.objects.size(key).await.map_err(|e| e.to_string())? else { return Ok(Fetched::Missing) };
            if size > max as u64 {
                return Ok(Fetched::TooLarge);
            }
            if size == 0 {
                return Ok(Fetched::Bytes(Vec::new()));
            }
            // Never more than `max`, whatever the object grew to since its size was read.
            match self.objects.get_range_sized(key, 0..size).await.map_err(|e| e.to_string())? {
                None => Ok(Fetched::Missing),
                Some((_, total)) if total > max as u64 => Ok(Fetched::TooLarge),
                Some((b, _)) => Ok(Fetched::Bytes(b.to_vec())),
            }
        })
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let all = self.rt.block_on(self.objects.list(prefix)).map_err(|e| e.to_string())?;
        Ok(all.into_iter().map(|(k, _)| k).filter(|k| k.starts_with(prefix)).collect())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.rt.block_on(self.objects.delete(key)).map_err(|e| e.to_string())
    }
}

/// A node's name as a spool key may hold it.
fn node_name(id: &str) -> String {
    let n: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).take(64).collect();
    if n.is_empty() { "node".into() } else { n }
}

/// A read region: this node's spools, for roll secrets' reads and roll-access's gate rows, when
/// its region has a store (their writers, which tell the home their marks with each beacon ask).
/// Without one, reads of values go to the home, and so does every request the gate decides.
pub fn start_spools(settings: &Settings, keys: &roll_keyring::DeploymentKeys, node: &str, secrets: &roll_secrets::Secrets, access: &roll_access::Access) -> anyhow::Result<Vec<Arc<roll_region::spool::Writer>>> {
    let Some(config) = settings.spool_of(&settings.me) else {
        tracing::warn!(region = %settings.me, "no spool for this read region (ROLL_REGION_SPOOL): reads of values, and every request the gate decides, are answered at the home");
        return Ok(Vec::new());
    };
    let store: Arc<dyn roll_region::spool::Store> = Arc::new(SpoolObjects::open(config)?);
    let keys = roll_region::spool::SpoolKeys::derive(keys);
    let node = node_name(node);
    let w = Arc::new(roll_region::spool::Writer::start(store.clone(), keys.clone(), roll_secrets::region::SPOOL_PRODUCT, &settings.me, &node).map_err(anyhow::Error::msg)?);
    tracing::info!(region = %settings.me, node = %w.node(), "reads of values audited through the region's spool");
    secrets.set_spool(w.clone());
    let a = Arc::new(roll_region::spool::Writer::start(store, keys, roll_access::spool::SPOOL_PRODUCT, &settings.me, &node).map_err(anyhow::Error::msg)?);
    access.store.set_spool(a.clone());
    Ok(vec![w, a])
}

/// The home: merge every read region's spool into roll secrets' chains and roll-access's, once a
/// second, one node at a time per region and product (`secrets:spool-merge:<region>`,
/// `access:spool-merge:<region>`).
///
/// Every home node knows the regions (each one's spool holds the reseal back until it's drained,
/// whichever node merges it), and a region the operator retires through roll secrets is retired in
/// roll-access's spool too.
pub fn merge_spools(settings: &Settings, keys: &roll_keyring::DeploymentKeys, secrets: Arc<roll_secrets::Secrets>, access: Arc<roll_access::Access>, cluster: Arc<roll_cluster::Cluster>) -> anyhow::Result<()> {
    let keys = roll_region::spool::SpoolKeys::derive(keys);
    let regions: Vec<String> = settings.spools.iter().map(|(r, _)| r.clone()).collect();
    secrets.set_spool_regions(regions.clone());
    access.store.set_spool_regions(regions);
    {
        let access = access.clone();
        secrets.on_region_retire(Arc::new(move |region, by| access.retire_spool_region(region, by).map_err(|e| e.to_string())));
    }
    for (region, config) in &settings.spools {
        let store: Arc<dyn roll_region::spool::Store> = Arc::new(SpoolObjects::open(config)?);
        let reader = |product: &str| roll_region::spool::Reader { store: store.clone(), keys: keys.clone(), product: product.into(), region: region.clone() };
        let readers = Arc::new((reader(roll_secrets::region::SPOOL_PRODUCT), reader(roll_access::spool::SPOOL_PRODUCT)));
        let (secrets, access, cluster, region) = (secrets.clone(), access.clone(), cluster.clone(), region.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(roll_region::POLL_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let (s, a, c, r, region) = (secrets.clone(), access.clone(), cluster.clone(), readers.clone(), region.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    if c.singleton(&format!("secrets:spool-merge:{region}"))
                        && let Err(e) = s.merge_spool(&r.0)
                    {
                        tracing::warn!(region = %region, error = %e, "merging roll secrets' spool");
                    }
                    if c.singleton(&format!("access:spool-merge:{region}"))
                        && let Err(e) = a.merge_spool(&r.1)
                    {
                        tracing::warn!(region = %region, error = %e, "merging roll-access's spool");
                    }
                })
                .await;
            }
        });
    }
    Ok(())
}

fn name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A region's internal URL: `https://host[:port]`, or `http://` to a loopback host (a test, a
/// node beside its home). A forward carries callers' credentials: never in the clear between
/// regions. Nothing past the authority: the forward appends the request's own path.
fn check_url(url: &str) -> Result<(), String> {
    let (scheme, rest) = url.split_once("://").ok_or("has no scheme")?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return Err("must be scheme://host[:port], nothing after it".into());
    }
    let host = rest.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(rest, |(h, _)| h);
    let loopback = host == "localhost" || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match scheme {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err("must be https (a forward carries callers' credentials); http only to a loopback host".into()),
        _ => Err(format!("has the scheme {scheme}: https only")),
    }
}

/// Whether this node is in a read region (settings already checked by [`Settings::resolve`]).
pub fn read_region(a: &RegionArgs) -> bool {
    Settings::resolve(a).ok().flatten().is_some_and(|s| !s.is_home())
}

/// A read region runs roll secrets alone (and the access, accounts and workspace stores its reads
/// check): every other product stays in the home.
pub fn read_region_products(named: bool) -> anyhow::Result<crate::products::Products> {
    anyhow::ensure!(!named, "a read region (ROLL_REGION isn't ROLL_HOME_REGION) runs roll secrets alone: unset ROLL_PRODUCTS and the --no-<product> and --<product>-only switches");
    Ok(crate::products::Products::from_iter([]))
}

/// Where a read region answers a request: `/v1/info` always here; roll secrets by its table;
/// `/internal/` nowhere (the home's are for other regions' signed hops, which a client's request
/// through this node would be); everything else at the home.
pub fn served(method: &Method, path: &str) -> Served {
    if path == "/v1/info" {
        return Served::Always;
    }
    if path == "/internal" || path.starts_with("/internal/") {
        return Served::NotFound;
    }
    if under(path, "/v1/secrets") {
        return roll_secrets::region::served(method, path);
    }
    Served::Home
}

/// Products whose writes at the home a read region's reads rest on, outside roll secrets' own
/// routes: roll-access's grants and OAuth tokens (a token used at once in a region), roll
/// accounts' sessions and step-up confirmations, the workspace's projects, members and roles, and
/// the products that write into roll secrets in process (roll apps' variables, roll search's
/// stored passwords, previews' environments). Their successful writes carry the `seq` of the
/// beacon's next beat (`X-Roll-Seq`), as roll secrets' own do.
const STAMPED: &[&str] = &["/v1/access", "/v1/accounts", "/v1/workspace", "/v1/apps", "/v1/search", "/v1/previews"];

fn under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// What the home's successful answer carries (docs/secrets/multi-region.md, 4.8): roll secrets'
/// by its table ([`roll_secrets::region::stamp`]); a write of a [`STAMPED`] product the next
/// beat's `seq` (its `X-Roll-Min-Seq` ignored, as everywhere outside roll secrets); nothing elsewhere (no read region's read rests on it, and its `X-Roll-Min-Seq`
/// is ignored), nor on those products' reads, which a read region always sends to the home.
pub fn stamps(method: &Method, path: &str) -> roll_region::Stamp {
    if under(path, "/v1/secrets") {
        return roll_secrets::region::stamp(method, path);
    }
    let read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if !read && STAMPED.iter().any(|p| under(path, p)) { roll_region::Stamp::OtherWrite } else { roll_region::Stamp::Skip }
}

/// A read region's way to the home: signed HTTPS to the home's internal URL from the operator's
/// settings, no redirects, bounded both ways, timed out. Logs no path, query, header or body.
pub struct Forward {
    http: reqwest::Client,
    me: String,
    home_url: String,
    keys: Keys,
}

impl Forward {
    pub fn new(settings: &Settings, keys: Keys) -> anyhow::Result<Forward> {
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(CONNECT_TIMEOUT).timeout(ANSWER_TIMEOUT).no_proxy().build()?;
        Ok(Forward { http, me: settings.me.clone(), home_url: settings.home_url.clone(), keys })
    }
}

/// Headers that belong to one connection, not to the request or answer (RFC 9110, 7.6.1), plus
/// what the client computes again (`host`, `content-length`).
fn hop_by_hop(name: &str) -> bool {
    matches!(name, "connection" | "keep-alive" | "proxy-authenticate" | "proxy-authorization" | "proxy-connection" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "host" | "content-length")
}

/// What's read of an answer, at most `max` bytes.
async fn bounded(mut r: reqwest::Response, max: usize) -> Result<Bytes, String> {
    if r.content_length().is_some_and(|n| n > max as u64) {
        return Err(format!("the home's answer is over {max} bytes"));
    }
    let mut out = bytes::BytesMut::new();
    while let Some(chunk) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
        if out.len() + chunk.len() > max {
            return Err(format!("the home's answer is over {max} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.freeze())
}

#[async_trait::async_trait]
impl roll_region::Home for Forward {
    async fn forward(&self, req: Request<Bytes>, client: Option<String>) -> Result<Response, String> {
        let (parts, body) = req.into_parts();
        let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
        let mut headers = HeaderMap::new();
        for (k, v) in &parts.headers {
            if !hop_by_hop(k.as_str()) {
                headers.append(k.clone(), v.clone());
            }
        }
        headers.extend(self.keys.sign(&self.me, &parts.method, &pq, client.as_deref(), &body));
        let r = self.http.request(parts.method, format!("{}{pq}", self.home_url)).headers(headers).body(body).send().await.map_err(|e| e.without_url().to_string())?;
        let (status, theirs) = (r.status(), r.headers().clone());
        let body = bounded(r, ANSWER_MAX).await?;
        let mut answer = Response::new(Body::from(body));
        *answer.status_mut() = status;
        for (k, v) in &theirs {
            if !hop_by_hop(k.as_str()) {
                answer.headers_mut().append(k.clone(), v.clone());
            }
        }
        Ok(answer)
    }

    async fn beacon(&self, marks: &[Mark]) -> Result<roll_region::Beacon, String> {
        let pq = beacon_path(marks);
        let headers = self.keys.sign(&self.me, &Method::GET, &pq, None, b"");
        let r = self.http.get(format!("{}{pq}", self.home_url)).headers(headers).timeout(BEACON_TIMEOUT).send().await.map_err(|e| e.without_url().to_string())?;
        if r.status() != StatusCode::OK {
            return Err(format!("the home's beacon answered {}", r.status()));
        }
        let body: serde_json::Value = serde_json::from_slice(&bounded(r, BEACON_MAX).await?).map_err(|e| format!("the home's beacon: {e}"))?;
        let seq = body["seq"].as_u64().ok_or_else(|| "the home's beacon named no seq".to_string())?;
        let merged = body["merged"].as_array().map(|all| {
            all.iter().take(MARKS_MAX).filter_map(|m| Some(Mark { product: m["product"].as_str()?.to_string(), node: m["node"].as_str()?.to_string(), batch: m["batch"].as_u64()? })).collect()
        });
        Ok(roll_region::Beacon { seq, merged })
    }
}

/// A beacon ask's path and query: each spool run's last stored batch.
fn beacon_path(marks: &[Mark]) -> String {
    if marks.is_empty() {
        return BEACON_PATH.to_string();
    }
    let marks: Vec<String> = marks.iter().take(MARKS_MAX).map(Mark::encode).collect();
    format!("{BEACON_PATH}?spool={}", marks.join(","))
}

/// On a request whose hop from a read region checked out: the region it came from (the beacon
/// asks for it).
#[derive(Clone, Debug)]
struct FromRegion(String);

/// What the home checks hops with: the keys, the regions it takes them from, and the bytes of
/// bodies it may hold while their signatures wait.
struct Hops {
    keys: Keys,
    regions: Vec<String>,
    bodies: Arc<tokio::sync::Semaphore>,
}

/// The home: hops other regions signed are checked before anything else sees them; one that
/// doesn't check out is refused. A good one's client address becomes the request's (the gate
/// and the audit log see the caller's, not the read region's node's); nothing else about the
/// caller is taken from it.
pub fn accept_hops(router: Router, keys: Keys, regions: Vec<String>) -> Router {
    let hops = Hops { keys, regions, bodies: Arc::new(tokio::sync::Semaphore::new(HOP_BODIES_MAX)) };
    router.layer(axum::middleware::from_fn_with_state(Arc::new(hops), accept_hop))
}

fn bad_hop(e: &roll_region::VerifyError) -> Response {
    tracing::warn!(error = %e, "a hop from another region didn't check out");
    (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "error": "this hop from another region isn't signed by this deployment", "code": "bad_hop" }))).into_response()
}

fn too_large() -> Response {
    (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(serde_json::json!({ "error": "the request body is larger than a region forwards", "code": "too_large" }))).into_response()
}

fn body_failed(status: StatusCode, error: &str) -> Response {
    (status, axum::Json(serde_json::json!({ "error": error, "code": "hop_body" }))).into_response()
}

/// Why a hop's body wasn't read.
enum Unread {
    TooLarge,
    Failed,
}

/// A hop's body, hashed as it's read, each chunk's bytes taken from `bodies` first (held until
/// the request is answered).
async fn read_hashed(body: Body, bodies: &Arc<tokio::sync::Semaphore>) -> Result<(Bytes, [u8; 32], Option<tokio::sync::OwnedSemaphorePermit>), Unread> {
    use futures::StreamExt;
    use roll_crypto::sha2::{Digest, Sha256};
    let mut stream = body.into_data_stream();
    let (mut out, mut hash, mut held) = (bytes::BytesMut::new(), Sha256::new(), None::<tokio::sync::OwnedSemaphorePermit>);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Unread::Failed)?;
        if out.len() + chunk.len() > BODY_MAX {
            return Err(Unread::TooLarge);
        }
        let n = u32::try_from(chunk.len()).map_err(|_| Unread::TooLarge)?;
        let permit = bodies.clone().acquire_many_owned(n).await.map_err(|_| Unread::Failed)?;
        match held.as_mut() {
            Some(h) => h.merge(permit),
            None => held = Some(permit),
        }
        hash.update(&chunk);
        out.extend_from_slice(&chunk);
    }
    Ok((out.freeze(), hash.finalize().into(), held))
}

async fn accept_hop(State(hops): State<Arc<Hops>>, req: Request, next: Next) -> Response {
    if !roll_region::carries(req.headers()) {
        return next.run(req).await;
    }
    // The signature first, over the body's digest its header carries: a hop that fails it is
    // refused before a byte of its body is read.
    let (mut parts, body) = req.into_parts();
    let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
    let (verified, signed) = match hops.keys.verify_head(&parts.headers, &parts.method, &pq, |r| hops.regions.iter().any(|n| n == r)) {
        Ok(v) => v,
        Err(e) => return bad_hop(&e),
    };
    if parts.headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).is_some_and(|n| n > BODY_MAX as u64) {
        return too_large();
    }
    let body = match tokio::time::timeout(HOP_BODY_TIMEOUT, read_hashed(body, &hops.bodies)).await {
        Err(_) => return body_failed(StatusCode::REQUEST_TIMEOUT, "the hop's body wasn't read in time"),
        Ok(Err(Unread::TooLarge)) => return too_large(),
        Ok(Err(Unread::Failed)) => return body_failed(StatusCode::BAD_REQUEST, "the hop's body couldn't be read"),
        Ok(Ok((body, digest, held))) => {
            if !signed.body_matches(&digest) {
                return bad_hop(&roll_region::VerifyError::BodyMismatch);
            }
            (body, held)
        }
    };
    let (body, _held) = body;
    if let Some(ip) = verified.client.as_deref().and_then(|c| c.parse::<std::net::IpAddr>().ok()) {
        parts.extensions.insert(roll_auth::ClientIp(ip));
        parts.extensions.insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(ip, 0)));
    }
    let ours: Vec<_> = parts.headers.keys().filter(|k| k.as_str().starts_with("x-roll-region-")).cloned().collect();
    for k in ours {
        parts.headers.remove(k);
    }
    parts.extensions.insert(FromRegion(verified.from));
    next.run(Request::from_parts(parts, Body::from(body))).await
}

/// The home's beacon: what it answers with, and each spool run's mark as this node last wrote it
/// (a mark is written only when it rises).
struct BeaconState {
    secrets: Arc<roll_secrets::Secrets>,
    access: Arc<roll_access::Access>,
    me: String,
    noted: std::sync::Mutex<std::collections::HashMap<(String, String, String), u64>>,
}

impl BeaconState {
    /// The ask's marks kept as high-water marks, and how far each run is merged: the answer's
    /// `merged`, or `None` when a read failed (the node then counts its batches as waiting).
    fn spool(&self, region: &str, marks: &[Mark]) -> Option<Vec<Mark>> {
        let mut merged = Vec::new();
        for m in marks {
            let key = (region.to_string(), m.product.clone(), m.node.clone());
            let due = self.noted.lock().unwrap_or_else(|e| e.into_inner()).get(&key).is_none_or(|b| *b < m.batch);
            let (noted, to) = match m.product.as_str() {
                roll_secrets::region::SPOOL_PRODUCT => (due.then(|| self.secrets.note_spool_mark(region, &m.node, m.batch).map_err(|e| e.to_string())), self.secrets.spool_merged(region, &m.node).map_err(|e| e.to_string())),
                roll_access::spool::SPOOL_PRODUCT => (due.then(|| self.access.store.note_spool_mark(region, &m.node, m.batch).map_err(|e| e.to_string())), self.access.store.spool_merged(region, &m.node).map_err(|e| e.to_string())),
                _ => continue,
            };
            match noted {
                Some(Err(e)) => tracing::warn!(region, product = %m.product, error = %e, "keeping a spool's high-water mark"),
                Some(Ok(())) => {
                    let mut n = self.noted.lock().unwrap_or_else(|e| e.into_inner());
                    if n.len() > 4096 {
                        n.clear();
                    }
                    n.insert(key, m.batch);
                }
                None => {}
            }
            match to {
                Ok(batch) => merged.push(Mark { batch, ..m.clone() }),
                Err(e) => {
                    tracing::warn!(region, product = %m.product, error = %e, "reading how far a spool is merged");
                    return None;
                }
            }
        }
        Some(merged)
    }
}

/// The home's beacon route: its `seq`, to a read region's signed ask only (a hop `accept_hops`
/// verified), with what it merged of the asking node's spool runs. `/internal`: the gate leaves
/// it to the handler, as every signed hop between nodes.
pub fn beacon_routes(secrets: Arc<roll_secrets::Secrets>, access: Arc<roll_access::Access>, me: String) -> Router {
    Router::new().route(BEACON_PATH, axum::routing::get(beacon)).with_state(Arc::new(BeaconState { secrets, access, me, noted: Default::default() }))
}

async fn beacon(State(st): State<Arc<BeaconState>>, from: Option<axum::Extension<FromRegion>>, uri: axum::http::Uri) -> Response {
    let Some(axum::Extension(FromRegion(region))) = from else {
        return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "error": "only another region's signed ask", "code": "bad_hop" }))).into_response();
    };
    let marks: Vec<Mark> = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(k, _)| k == "spool")
        .flat_map(|(_, v)| v.split(',').filter_map(Mark::decode).collect::<Vec<_>>())
        .take(MARKS_MAX)
        .collect();
    let me = st.me.clone();
    match tokio::task::spawn_blocking(move || st.secrets.beacon().map(|seq| (seq, st.spool(&region, &marks)))).await {
        Ok(Ok((seq, merged))) => {
            let merged = merged.map(|all| all.iter().map(|m| serde_json::json!({ "product": m.product, "node": m.node, "batch": m.batch })).collect::<Vec<_>>());
            let mut body = serde_json::json!({ "region": me, "seq": seq });
            if let Some(m) = merged {
                body["merged"] = serde_json::json!(m);
            }
            ([(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "reading the beacon");
            (StatusCode::SERVICE_UNAVAILABLE, axum::Json(serde_json::json!({ "error": "the beacon can't be read", "code": "unavailable" }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

/// The home's `secrets:beacon` singleton: one beat a second, on whichever node holds it.
pub fn beat(secrets: Arc<roll_secrets::Secrets>, cluster: Arc<roll_cluster::Cluster>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(roll_region::POLL_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let (s, c) = (secrets.clone(), cluster.clone());
            let r = tokio::task::spawn_blocking(move || c.singleton("secrets:beacon").then(|| s.beacon_beat()).transpose()).await;
            if let Ok(Err(e)) = r {
                tracing::warn!(error = %e, "the region beacon's beat");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(region: &str, home: &str, regions: &str) -> RegionArgs {
        let s = |v: &str| (!v.is_empty()).then(|| v.to_string());
        RegionArgs { region: s(region), home: s(home), regions: s(regions), spool: None }
    }

    #[test]
    fn region_settings_are_off_by_default_and_checked_when_on() {
        assert!(Settings::resolve(&RegionArgs::default()).unwrap().is_none());
        let list = "us-east-1=https://home.internal:8080/, us-west-2=https://west.internal";
        let home = Settings::resolve(&args("us-east-1", "us-east-1", list)).unwrap().unwrap();
        assert!(home.is_home());
        let read = Settings::resolve(&args("us-west-2", "us-east-1", list)).unwrap().unwrap();
        assert_eq!((read.is_home(), read.home_url.as_str()), (false, "https://home.internal:8080"));
        for (region, home, regions) in [
            ("", "us-east-1", ""),
            ("us-west-2", "", list),
            ("us-west-2", "us-east-1", ""),
            ("eu-west-1", "us-east-1", list),
            ("us-west-2", "us-east-1", "us-east-1=https://h,us-west-2=https://w,us-east-1=https://x"),
            ("us-west-2", "us-east-1", "us-east-1=http://home.internal,us-west-2=https://w"),
            ("us-west-2", "us-east-1", "us-east-1=https://home.internal/v1,us-west-2=https://w"),
            ("us-west-2", "us-east-1", "us-east-1=https://user@home.internal,us-west-2=https://w"),
            ("us west", "us-east-1", "us west=https://w,us-east-1=https://h"),
        ] {
            assert!(Settings::resolve(&args(region, home, regions)).is_err(), "{region} {home} {regions}");
        }
        assert!(Settings::resolve(&args("b", "a", "a=http://127.0.0.1:5000,b=http://[::1]:5001")).is_ok(), "http to loopback");
        let spooled = |spool: &str| Settings::resolve(&RegionArgs { spool: Some(spool.into()), ..args("us-west-2", "us-east-1", list) });
        let s = spooled("us-west-2=s3://roll-data/secrets?region=us-west-2").unwrap().unwrap();
        assert!(matches!(s.spool_of("us-west-2"), Some(pg_storage::StorageConfig::S3 { bucket, region: Some(r), prefix: Some(p), .. }) if bucket == "roll-data" && r == "us-west-2" && p == "secrets"));
        assert!(matches!(spooled("us-west-2=file:/var/spool/roll").unwrap().unwrap().spool_of("us-west-2"), Some(pg_storage::StorageConfig::Local(_))));
        for bad in ["us-east-1=file:/x", "eu-west-1=file:/x", "us-west-2=file:relative", "us-west-2=s3://", "us-west-2=s3://b?acl=public", "us-west-2=file:/a,us-west-2=file:/b", "us-west-2"] {
            assert!(spooled(bad).is_err(), "{bad}");
        }
        assert!(Settings::resolve(&RegionArgs { spool: Some("us-west-2=file:/x".into()), ..RegionArgs::default() }).is_err(), "a spool needs ROLL_REGION");
    }

    #[test]
    fn a_read_region_answers_info_here_secrets_by_their_table_and_the_rest_at_home() {
        assert_eq!(served(&Method::GET, "/v1/info"), Served::Always);
        assert_eq!(served(&Method::GET, "/v1/secrets/projects/p/environments"), Served::Local);
        assert_eq!(served(&Method::POST, "/v1/secrets/projects/p/environments"), Served::Home);
        assert_eq!(served(&Method::GET, "/v1/secretsx"), Served::Home);
        assert_eq!(served(&Method::GET, "/v1/access/tokens"), Served::Home);
        assert_eq!(served(&Method::GET, "/v1/accounts/me"), Served::Home);
        assert_eq!(served(&Method::GET, BEACON_PATH), Served::NotFound, "the home's beacon isn't reached through a read region");
    }

    /// What the home's answers carry: roll secrets' by its table, and the writes outside it that a
    /// read region's reads rest on (a token, a session, a member, a service's variables).
    #[test]
    fn the_home_stamps_secrets_and_the_writes_a_read_regions_reads_rest_on() {
        use roll_region::Stamp::{OtherWrite, Read, Skip, Write};
        assert_eq!(stamps(&Method::PUT, "/v1/secrets/projects/p/environments/production/secrets/K"), Write);
        assert_eq!(stamps(&Method::GET, "/v1/secrets/projects/p/environments"), Read);
        for (m, p) in [(Method::POST, "/v1/access/tokens"), (Method::DELETE, "/v1/access/tokens/grt_1"), (Method::POST, "/v1/access/oauth/token"), (Method::POST, "/v1/accounts/email/verify"), (Method::PUT, "/v1/workspace/projects/p/members/u"), (Method::PUT, "/v1/apps/services/s/environments/production/variables")] {
            assert_eq!(stamps(&m, p), OtherWrite, "{m} {p}");
        }
        assert_eq!(stamps(&Method::GET, "/v1/access/tokens"), Skip, "a read a region sends home anyway");
        assert_eq!(stamps(&Method::POST, "/v1/streams/s/topics/t/records"), Skip, "nothing a region reads rests on it");
        assert_eq!(stamps(&Method::POST, "/v1/accessx"), Skip);
    }

    /// A hop's signature is checked before its body is read (the body's digest is a signed
    /// header): a forged one, even from a listed region, in time and with a well-formed digest
    /// and signature, is refused before its body is polled, so it never holds the home's bodies.
    #[tokio::test]
    async fn a_hop_that_fails_its_headers_is_refused_before_its_body_is_read() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tower::ServiceExt;
        let keys = || Keys::derive(&roll_keyring::DeploymentKeys::new("k".repeat(32).into(), None, None).unwrap());
        let app = accept_hops(Router::new().route("/v1/x", axum::routing::post(|| async { "ok" })), keys(), vec!["us-east-1".into(), "us-west-2".into()]);
        let send = |headers: HeaderMap, body: Vec<u8>, read: Arc<AtomicBool>| {
            let body = futures::stream::once(async move {
                read.store(true, Ordering::SeqCst);
                Ok::<_, std::io::Error>(Bytes::from(body))
            });
            let mut req = Request::post("/v1/x").body(Body::from_stream(body)).unwrap();
            *req.headers_mut() = headers;
            app.clone().oneshot(req)
        };
        let body = vec![0u8; 1 << 20];
        let signed = keys().sign("us-west-2", &Method::POST, "/v1/x", None, &body);
        let mut elsewhere = signed.clone();
        elsewhere.insert(roll_region::sign::FROM_HEADER, "eu-west-1".parse().unwrap());
        let mut stale = signed.clone();
        stale.insert(roll_region::sign::TS_HEADER, "1".parse().unwrap());
        let mut unsigned = signed.clone();
        unsigned.remove(roll_region::sign::SIG_HEADER);
        let mut undigested = signed.clone();
        undigested.remove(roll_region::sign::BODY_HEADER);
        // Everything a forger can make without the key: a listed region, the time now, the body's
        // own digest and 64 hex characters.
        let mut forged = signed.clone();
        forged.insert(roll_region::sign::SIG_HEADER, "ab".repeat(32).parse().unwrap());
        for (what, h) in [("another region", elsewhere), ("an old timestamp", stale), ("no signature", unsigned), ("no body digest", undigested), ("a forged signature", forged)] {
            let read = Arc::new(AtomicBool::new(false));
            let r = send(h, body.clone(), read.clone()).await.unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{what}");
            assert!(!read.load(Ordering::SeqCst), "{what}: its body wasn't read");
        }
        let read = Arc::new(AtomicBool::new(false));
        assert_eq!(send(signed.clone(), vec![1u8; 1 << 20], read.clone()).await.unwrap().status(), StatusCode::UNAUTHORIZED, "another body than the one signed");
        let read = Arc::new(AtomicBool::new(false));
        assert_eq!(send(signed, body, read.clone()).await.unwrap().status(), StatusCode::OK, "a good hop is read and taken");
        assert!(read.load(Ordering::SeqCst));
    }
}
