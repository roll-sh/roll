//! `roll deploy --local-image` through roll packages (docs/apps/README.md, "An image built on your
//! machine"), as Fly's `registry.fly.io` works: the image goes to the service's own package in
//! roll's registry, only the blobs the package doesn't have yet, and the deploy names its digest.
//!
//! `docker save` writes an OCI layout to a file (never to memory). One pass over the archive's tar
//! headers finds where each file's bytes are; the index, the manifest and the config are read
//! from there, and each missing blob streams straight from the file, hashed as it goes.

use crate::Api;
use anyhow::{Context, bail};
use futures::StreamExt as _;
use roll_crypto::sha2::Digest as _;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The largest JSON (the index, a manifest, the config) read into memory.
const MAX_JSON: u64 = 4 << 20;

const INDEX_TYPES: [&str; 2] = ["application/vnd.oci.image.index.v1+json", "application/vnd.docker.distribution.manifest.list.v2+json"];

/// What a push did.
pub(crate) struct Pushed {
    /// `<repository>@sha256:…`: what the deploy names.
    pub image: String,
    pub digest: String,
    pub layers: usize,
    pub sent_layers: usize,
    pub sent_bytes: u64,
}

pub(crate) enum Outcome {
    Pushed(Pushed),
    /// No image goes through roll's registry for this service, or this archive can't: why.
    Elsewhere(String),
}

/// A blob of the image: its digest and where its bytes are in the archive.
struct Blob {
    digest: String,
    offset: u64,
    size: u64,
}

/// The image the archive holds, as the registry gets it.
struct Image {
    manifest: Vec<u8>,
    media_type: String,
    digest: String,
    /// `os/architecture`, from the config.
    platform: Option<String>,
    config: Blob,
    layers: Vec<Blob>,
}

/// The registry login the service's environment gives (`POST …/registry-login`), renewed a
/// minute before it ends.
struct Login {
    env_path: String,
    repository: String,
    /// The package's name below the host (`<owner>/<project>/<service>`).
    name: String,
    url: String,
    password: zeroize::Zeroizing<String>,
    until: Instant,
    platform: Option<String>,
}

impl Login {
    async fn get(api: &Api, env_path: &str) -> anyhow::Result<Result<Login, String>> {
        let v = match api.refusal(reqwest::Method::POST, &format!("{env_path}/registry-login"), Some(json!({}))).await? {
            Ok(v) => v,
            Err(r) if r.code.as_deref() == Some("no_registry") => return Ok(Err(r.message)),
            // A node from before pushes through roll packages.
            Err(r) if r.status == reqwest::StatusCode::NOT_FOUND => return Ok(Err("this node takes no pushes through roll packages".into())),
            Err(r) => return Err(r.into()),
        };
        let text = |k: &str| v[k].as_str().map(str::to_string).with_context(|| format!("the registry login has no {k}"));
        // A token that may not reveal gets the login's password redacted (docs/permissions.md,
        // "Credentials in answers").
        if !v["password"].as_str().is_some_and(|p| p.starts_with("rlpk_")) {
            return Ok(Err("this token may not reveal the registry's push login".into()));
        }
        let repository = text("repository")?;
        let name = repository.split_once('/').map(|(_, n)| n.to_string()).context("the registry login's repository has no name")?;
        let ttl = v["expires_in"].as_u64().unwrap_or(300);
        Ok(Ok(Login {
            env_path: env_path.to_string(),
            name,
            repository,
            url: text("url")?.trim_end_matches('/').to_string(),
            password: zeroize::Zeroizing::new(text("password")?),
            until: Instant::now() + Duration::from_secs(ttl.saturating_sub(60)),
            platform: v["platform"].as_str().map(str::to_string),
        }))
    }

    /// The bearer for the next request, logging in again when this one is about to end.
    async fn bearer(&mut self, api: &Api) -> anyhow::Result<String> {
        if Instant::now() >= self.until {
            match Login::get(api, &self.env_path).await? {
                Ok(l) => *self = l,
                Err(why) => bail!("{why}"),
            }
        }
        Ok(format!("Bearer {}", self.password.as_str()))
    }
}

