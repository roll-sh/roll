//! Continuous profiling (Cloud Profiler, Pyroscope): with `run.profiling` an environment's
//! instances start the language's profiler (the build installed it, `apps_build::profiling`) and
//! push pprof profiles to `ROLL_PROFILE_URL`, this environment's address on the apps listener
//! (never the API's), with the environment's sealed instance token in the path:
//!
//! - `POST /_roll/profiles/{service}/{env}/{token}?deployment=&instance=`: one pprof, gzip or
//!   not (roll's Node agent, or an app's own few lines).
//! - `POST …/{token}/push.v1.PusherService/Push`: Pyroscope's push (its Python and Rust agents),
//!   gzip'd by its client or not, each profile labelled `roll_deployment` and `roll_instance`.
//!
//! Only while `run.profiling` is on and the service exists (else the same 404 as a wrong token).
//! Each profile is at most 1 MiB, an environment takes at most [`PER_MINUTE`] a minute, and each
//! is read at once ([`crate::pprof`]) into one kind's stacks and kept that way: object storage
//! when the node has it, else the apps home, under
//! `apps/profiles/{service}/{env}/{kind}/{hour}/{ms}~{deployment}~{instance}~{n}.pb.gz`, kept as
//! long as the environment's logs, within [`BUDGET`] an environment (its oldest hours go first),
//! and deleted with it. Read merged:
//! `GET …/environments/{env}/profiles?type=&minutes=&deployment=` (a flamegraph, or
//! `format=pprof`): CPU time summed, heap in use averaged over its snapshots (it's a gauge).

use crate::pprof::{self, Kind, Stacks};
use crate::{Apps, Error, Result};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Where instances send profiles, any host.
pub const PATH: &str = "/_roll/profiles/";
/// Pyroscope's push, after the token.
const PUSH: &str = "push.v1.PusherService/Push";
/// Profiles an environment takes a minute (each instance sends two a minute).
pub const PER_MINUTE: u32 = 120;
/// Profiles one read merges, newest first.
const MAX_READ: usize = 600;
/// Deployments one read names (the newest it saw).
const MAX_DEPLOYMENTS: usize = 100;
/// Reads merging at once on a node (each holds up to [`pprof::MAX_MERGED`] stacks).
pub(crate) const MERGES: usize = 4;
/// What an environment's kept profiles take, at most (1 GiB; README, "Profiling"). Past it the
/// oldest hours are deleted to make room, and once this hour's own are over it, no more are
/// taken until the next (a 429).
pub const BUDGET: u64 = 1 << 30;
/// What a kept profile counts as against [`BUDGET`], at least: so the budget bounds how many
/// objects an environment has too (262,144), and with it what listing them takes.
const MIN_CHARGE: u64 = 4 << 10;
/// Frames a flamegraph names.
pub const MAX_NODES: usize = 1_000;
/// A push request (several profiles), at most.
const MAX_PUSH: usize = 4 << 20;

fn dir(service: &str, env: &str) -> String {
    format!("apps/profiles/{service}/{env}/")
}

fn hour_dir(service: &str, env: &str, kind: Kind, hour: i64) -> String {
    format!("{}{}/{hour}/", dir(service, env), kind.as_str())
}

/// A deployment's or an instance's name as a key keeps it (ids and names; else none).
fn tag(s: &str) -> Option<String> {
    let ok = !s.is_empty() && s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    ok.then(|| s.to_string())
}

/// What a kept profile's key says: when, and its deployment.
struct Kept {
    key: String,
    ms: i64,
    deployment: String,
}

fn parse_key(key: &str) -> Option<Kept> {
    let name = key.rsplit('/').next()?.strip_suffix(".pb.gz")?;
    let mut parts = name.split('~');
    let ms = parts.next()?.parse().ok()?;
    let deployment = parts.next()?.to_string();
    Some(Kept { key: key.to_string(), ms, deployment })
}

fn charged(size: u64) -> u64 {
    size.max(MIN_CHARGE)
}

