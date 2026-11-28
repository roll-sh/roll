//! Continuous profiling (Cloud Profiler, Pyroscope): with `run.profiling` an environment's
//! instances start the language's profiler (the build installed it, `apps_build::profiling`) and
//! push pprof profiles to `ROLL_PROFILE_URL`, this environment's address on the apps listener
//! (never the API's), with the environment's sealed instance token in the path:
//!
//! - `POST /_roll/profiles/{service}/{env}/{token}?deployment=&instance=`: one pprof, gzip or
//!   not (roll's Node agent, or an app's own few lines).
//! - `POST …/{token}/push.v1.PusherService/Push`: Pyroscope's push (its Python and Rust agents),
//!   each profile labelled `roll_deployment` and `roll_instance`.
//!
//! Each profile is at most 1 MiB, an environment takes at most [`PER_MINUTE`] a minute, and each
//! is read at once ([`crate::pprof`]) into one kind's stacks and kept that way: object storage
//! when the node has it, else the apps home, under
//! `apps/profiles/{service}/{env}/{kind}/{hour}/{ms}~{deployment}~{instance}~{n}.pb.gz`, kept as
//! long as the environment's logs and deleted with it. Read merged:
//! `GET …/environments/{env}/profiles?type=&minutes=&deployment=` (a flamegraph, or `format=pprof`).

use crate::pprof::{self, Kind, Stacks};
use crate::{Apps, Error, Result};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::sync::Arc;

/// Where instances send profiles, any host.
pub const PATH: &str = "/_roll/profiles/";
/// Pyroscope's push, after the token.
const PUSH: &str = "push.v1.PusherService/Push";
/// Profiles an environment takes a minute (each instance sends two a minute).
pub const PER_MINUTE: u32 = 120;
/// Profiles one read merges, newest first.
const MAX_READ: usize = 600;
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

/// What a kept profile's key says: when, its deployment and its instance.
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