/// Push the image in `archive` (an uncompressed `docker save` tar) to the service's package and
/// return its digest, or why it goes up another way.
pub(crate) async fn push(api: &Api, env_path: &str, archive: &Path) -> anyhow::Result<Outcome> {
    let mut login = match Login::get(api, env_path).await? {
        Ok(l) => l,
        Err(why) => return Ok(Outcome::Elsewhere(why)),
    };
    let (path, want) = (archive.to_path_buf(), login.platform.clone());
    let image = match tokio::task::spawn_blocking(move || read_image(&path, want.as_deref())).await?? {
        Ok(i) => i,
        Err(why) => return Ok(Outcome::Elsewhere(why)),
    };
    // Another processor's image would only fail as "exec format error" once started.
    if let (Some(image), Some(here)) = (&image.platform, &login.platform)
        && image != here
    {
        bail!("the image is for {image}, and instances here run on {here}: build it with `docker build --platform {here} …` (or for both: `docker buildx build --platform linux/amd64,linux/arm64 …`), then deploy it again");
    }
    let mut sent: Vec<&str> = Vec::new();
    let (mut sent_layers, mut sent_bytes) = (0, 0);
    for (i, blob) in std::iter::once(&image.config).chain(&image.layers).enumerate() {
        if sent.contains(&blob.digest.as_str()) || has_blob(api, &mut login, &blob.digest).await? {
            continue;
        }
        send_blob(api, &mut login, archive, blob).await?;
        sent.push(&blob.digest);
        if i > 0 {
            sent_layers += 1;
            sent_bytes += blob.size;
        }
    }
    // Tagged with its digest's start, so a package's retention of untagged versions never takes
    // an image a deployment runs.
    let tag = &image.digest["sha256:".len().."sha256:".len() + 12];
    let url = format!("{}/v2/{}/manifests/{tag}", login.url, login.name);
    let bearer = login.bearer(api).await?;
    let res = api.http.put(&url).header("authorization", bearer).header("content-type", &image.media_type).body(image.manifest.clone()).send().await.with_context(|| format!("can't reach {}", login.url))?;
    if res.status() != reqwest::StatusCode::CREATED {
        bail!("roll's registry refused the manifest: {}", registry_error(res).await);
    }
    Ok(Outcome::Pushed(Pushed { image: format!("{}@{}", login.repository, image.digest), digest: image.digest, layers: image.layers.len(), sent_layers, sent_bytes }))
}

/// Whether the package has `digest` already.
async fn has_blob(api: &Api, login: &mut Login, digest: &str) -> anyhow::Result<bool> {
    let bearer = login.bearer(api).await?;
    let res = api.http.head(format!("{}/v2/{}/blobs/{digest}", login.url, login.name)).header("authorization", bearer).send().await.with_context(|| format!("can't reach {}", login.url))?;
    match res.status() {
        s if s.is_success() => Ok(true),
        reqwest::StatusCode::NOT_FOUND => Ok(false),
        s => bail!("roll's registry answered {s} for {digest}"),
    }
}

/// One blob, in one request: its bytes straight from the archive, hashed as they go, the request
/// failing if they aren't the digest's.
async fn send_blob(api: &Api, login: &mut Login, archive: &Path, blob: &Blob) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
    let mut f = tokio::fs::File::open(archive).await.with_context(|| format!("can't read {}", archive.display()))?;
    f.seek(std::io::SeekFrom::Start(blob.offset)).await?;
    let want = blob.digest["sha256:".len()..].to_string();
    let size = blob.size;
    let chunks = tokio_util::io::ReaderStream::new(f.take(size));
    let body = futures::stream::unfold((chunks, Some(roll_crypto::sha2::Sha256::new()), 0u64), move |(mut chunks, mut hash, mut n)| {
        let want = want.clone();
        async move {
            let h = hash.as_mut()?;
            match chunks.next().await {
                Some(Ok(c)) => {
                    h.update(&c);
                    n += c.len() as u64;
                    Some((Ok(c), (chunks, hash, n)))
                }
                Some(Err(e)) => Some((Err(e), (chunks, None, n))),
                None => {
                    let got = format!("{:x}", hash.take()?.finalize());
                    (got != want || n != size).then(|| (Err(std::io::Error::other(format!("sha256:{want} changed while it was read"))), (chunks, None, n)))
                }
            }
        }
    });
    let bearer = login.bearer(api).await?;
    let res = api
        .http
        .post(format!("{}/v2/{}/blobs/uploads/?digest={}", login.url, login.name, blob.digest))
        .header("authorization", bearer)
        .header("content-type", "application/octet-stream")
        .header("content-length", size)
        .body(reqwest::Body::wrap_stream(body))
        .send()
        .await
        .with_context(|| format!("can't send {} to {}", blob.digest, login.url))?;
    if res.status() != reqwest::StatusCode::CREATED {
        bail!("roll's registry refused {}: {}", blob.digest, registry_error(res).await);
    }
    Ok(())
}

async fn registry_error(res: reqwest::Response) -> String {
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    let e = &v["errors"][0];
    match (e["code"].as_str(), e["message"].as_str()) {
        (Some(c), Some(m)) if !m.is_empty() => format!("{c}: {m}"),
        (Some(c), _) => c.to_string(),
        _ => status.to_string(),
    }
}

/// Where each file of a tar archive's bytes are.
fn index_tar(path: &Path) -> anyhow::Result<HashMap<String, (u64, u64)>> {
    let f = std::fs::File::open(path).with_context(|| format!("can't read {}", path.display()))?;
    let mut a = tar::Archive::new(f);
    let mut files = HashMap::new();
    for e in a.entries_with_seek().with_context(|| format!("{} isn't a tar archive", path.display()))? {
        let e = e.with_context(|| format!("{} isn't a tar archive", path.display()))?;
        if e.header().entry_type().is_file() {
            let name = e.path()?.to_string_lossy().trim_start_matches("./").to_string();
            files.insert(name, (e.raw_file_position(), e.size()));
        }
    }
    Ok(files)
}