/// What kept profiles take by hour (`…/{kind}/{hour}/{name}`), each as it's charged.
fn by_hour(all: &[(String, u64)]) -> BTreeMap<i64, u64> {
    let mut hours = BTreeMap::new();
    for (key, size) in all {
        if let Some(hour) = key.rsplit('/').nth(1).and_then(|h| h.parse::<i64>().ok()) {
            *hours.entry(hour).or_insert(0) += charged(*size);
        }
    }
    hours
}

impl Apps {
    /// Whether `token` is the environment's instance token (the one `ROLL_PROFILE_URL` carries),
    /// of a service that exists (a deleted one's row stays a while) with `run.profiling` on.
    async fn profile_token_ok(self: &Arc<Self>, service: &str, env: &str, token: &str) -> bool {
        if !service.starts_with("svc_") || !token.starts_with("rlr_") {
            return false;
        }
        let (sid, e, t) = (service.to_string(), env.to_string(), token.to_string());
        self.db(move |s| {
            let (Ok(svc), Ok(row)) = (s.service(&sid), s.environment(&sid, &e)) else { return Ok(false) };
            let on = svc.for_env(&row).map_or(svc.run.profiling, |s| s.run.profiling);
            Ok(on && s.oidc_token_of(&sid, &e)?.is_some_and(|k| crate::public::same(&k, &t)))
        })
        .await
        .unwrap_or(false)
    }

    /// One more profile this minute for the environment, or none left.
    fn profile_allowed(&self, service: &str, env: &str) -> bool {
        let minute = code_sql::now_ms() / 60_000;
        let mut m = self.profile_rate.lock();
        if m.len() > 10_000 {
            m.retain(|_, (at, _)| *at == minute);
        }
        let e = m.entry(crate::env_key(service, env)).or_insert((minute, 0));
        if e.0 != minute {
            *e = (minute, 0);
        }
        e.1 += 1;
        e.1 <= PER_MINUTE
    }

    async fn put_object(self: &Arc<Self>, key: &str, bytes: Vec<u8>) -> Result<()> {
        match &self.deps.objects {
            Some(o) => o.put(key, bytes.into()).await.map_err(|e| Error::Internal(format!("keeping the profile: {e}"))),
            None => {
                let path = self.cfg.home.join(key);
                tokio::fs::create_dir_all(path.parent().expect("a parent")).await.map_err(anyhow::Error::from)?;
                tokio::fs::write(&path, &bytes).await.map_err(anyhow::Error::from)?;
                Ok(())
            }
        }
    }

    async fn get_object(self: &Arc<Self>, key: &str) -> Option<bytes::Bytes> {
        match &self.deps.objects {
            Some(o) => o.get(key).await.ok().flatten(),
            None => tokio::fs::read(self.cfg.home.join(key)).await.ok().map(Into::into),
        }
    }

    /// The keys under a directory (one hour's profiles).
    async fn list_objects(self: &Arc<Self>, prefix: &str) -> Vec<String> {
        match &self.deps.objects {
            Some(o) => o.list(prefix).await.map(|l| l.into_iter().map(|(k, _)| k).collect()).unwrap_or_default(),
            None => {
                let mut out = Vec::new();
                if let Ok(mut rd) = tokio::fs::read_dir(self.cfg.home.join(prefix)).await {
                    while let Ok(Some(e)) = rd.next_entry().await {
                        if let Some(n) = e.file_name().to_str() {
                            out.push(format!("{prefix}{n}"));
                        }
                    }
                }
                out
            }
        }
    }

    async fn drop_objects(self: &Arc<Self>, prefix: &str) {
        match &self.deps.objects {
            Some(o) => {
                if let Err(e) = o.delete_prefix(prefix).await {
                    tracing::warn!("deleting profiles under {prefix}: {e:#}");
                }
            }
            None => {
                let _ = tokio::fs::remove_dir_all(self.cfg.home.join(prefix)).await;
            }
        }
    }