impl Apps {
    /// Whether `token` is the environment's instance token (the one `ROLL_PROFILE_URL` carries).
    async fn profile_token_ok(self: &Arc<Self>, service: &str, env: &str, token: &str) -> bool {
        if !service.starts_with("svc_") || !token.starts_with("rlr_") {
            return false;
        }
        let (sid, e, t) = (service.to_string(), env.to_string(), token.to_string());
        self.db(move |s| Ok(s.oidc_token_of(&sid, &e)?.is_some_and(|k| crate::public::same(&k, &t)))).await.unwrap_or(false)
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

    /// A profile an instance sent: read, and kept as its kind's stacks. Its kind.
    pub async fn ingest_profile(self: &Arc<Self>, service: &str, env: &str, deployment: Option<&str>, instance: Option<&str>, body: &[u8]) -> Result<Kind> {
        if body.len() > pprof::MAX_PROFILE {
            return Err(Error::TooLarge("a profile is at most 1 MiB".into()));
        }
        let body = body.to_vec();
        let (kind, stacks) = tokio::task::spawn_blocking(move || pprof::decode(&body)).await.map_err(anyhow::Error::from)?.map_err(|e| Error::BadRequest(format!("its pprof: {e}")))?;
        let now = code_sql::now_ms();
        let encoded = tokio::task::spawn_blocking(move || pprof::encode(kind, &stacks, now as u64 * 1_000_000)).await.map_err(anyhow::Error::from)?;
        let name = format!(
            "{now:013}~{}~{}~{}.pb.gz",
            deployment.and_then(tag).unwrap_or_else(|| "-".into()),
            instance.and_then(tag).unwrap_or_else(|| "-".into()),
            crate::model::random(6)
        );
        self.put_object(&format!("{}{name}", hour_dir(service, env, kind, now / 3_600_000)), encoded).await?;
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

    /// The kept profiles of a kind since `since`, newest first (at most [`MAX_READ`]), and
    /// whether there were more.
    async fn kept_profiles(self: &Arc<Self>, service: &str, env: &str, kind: Kind, since: i64) -> (Vec<Kept>, bool) {
        let mut out = Vec::new();
        let mut hour = code_sql::now_ms() / 3_600_000;
        while hour >= since / 3_600_000 {
            let mut keys: Vec<Kept> = self.list_objects(&hour_dir(service, env, kind, hour)).await.iter().filter_map(|k| parse_key(k)).filter(|k| k.ms >= since).collect();
            keys.sort_by_key(|k| std::cmp::Reverse(k.ms));
            out.extend(keys);
            if out.len() > MAX_READ {
                out.truncate(MAX_READ);
                return (out, true);
            }
            hour -= 1;
        }
        (out, false)
    }

    /// The merged profile of a kind over the last minutes (one deployment's, or all), with
    /// how many it merged, the deployments it saw (each one's count) and whether it stopped short.
    async fn merged_profile(self: &Arc<Self>, service: &str, env: &str, kind: Kind, minutes: i64, deployment: Option<&str>) -> Result<(Stacks, usize, Vec<Value>, bool)> {
        self.service_env(service, env).await?;
        let since = code_sql::now_ms() - minutes * 60_000;
        let (kept, cut) = self.kept_profiles(service, env, kind, since).await;
        let mut seen: Vec<(String, usize)> = Vec::new();
        for k in &kept {
            match seen.iter_mut().find(|(d, _)| *d == k.deployment) {
                Some(s) => s.1 += 1,
                None => seen.push((k.deployment.clone(), 1)),
            }
        }
        let chosen: Vec<String> = kept.iter().filter(|k| deployment.is_none_or(|d| k.deployment == d)).map(|k| k.key.clone()).collect();
        use futures::StreamExt;
        let mut bodies = futures::stream::iter(chosen.into_iter().map(|k| {
            let apps = self.clone();
            async move { apps.get_object(&k).await }
        }))
        .buffer_unordered(16);
        let mut merged = Stacks::default();
        let mut n = 0;
        while let Some(b) = bodies.next().await {
            // Each was written by roll; one that doesn't read (cut short) is skipped.
            if let Some(Ok((k, s))) = b.map(|b| pprof::decode(&b))
                && k == kind
            {
                merged.merge(&s);
                n += 1;
            }
        }
        merged.bound(pprof::MAX_MERGED);
        let deployments = seen.into_iter().filter(|(d, _)| d != "-").map(|(d, c)| json!({ "deployment": d, "profiles": c })).collect();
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
    }

    /// Its profiles' hours that ended before `before`, deleted (from where the last pass got to,
    /// at most 90 days back).
    pub(crate) async fn expire_profiles(self: &Arc<Self>, service: &str, env: &str, before: i64) {
        let mark = format!("profiles-expired:{service}/{env}");
        let m = mark.clone();
        let to = before / 3_600_000;
        let from = self.db(move |s| s.get_state(&m)).await.ok().flatten().and_then(|v| v.parse::<i64>().ok()).unwrap_or(to - 90 * 24).max(to - 90 * 24);
        for hour in from..to {
            for kind in [Kind::Cpu, Kind::Heap] {
                self.drop_objects(&hour_dir(service, env, kind, hour)).await;
            }
        }
        let v = to.to_string();
        let _ = self.db(move |s| s.set_state(&mark, &v)).await;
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
    let (cluster, key, id, env) = (apps.deps.cluster.clone(), crate::lease_key(id), id.clone(), env.clone());
    cluster
        .dispatch(&key, req, |req, _guard| async move {
            if !push && !apps.profile_allowed(&id, &env) {
                return (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({ "error": format!("{env} takes at most {PER_MINUTE} profiles a minute") }))).into_response();
            }
            let limit = if push { MAX_PUSH } else { pprof::MAX_PROFILE };
            let body = match axum::body::to_bytes(req.into_body(), limit).await {
                Ok(b) => b,
                Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "error": "a profile is at most 1 MiB" }))).into_response(),
            };
            if push {
                return match apps.ingest_push(&id, &env, &body).await {
                    // Connect's answer: an empty `PushResponse`.
                    Ok(_) => (StatusCode::OK, [(header::CONTENT_TYPE, "application/proto")], bytes::Bytes::new()).into_response(),
                    Err(Error::Unavailable(e)) => (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({ "code": "resource_exhausted", "message": e }))).into_response(),
                    Err(e) => e.into_response(),
                };
            }
            match apps.ingest_profile(&id, &env, deployment.as_deref(), instance.as_deref(), &body).await {
                Ok(kind) => (StatusCode::OK, axum::Json(json!({ "kept": kind.as_str() }))).into_response(),
                Err(e) => e.into_response(),
            }
        })
        .await
}
