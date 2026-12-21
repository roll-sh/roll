//! Bootstrap a checkout in a private sibling directory. Git sees the files only
//! after both digests pass. Only the original API and git fetch carry roll auth.
//! On roll's sandboxes every file is made as the agent user (`crate::user`), whose
//! checkout it is: git runs as it, and the daemon opens what it downloads with its
//! file system identity.
use super::{Git, git};
use anyhow::{Context, ensure};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::{Client, RequestBuilder, StatusCode, header};
use roll_crypto::sha2::{Digest, Sha256};
use serde::Deserialize;
use std::{ffi::OsString, path::Path, time::Duration};
use tokio::{fs, io::AsyncWriteExt, sync::watch};

#[derive(Deserialize)]
struct Snapshot {
    default_branch: String,
    head: String,
    hash: String,
    pack: File,
    idx: File,
}

#[derive(Deserialize)]
struct File {
    url: String,
    bytes: u64,
    sha256: String,
}

async fn bounded(mut response: reqwest::Response, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!((data.len() + chunk.len()) as u64 <= limit, "oversized response");
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

async fn download(
    client: &Client,
    api: &reqwest::Url,
    auth: &Auth<'_>,
    file: &File,
    path: &Path,
    progress: Option<&watch::Sender<u8>>,
) -> anyhow::Result<()> {
    // Older servers send absolute presigned storage URLs. Never give those
    // credentials, even when storage happens to share the API's host.
    let url = api.join(&file.url)?;
    let local = file.url.starts_with("/v1/code/clone-files/") && url.origin() == api.origin() && url.path() == file.url;
    ensure!(local || reqwest::Url::parse(&file.url).is_ok(), "unexpected snapshot path");
    let request = || {
        let req = client.get(url.clone());
        if !local {
            return req;
        }
        match auth {
            Auth::Cli { authorize, .. } => authorize(req),
            Auth::Machine(grant) => req.bearer_auth(&grant.token),
        }
    };
    // At most eight 4 MiB ranges in flight. Yield them in order so writing
    // and hashing share a single pass, even on a slow disk.
    const RANGE: u64 = 4 << 20;
    let ranges = stream::iter(0..file.bytes.div_ceil(RANGE))
        .map(|i| async move {
            let start = i * RANGE;
            let end = (start + RANGE).min(file.bytes) - 1;
            let response = request().header(header::RANGE, format!("bytes={start}-{end}")).send().await?;
            ensure!(
                response.status() == StatusCode::PARTIAL_CONTENT
                    && response
                        .headers()
                        .get(header::CONTENT_RANGE)
                        .is_some_and(|h| h == &format!("bytes {start}-{end}/{}", file.bytes)),
                "wrong range"
            );
            let size = end + 1 - start;
            let bytes = bounded(response, size).await?;
            ensure!(bytes.len() as u64 == size, "short range");
            anyhow::Ok(bytes)
        })
        .buffered(8);
    tokio::pin!(ranges);
    let at = path.to_path_buf();
    let mut out = fs::File::from_std(crate::user::as_agent_blocking(move || std::fs::File::create_new(&at)).await?);
    let mut digest = Sha256::new();
    let mut written = 0;
    while let Some(bytes) = ranges.try_next().await? {
        digest.update(&bytes);
        out.write_all(&bytes).await?;
        written += bytes.len() as u64;
        if let Some(tx) = progress {
            tx.send_replace((written * 100 / file.bytes) as u8);
        }
    }
    out.flush().await?;
    ensure!(hex::encode(digest.finalize()) == file.sha256, "bad checksum");
    Ok(())
}

pub enum Auth<'a> {
    Cli {
        env: &'a [(String, OsString)],
        authorize: &'a (dyn Fn(RequestBuilder) -> RequestBuilder + Sync),
    },
    Machine(&'a agent_proto::CodeGrant),
}

/// The caller falls back to ordinary clone on any miss. Never display an
/// underlying HTTP error: it can include an object URL's signature.
pub async fn try_clone(
    request: RequestBuilder,
    url: &str,
    dest: &Path,
    auth: Auth<'_>,
    idle: Duration,
    progress: Option<&watch::Sender<u8>>,
) -> bool {
    install(request, url, dest, auth, idle, progress).await.is_ok()
}

async fn install(
    request: RequestBuilder,
    url: &str,
    dest: &Path,
    auth: Auth<'_>,
    idle: Duration,
    progress: Option<&watch::Sender<u8>>,
) -> anyhow::Result<()> {
    let api = request.try_clone().context("snapshot request")?.build()?.url().clone();
    let response = request.timeout(idle.min(Duration::from_secs(8))).send().await?.error_for_status()?;
    let s: Snapshot = serde_json::from_slice(&bounded(response, 4 << 20).await?)?;
    let oid = |h: &str| h.len() == 40 && h.bytes().all(|c| c.is_ascii_hexdigit());
    ensure!(
        oid(&s.hash)
            && oid(&s.head)
            && s.default_branch != "HEAD"
            && !s.default_branch.starts_with('-')
            && (32..=64 << 30).contains(&s.pack.bytes)
            && (40..=64 << 20).contains(&s.idx.bytes),
        "invalid snapshot"
    );
    let parent = dest.parent().context("invalid destination")?;
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    crate::user::create_dir_all(parent).await?;
    let at = parent.to_path_buf();
    let stage = Stage(crate::user::as_agent_blocking(move || tempfile::Builder::new().prefix(".roll-clone-").tempdir_in(&at).map(tempfile::TempDir::keep)).await?);
    let dir = stage.0.as_path();
    let local = |args: &[&str]| -> Git<'_> {
        let mut cmd = git(dir, args);
        cmd.sealed = matches!(auth, Auth::Machine(_));
        cmd
    };
    local(&["init", "-q", "--object-format=sha1"]).run().await?;
    local(&["check-ref-format", &format!("refs/heads/{}", s.default_branch)])
        .run()
        .await?;
    local(&["remote", "add", "-t", &s.default_branch, "--", "origin", url])
        .run()
        .await?;
    let base = dir.join(".git/objects/pack").join(format!("pack-{}", s.hash));
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .read_timeout(idle)
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let pack = base.with_extension("pack");
    let idx = base.with_extension("idx");
    tokio::try_join!(
        download(&client, &api, &auth, &s.pack, &pack, progress),
        download(&client, &api, &auth, &s.idx, &idx, None)
    )?;
    let tracking = format!("refs/remotes/origin/{}", s.default_branch);
    local(&["update-ref", &tracking, &s.head]).run().await?;
    let fetch = local(&["-c", "protocol.version=2", "fetch", "--progress", "--no-write-fetch-head", "origin"]);
    let fetch = match auth {
        Auth::Cli { env, .. } => Git {
            env: env.to_vec(),
            ..fetch
        },
        Auth::Machine(grant) => fetch.bearer(grant),
    };
    fetch.patient(idle).run().await?;
    local(&["symbolic-ref", "refs/remotes/origin/HEAD", &tracking]).run().await?;
    local(&[
        "-c",
        "checkout.workers=0",
        "checkout",
        "-q",
        "--track",
        "-b",
        &s.default_branch,
        &tracking,
        "--",
    ])
    .run()
    .await?;
    if matches!(auth, Auth::Machine(_)) {
        local(&["config", "--local", super::CLONED_KEY, "true"]).run().await?;
    }
    crate::user::rename(dir, dest).await?;
    Ok(())
}

/// The staging directory, removed (as the agent user, whose it is) unless it became the clone.
struct Stage(std::path::PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = crate::user::as_agent(|| std::fs::remove_dir_all(&self.0));
        }
    }
}