    /// Every kept profile of the environment: its key and its size.
    async fn all_profiles(self: &Arc<Self>, service: &str, env: &str) -> anyhow::Result<Vec<(String, u64)>> {
        let Some(o) = &self.deps.objects else {
            let mut out = Vec::new();
            for kind in [Kind::Cpu, Kind::Heap] {
                let of_kind = format!("{}{}/", dir(service, env), kind.as_str());
                let Ok(mut hours) = tokio::fs::read_dir(self.cfg.home.join(&of_kind)).await else { continue };
                while let Ok(Some(hour)) = hours.next_entry().await {
                    let Ok(mut files) = tokio::fs::read_dir(hour.path()).await else { continue };
                    while let Ok(Some(f)) = files.next_entry().await {
                        if let (Some(h), Some(n), Ok(m)) = (hour.file_name().to_str(), f.file_name().to_str(), f.metadata().await) {
                            out.push((format!("{of_kind}{h}/{n}"), m.len()));
                        }
                    }
                }
            }
            return Ok(out);
        };
        o.list(&dir(service, env)).await
    }

    /// One hour's profiles of both kinds, deleted.
    async fn drop_hour(self: &Arc<Self>, service: &str, env: &str, hour: i64) {
        for kind in [Kind::Cpu, Kind::Heap] {
            self.drop_objects(&hour_dir(service, env, kind, hour)).await;
        }
    }

    /// Room for `more` bytes (as charged) in this hour, counted as taken: the environment's
    /// older hours deleted, oldest first, until it's within [`BUDGET`]. False when this hour's
    /// own are what fill it.
    ///
    /// What's stored is this node's count by hour: listed the first time, kept as it writes and
    /// deletes, and listed again by each expiry pass (another node may have owned the service
    /// in between).
    async fn make_room(self: &Arc<Self>, service: &str, env: &str, hour: i64, more: u64) -> Result<bool> {
        let key = crate::env_key(service, env);
        if !self.profile_stored.lock().contains_key(&key) {
            let all = self.all_profiles(service, env).await.map_err(|e| Error::Internal(format!("listing {env}'s profiles: {e}")))?;
            self.profile_stored.lock().entry(key.clone()).or_insert_with(|| by_hour(&all));
        }
        loop {
            let oldest = {
                let mut stored = self.profile_stored.lock();
                let hours = stored.entry(key.clone()).or_default();
                if hours.values().sum::<u64>() + more <= BUDGET {
                    *hours.entry(hour).or_insert(0) += more;
                    return Ok(true);
                }
                match hours.keys().next() {
                    Some(&h) if h < hour => h,
                    _ => return Ok(false),
                }
            };
            self.drop_hour(service, env, oldest).await;
            if let Some(hours) = self.profile_stored.lock().get_mut(&key) {
                hours.remove(&oldest);
            }
        }
    }

    /// A profile an instance sent: read, and kept as its kind's stacks (one with no sample isn't
    /// kept). Its kind.
    pub async fn ingest_profile(self: &Arc<Self>, service: &str, env: &str, deployment: Option<&str>, instance: Option<&str>, body: &[u8]) -> Result<Kind> {
        if body.len() as u64 > pprof::MAX_RAW {
            return Err(Error::TooLarge(format!("a profile is at most {} MiB unpacked", pprof::MAX_RAW >> 20)));
        }
        let body = body.to_vec();
        let (kind, stacks) = tokio::task::spawn_blocking(move || pprof::decode(&body)).await.map_err(anyhow::Error::from)?.map_err(|e| Error::BadRequest(format!("its pprof: {e}")))?;
        if stacks.is_empty() {
            return Ok(kind);
        }
        let now = code_sql::now_ms();
        let encoded = tokio::task::spawn_blocking(move || pprof::encode(kind, &stacks, now as u64 * 1_000_000)).await.map_err(anyhow::Error::from)?;
        let (hour, size) = (now / 3_600_000, charged(encoded.len() as u64));
        if !self.make_room(service, env, hour, size).await? {
            return Err(Error::Unavailable(format!("{env} keeps at most {} GiB of profiles, and this hour's are that much", BUDGET >> 30)));
        }
        let name = format!(
            "{now:013}~{}~{}~{}.pb.gz",
            deployment.and_then(tag).unwrap_or_else(|| "-".into()),
            instance.and_then(tag).unwrap_or_else(|| "-".into()),
            crate::model::random(6)
        );
        if let Err(e) = self.put_object(&format!("{}{name}", hour_dir(service, env, kind, hour)), encoded).await {
            // Not kept: not counted.
            if let Some(h) = self.profile_stored.lock().get_mut(&crate::env_key(service, env)).and_then(|hours| hours.get_mut(&hour)) {
                *h = h.saturating_sub(size);
            }
            return Err(e);
        }
        Ok(kind)
    }