/// The image in an OCI layout archive (`docker save` since Docker 25), for the platform `want`
/// when it holds several. `Ok(Err(why))`: it isn't one this push reads.
fn read_image(path: &Path, want: Option<&str>) -> anyhow::Result<Result<Image, String>> {
    let files = index_tar(path)?;
    let read = |name: &str| -> anyhow::Result<Option<Vec<u8>>> {
        use std::io::{Read as _, Seek as _};
        let Some(&(offset, size)) = files.get(name) else { return Ok(None) };
        anyhow::ensure!(size <= MAX_JSON, "{name} is {size} bytes: at most {MAX_JSON} are read");
        let mut f = std::fs::File::open(path)?;
        f.seek(std::io::SeekFrom::Start(offset))?;
        let mut b = vec![0; size as usize];
        f.read_exact(&mut b)?;
        Ok(Some(b))
    };
    let blob_name = |d: &str| d.strip_prefix("sha256:").filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())).map(|h| format!("blobs/sha256/{h}"));
    let Some(index) = read("index.json")? else { return Ok(Err("the archive isn't an OCI layout (Docker 25 or newer saves one)".into())) };
    let index: Value = serde_json::from_slice(&index).context("the archive's index.json isn't JSON")?;
    // Descriptors of manifests whose blob is here, an index's children taken in its place, the
    // platform asked for first.
    let mut found: Vec<Value> = Vec::new();
    let mut queue: std::collections::VecDeque<Value> = index["manifests"].as_array().cloned().unwrap_or_default().into();
    let mut seen = 0;
    while let Some(d) = queue.pop_front() {
        seen += 1;
        anyhow::ensure!(seen <= 256, "the archive's index names too many manifests");
        let Some(name) = d["digest"].as_str().and_then(blob_name) else { continue };
        if INDEX_TYPES.contains(&d["mediaType"].as_str().unwrap_or_default()) {
            if let Some(b) = read(&name)? {
                let child: Value = serde_json::from_slice(&b).context("an index in the archive isn't JSON")?;
                queue.extend(child["manifests"].as_array().cloned().unwrap_or_default());
            }
        } else if files.contains_key(&name) && d["annotations"]["vnd.docker.reference.type"].is_null() && d["platform"]["os"] != "unknown" {
            // (An attestation's manifest, beside the image's in an index, is no image.)
            found.push(d);
        }
    }
    let platform_of = |d: &Value| Some(format!("{}/{}", d["platform"]["os"].as_str()?, d["platform"]["architecture"].as_str()?));
    found.sort_by_key(|d| want.is_none_or(|w| platform_of(d).as_deref() != Some(w)));
    let Some(d) = found.first() else { return Ok(Err("the archive holds no image manifest".into())) };
    let digest = d["digest"].as_str().unwrap_or_default().to_string();
    let manifest = read(&blob_name(&digest).unwrap_or_default())?.unwrap_or_default();
    anyhow::ensure!(format!("sha256:{:x}", roll_crypto::sha2::Sha256::digest(&manifest)) == digest, "the archive's manifest isn't {digest}");
    let m: Value = serde_json::from_slice(&manifest).context("the archive's manifest isn't JSON")?;
    let media_type = d["mediaType"].as_str().or(m["mediaType"].as_str()).unwrap_or("application/vnd.oci.image.manifest.v1+json").to_string();
    let blob = |d: &Value| -> anyhow::Result<Blob> {
        let digest = d["digest"].as_str().unwrap_or_default().to_string();
        let name = blob_name(&digest).with_context(|| format!("the manifest names a blob roll can't read: {digest:?}"))?;
        let &(offset, size) = files.get(&name).with_context(|| format!("the archive is missing {digest}"))?;
        Ok(Blob { digest, offset, size })
    };
    let config = blob(&m["config"])?;
    let layers = m["layers"].as_array().map(|l| l.iter().map(blob).collect::<anyhow::Result<Vec<_>>>()).transpose()?.unwrap_or_default();
    let platform = read(&blob_name(&config.digest).unwrap_or_default())?.and_then(|c| serde_json::from_slice::<Value>(&c).ok()).and_then(|c| Some(format!("{}/{}", c["os"].as_str()?, c["architecture"].as_str()?)));
    Ok(Ok(Image { manifest, media_type, digest, platform, config, layers }))
}

/// `41 MB`, `3.2 GB`: decimal, as Docker says sizes.
pub(crate) fn size(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1} GB", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{} MB", (n + 500_000) / 1_000_000),
        n if n >= 1_000 => format!("{} kB", (n + 500) / 1_000),
        n => format!("{n} B"),
    }
}

/// Whether a file is gzipped (its first two bytes).
pub(crate) fn gzipped(path: &PathBuf) -> anyhow::Result<bool> {
    use std::io::Read as _;
    let mut b = [0u8; 2];
    let n = std::fs::File::open(path).with_context(|| format!("can't read {}", path.display()))?.read(&mut b)?;
    Ok(n == 2 && b == [0x1f, 0x8b])
}