    /// Pyroscope's push: each series' profiles, with its `roll_deployment` and `roll_instance`
    /// labels. How many were kept (one that isn't a CPU or heap profile is skipped).
    pub async fn ingest_push(self: &Arc<Self>, service: &str, env: &str, body: &[u8]) -> Result<usize> {
        let series = pprof::push_request(body).map_err(|e| Error::BadRequest(format!("its push request: {e}")))?;
        let mut kept = 0;
        for s in &series {
            let label = |k: &str| s.labels.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
            for p in &s.profiles {
                if !self.profile_allowed(service, env) {
                    return Err(Error::Unavailable(format!("{env} takes at most {PER_MINUTE} profiles a minute")));
                }
                match self.ingest_profile(service, env, label("roll_deployment"), label("roll_instance"), p).await {
                    Ok(_) => kept += 1,
                    Err(Error::BadRequest(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(kept)
    }

    /// The kept profiles of a kind since `since`, newest first: the keys of one deployment's
    /// (or all's) to read, at most [`MAX_READ`], whether it had more, and every deployment the
    /// window has with its count (the newest [`MAX_DEPLOYMENTS`]), whichever one was asked for.
    async fn kept_profiles(self: &Arc<Self>, service: &str, env: &str, kind: Kind, since: i64, deployment: Option<&str>) -> (Vec<String>, bool, Vec<(String, usize)>) {
        use futures::StreamExt;
        let hours = (since / 3_600_000..=code_sql::now_ms() / 3_600_000).rev();
        let mut listed = futures::stream::iter(hours.map(|hour| {
            let (apps, of) = (self.clone(), hour_dir(service, env, kind, hour));
            async move { apps.list_objects(&of).await }
        }))
        .buffered(8);
        let (mut keys, mut cut) = (Vec::new(), false);
        let (mut seen, mut at): (Vec<(String, usize)>, HashMap<String, usize>) = (Vec::new(), HashMap::new());
        while let Some(hour) = listed.next().await {
            let mut kept: Vec<Kept> = hour.iter().filter_map(|k| parse_key(k)).filter(|k| k.ms >= since).collect();
            kept.sort_by_key(|k| std::cmp::Reverse(k.ms));
            for k in kept {
                if deployment.is_none_or(|d| k.deployment == d) {
                    match keys.len() < MAX_READ {
                        true => keys.push(k.key),
                        false => cut = true,
                    }
                }
                if k.deployment == "-" {
                    continue;
                }
                match at.get(&k.deployment) {
                    Some(&i) => seen[i].1 += 1,
                    None if seen.len() < MAX_DEPLOYMENTS => {
                        at.insert(k.deployment.clone(), seen.len());
                        seen.push((k.deployment, 1));
                    }
                    None => {}
                }
            }
        }
        (keys, cut, seen)
    }

    /// The merged profile of a kind over the last minutes (one deployment's, or all): CPU time
    /// summed, heap in use averaged over its snapshots. With how many it merged, the deployments
    /// the window has (each one's count) and whether it stopped short.
    async fn merged_profile(self: &Arc<Self>, service: &str, env: &str, kind: Kind, minutes: i64, deployment: Option<&str>) -> Result<(Stacks, usize, Vec<Value>, bool)> {
        self.service_env(service, env).await?;
        let mut turn = self.profile_merges.clone().acquire_owned().await.map_err(anyhow::Error::from)?;
        let since = code_sql::now_ms() - minutes * 60_000;
        let (keys, cut, seen) = self.kept_profiles(service, env, kind, since, deployment).await;
        use futures::StreamExt;
        let mut bodies = futures::stream::iter(keys.into_iter().map(|k| {
            let apps = self.clone();
            async move { apps.get_object(&k).await }
        }))
        .buffer_unordered(16);
        // Read and merged off the async threads, sixteen at a time.
        let (mut merged, mut n, mut batch) = (Stacks::default(), 0, Vec::new());
        loop {
            let next = bodies.next().await;
            let last = next.is_none();
            batch.extend(next.flatten());
            if batch.len() == 16 || (last && !batch.is_empty()) {
                let read = std::mem::take(&mut batch);
                // (The turn goes along: it lasts as long as the work.)
                (merged, n, turn) = tokio::task::spawn_blocking(move || {
                    for b in read {
                        // Each was written by roll; one that doesn't read (cut short) is skipped.
                        if let Ok((k, s)) = pprof::decode(&b)
                            && k == kind
                        {
                            merged.merge(&s);
                            n += 1;
                        }
                    }
                    (merged, n, turn)
                })
                .await
                .map_err(anyhow::Error::from)?;
            }
            if last {
                break;
            }
        }
        let merged = tokio::task::spawn_blocking(move || {
            merged.bound(pprof::MAX_MERGED, pprof::MAX_MERGED_NAMES);
            // A heap profile is what's in use when it's taken: sixty of them aren't sixty times
            // the memory.
            if kind == Kind::Heap {
                merged.average(n);
            }
            merged
        })
        .await
        .map_err(anyhow::Error::from)?;
        let deployments = seen.into_iter().map(|(d, c)| json!({ "deployment": d, "profiles": c })).collect();
        Ok((merged, n, deployments, cut))
    }

    /// `GET …/environments/{env}/profiles?type=cpu|heap&minutes=&deployment=`: the merged
    /// profile as a flamegraph (at most [`MAX_NODES`] frames named).
    pub async fn profiles(self: &Arc<Self>, service: &str, env: &str, kind: Kind, minutes: i64, deployment: Option<&str>) -> Result<Value> {
        let minutes = minutes.clamp(5, 10_080);
        let (merged, n, deployments, cut) = self.merged_profile(service, env, kind, minutes, deployment).await?;
        let tree = tokio::task::spawn_blocking(move || pprof::flamegraph(&merged, MAX_NODES)).await.map_err(anyhow::Error::from)?;
        Ok(json!({
            "type": kind.as_str(),
            "unit": kind.sample_type().1,
            "minutes": minutes,
            "deployment": deployment,
            "profiles": n,
            "deployments": deployments,
            "cut": cut,
            "flamegraph": tree,
        }))
    }

    /// The same merge as a pprof (gzip'd), for `go tool pprof`.
    pub async fn profiles_pprof(self: &Arc<Self>, service: &str, env: &str, kind: Kind, minutes: i64, deployment: Option<&str>) -> Result<Vec<u8>> {
        let (merged, ..) = self.merged_profile(service, env, kind, minutes.clamp(5, 10_080), deployment).await?;
        let now = code_sql::now_ms() as u64 * 1_000_000;
        Ok(tokio::task::spawn_blocking(move || pprof::encode(kind, &merged, now)).await.map_err(anyhow::Error::from)?)
    }

    /// An environment's profiles, gone with it.
    pub(crate) async fn delete_profiles(self: &Arc<Self>, service: &str, env: &str) {
        self.drop_objects(&dir(service, env)).await;
        self.profile_stored.lock().remove(&crate::env_key(service, env));
    }

    /// Its profiles' hours that ended before `before`, deleted: one listing of what it has
    /// (nothing more for an environment with none), which is also this node's count of what's
    /// stored from here on ([`Apps::make_room`]).
    pub(crate) async fn expire_profiles(self: &Arc<Self>, service: &str, env: &str, before: i64) {
        let all = match self.all_profiles(service, env).await {
            Ok(all) => all,
            Err(e) => return tracing::warn!("listing {service}/{env}'s profiles: {e:#}"),
        };
        let key = crate::env_key(service, env);
        if all.is_empty() {
            self.profile_stored.lock().remove(&key);
            return;
        }
        let mut hours = by_hour(&all);
        let old: Vec<i64> = hours.keys().copied().filter(|h| (h + 1) * 3_600_000 <= before).collect();
        for hour in old {
            self.drop_hour(service, env, hour).await;
            hours.remove(&hour);
        }
        self.profile_stored.lock().insert(key, hours);
    }
}

/// `POST /_roll/profiles/…` on the apps listener: the token in the path is the credential
/// (anything else is the same 404), on the service's owner.
pub(crate) async fn serve(apps: Arc<Apps>, req: Request) -> Response {
    let path = req.uri().path()[PATH.len()..].to_string();
    let parts: Vec<String> = path.splitn(4, '/').map(|s| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()).collect();
    let push = match parts.get(3).map(String::as_str) {
        None => false,
        Some(PUSH) => true,
        Some(_) => return (StatusCode::NOT_FOUND, "").into_response(),
    };
    let [id, env, token, ..] = parts.as_slice() else { return (StatusCode::NOT_FOUND, "").into_response() };
    if req.method() != axum::http::Method::POST || !apps.profile_token_ok(id, env, token).await {
        return (StatusCode::NOT_FOUND, "").into_response();
    }
    let q: Vec<(String, String)> = req.uri().query().map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()).unwrap_or_default();
    let arg = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    let (deployment, instance) = (arg("deployment"), arg("instance"));
    let full = |what: String| (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({ "error": what }))).into_response();
    let (cluster, key, id, env) = (apps.deps.cluster.clone(), crate::lease_key(id), id.clone(), env.clone());
    cluster
        .dispatch(&key, req, |req, guard| crate::public::answered(guard, async move {
            if !push && !apps.profile_allowed(&id, &env) {
                return full(format!("{env} takes at most {PER_MINUTE} profiles a minute"));
            }
            let limit = if push { MAX_PUSH } else { pprof::MAX_PROFILE };
            let body = match axum::body::to_bytes(req.into_body(), limit).await {
                Ok(b) => b,
                Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "error": "a profile is at most 1 MiB" }))).into_response(),
            };
            if push {
                // Pyroscope's clients gzip the request (`Content-Encoding: gzip`): unpacked under
                // a profile's own bound, by its magic (no push request starts with it).
                let body: Cow<'_, [u8]> = match pprof::ungzip(&body) {
                    Ok(b) => b,
                    Err(e) => return Error::BadRequest(format!("its push request: {e}")).into_response(),
                };
                return match apps.ingest_push(&id, &env, &body).await {
                    // Connect's answer: an empty `PushResponse`.
                    Ok(_) => (StatusCode::OK, [(header::CONTENT_TYPE, "application/proto")], bytes::Bytes::new()).into_response(),
                    Err(Error::Unavailable(e)) => (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({ "code": "resource_exhausted", "message": e }))).into_response(),
                    Err(e) => e.into_response(),
                };
            }
            // A pprof is read gzip'd or not, by its magic, whatever `Content-Encoding` says.
            match apps.ingest_profile(&id, &env, deployment.as_deref(), instance.as_deref(), &body).await {
                Ok(kind) => (StatusCode::OK, axum::Json(json!({ "kept": kind.as_str() }))).into_response(),
                // Its budget's worth this hour.
                Err(Error::Unavailable(e)) => full(e),
                Err(e) => e.into_response(),
            }
        }))
        .await
}
