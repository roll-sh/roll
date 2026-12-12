//! A builder's images as an OCI layout on disk, and the registry on loopback that hands one of
//! them to the Docker daemon for one pull (docs/apps/README.md, "Images into the daemon").
//!
//! - `buildx --load` sends the whole image to the daemon as a tarball on every build. Exported to
//!   a layout kept per builder instead (`--output type=oci,tar=false`), only blobs the layout
//!   lacks are written.
//! - The daemon then pulls the image by digest from [`OnePull`]: it skips the layers it has and
//!   checks each one it takes against its digest, so a missing or damaged blob fails the pull
//!   and leaves no image. A `docker load` of a partial archive exits 0 with an image that can't
//!   run, so it's never used for this.
//! - The registry listens on 127.0.0.1, on a port the kernel picks, only while its one pull runs.
//!   It answers only GET and HEAD, for one repository named by a random token, and only the
//!   manifests and blobs reachable from that pull's root (no tags, no listing, nothing else in
//!   the layout).
//! - Every read is sized by the file on disk. A manifest is read whole only up to
//!   [`MANIFEST_MAX`], and a blob is served at its descriptor's length, only when the file has
//!   exactly that length.
//! - Builds never reach it. BuildKit runs in a container on a network with no address of the
//!   host's, and a container's 127.0.0.1 is its own.

use anyhow::Context;
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::Frame;
use hyper::{Method, Request, Response, StatusCode};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The largest manifest or index read (the distribution spec's limit for a manifest a registry
/// must accept is 4 MiB).
pub const MANIFEST_MAX: u64 = 4 << 20;

/// The most descriptors one image may reach (an index's manifests, a manifest's config and
/// layers).
const DESCRIPTORS_MAX: usize = 4096;

/// What the pull's repository is called (`127.0.0.1:<port>/roll-apps-pull/<token>`).
pub const REPOSITORY_PREFIX: &str = "roll-apps-pull/";

/// How long a connection may take to send its request's head.
const HEAD_WITHIN: Duration = Duration::from_secs(10);

/// One thing the pull may fetch.
#[derive(Clone, Debug, PartialEq)]
enum Served {
    /// An index or manifest, at `manifests/<digest>`.
    Manifest { media_type: String, size: u64 },
    /// A config or layer, at `blobs/<digest>`.
    Blob { size: u64 },
}

/// One image of a layout: its root (an index or a manifest) and everything that root reaches.
pub struct Image {
    dir: PathBuf,
    root: String,
    served: HashMap<String, Served>,
}

/// `sha256:<64 lowercase hex>`, the only digests a layout written by BuildKit has.
fn hex_of(digest: &str) -> Option<&str> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then_some(hex)
}

fn blob_path(dir: &Path, digest: &str) -> Option<PathBuf> {
    Some(dir.join("blobs").join("sha256").join(hex_of(digest)?))
}

/// A blob of the layout opened for reading, never through a symbolic link.
fn open_blob(dir: &Path, digest: &str) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = blob_path(dir, digest).ok_or_else(|| std::io::Error::other("not a sha256 digest"))?;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)
}

impl Image {
    /// The image `root` names in the layout at `dir`. Its manifests are read (each at most
    /// [`MANIFEST_MAX`], checked against its digest); its configs and layers only listed, so a
    /// missing one is found by the pull.
    pub fn open(dir: &Path, root: &str) -> anyhow::Result<Image> {
        use roll_crypto::sha2::{Digest, Sha256};
        anyhow::ensure!(hex_of(root).is_some(), "{root} isn't a sha256 digest");
        let mut served = HashMap::new();
        // A manifest to read: its digest, its descriptor's size and media type when a parent gave
        // them, and how deep it is.
        type Todo = (String, Option<(u64, String)>, u8);
        let mut todo: Vec<Todo> = vec![(root.to_string(), None, 0)];
        while let Some((digest, described, depth)) = todo.pop() {
            anyhow::ensure!(depth <= 2, "{digest}: manifests nested too deep");
            let mut bytes = Vec::new();
            let f = open_blob(dir, &digest).with_context(|| format!("manifest {digest}"))?;
            f.take(MANIFEST_MAX + 1).read_to_end(&mut bytes).with_context(|| format!("manifest {digest}"))?;
            anyhow::ensure!(bytes.len() as u64 <= MANIFEST_MAX, "manifest {digest} is larger than {MANIFEST_MAX} bytes");
            anyhow::ensure!(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))) == digest, "manifest {digest} doesn't match its digest");
            let m: serde_json::Value = serde_json::from_slice(&bytes).with_context(|| format!("manifest {digest}"))?;
            let index = m.get("manifests").is_some();
            let media_type = match (m["mediaType"].as_str(), &described) {
                (Some(t), _) => t.to_string(),
                (None, Some((_, t))) => t.clone(),
                (None, None) if index => "application/vnd.oci.image.index.v1+json".to_string(),
                (None, None) => "application/vnd.oci.image.manifest.v1+json".to_string(),
            };
            if let Some((size, _)) = &described {
                anyhow::ensure!(*size == bytes.len() as u64, "manifest {digest} isn't the size its index says");
            }
            served.insert(digest.clone(), Served::Manifest { media_type, size: bytes.len() as u64 });
            let descriptor = |d: &serde_json::Value| -> anyhow::Result<(String, u64, String)> {
                let digest = d["digest"].as_str().filter(|x| hex_of(x).is_some()).ok_or_else(|| anyhow::anyhow!("a descriptor without a sha256 digest"))?;
                let size = d["size"].as_u64().ok_or_else(|| anyhow::anyhow!("{digest}: a descriptor without a size"))?;
                Ok((digest.to_string(), size, d["mediaType"].as_str().unwrap_or_default().to_string()))
            };
            if index {
                for d in m["manifests"].as_array().map(Vec::as_slice).unwrap_or_default() {
                    let (digest, size, media_type) = descriptor(d)?;
                    anyhow::ensure!(size <= MANIFEST_MAX, "manifest {digest} is larger than {MANIFEST_MAX} bytes");
                    if !served.contains_key(&digest) {
                        todo.push((digest, Some((size, media_type)), depth + 1));
                    }
                }
            } else {
                let layers = m["layers"].as_array().map(Vec::as_slice).unwrap_or_default();
                for d in std::iter::once(&m["config"]).chain(layers) {
                    let (digest, size, _) = descriptor(d)?;
                    served.entry(digest).or_insert(Served::Blob { size });
                }
            }
            anyhow::ensure!(served.len() + todo.len() <= DESCRIPTORS_MAX, "the image reaches more than {DESCRIPTORS_MAX} blobs");
        }
        Ok(Image { dir: dir.to_path_buf(), root: root.to_string(), served })
    }

    /// Every digest it reaches, its root's included.
    pub fn digests(&self) -> HashSet<String> {
        self.served.keys().cloned().collect()
    }

    /// Served on 127.0.0.1 for one pull, until the [`OnePull`] drops.
    pub async fn serve(self) -> anyhow::Result<OnePull> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.context("the loopback registry's port")?;
        let port = listener.local_addr()?.port();
        let repository = format!("{REPOSITORY_PREFIX}{}", crate::model::random(26));
        let reference = format!("127.0.0.1:{port}/{repository}@{}", self.root);
        let (sent, requests) = (Arc::new(std::sync::atomic::AtomicU64::new(0)), Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let registry = Arc::new(Registry { image: self, prefix: format!("/v2/{repository}/"), sent: sent.clone(), requests: requests.clone() });
        let task = tokio::spawn(async move {
            // Dropped with the task: every connection ends with the pull.
            let mut connections = tokio::task::JoinSet::new();
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    // Out of descriptors, say: not a busy loop.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                connections.spawn(connection(registry.clone(), stream));
                while connections.try_join_next().is_some() {}
            }
        });
        Ok(OnePull { reference, task, sent, requests })
    }
}

/// An image served for one pull, at [`OnePull::reference`]; the registry stops when this drops.
pub struct OnePull {
    /// `127.0.0.1:<port>/roll-apps-pull/<token>@sha256:…`.
    pub reference: String,
    task: tokio::task::JoinHandle<()>,
    sent: Arc<std::sync::atomic::AtomicU64>,
    requests: Arc<std::sync::atomic::AtomicU64>,
}

impl OnePull {
    /// The bytes of blobs sent so far: what the daemon didn't have.
    pub fn sent(&self) -> u64 {
        self.sent.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The requests answered so far (none: the daemon never reached the registry).
    pub fn requests(&self) -> u64 {
        self.requests.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for OnePull {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Registry {
    image: Image,
    /// `/v2/<repository>/`.
    prefix: String,
    sent: Arc<std::sync::atomic::AtomicU64>,
    requests: Arc<std::sync::atomic::AtomicU64>,
}

type Body = UnsyncBoxBody<Bytes, std::io::Error>;

fn empty(status: StatusCode) -> Response<Body> {
    let mut r = Response::new(Empty::new().map_err(|e| match e {}).boxed_unsync());
    *r.status_mut() = status;
    r
}

/// One connection. A TLS handshake (the daemon tries HTTPS first, even on loopback) gets a plain
/// `HTTP/1.1 400`, which is what makes containerd's resolver go on over HTTP.
async fn connection(registry: Arc<Registry>, mut stream: tokio::net::TcpStream) {
    let mut first = [0u8; 1];
    match tokio::time::timeout(HEAD_WITHIN, stream.peek(&mut first)).await {
        Ok(Ok(1)) => {}
        _ => return,
    }
    if first[0] == 0x16 {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        let _ = stream.shutdown().await;
        return;
    }
    let service = hyper::service::service_fn(move |req| {
        let registry = registry.clone();
        async move { Ok::<_, std::convert::Infallible>(registry.answer(&req).await) }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(HEAD_WITHIN)
        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
        .await;
}

impl Registry {
    async fn answer<B>(&self, req: &Request<B>) -> Response<Body> {
        self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if req.method() != Method::GET && req.method() != Method::HEAD {
            let mut r = empty(StatusCode::METHOD_NOT_ALLOWED);
            r.headers_mut().insert("allow", "GET, HEAD".parse().expect("a header value"));
            return r;
        }
        let path = req.uri().path();
        // The API's version check (a daemon on the classic image store asks it first).
        if path == "/v2/" {
            let mut r = empty(StatusCode::OK);
            r.headers_mut().insert("docker-distribution-api-version", "registry/2.0".parse().expect("a header value"));
            return r;
        }
        let Some((kind, digest)) = path.strip_prefix(&self.prefix).and_then(|p| p.split_once('/')) else { return empty(StatusCode::NOT_FOUND) };
        let (media_type, size) = match (kind, self.image.served.get(digest)) {
            ("manifests", Some(Served::Manifest { media_type, size })) => (media_type.as_str(), *size),
            ("blobs", Some(Served::Blob { size })) => ("application/octet-stream", *size),
            _ => return empty(StatusCode::NOT_FOUND),
        };
        let file = match open_blob(&self.image.dir, digest).and_then(|f| f.metadata().map(|m| (f, m))) {
            Ok((f, m)) if m.is_file() && m.len() == size => tokio::fs::File::from_std(f),
            _ => return empty(StatusCode::NOT_FOUND),
        };
        let body = if req.method() == Method::HEAD {
            Empty::new().map_err(|e| match e {}).boxed_unsync()
        } else if let Served::Manifest { .. } = self.image.served[digest] {
            let mut bytes = Vec::new();
            match file.take(size).read_to_end(&mut bytes).await {
                Ok(_) if bytes.len() as u64 == size => Full::new(Bytes::from(bytes)).map_err(|e| match e {}).boxed_unsync(),
                _ => return empty(StatusCode::NOT_FOUND),
            }
        } else {
            StreamBody::new(chunks(file.take(size), self.sent.clone())).boxed_unsync()
        };
        let mut r = Response::new(body);
        let h = r.headers_mut();
        h.insert("content-type", media_type.parse().unwrap_or_else(|_| "application/octet-stream".parse().expect("a header value")));
        h.insert("content-length", size.into());
        h.insert("docker-content-digest", digest.parse().expect("a digest is a header value"));
        r
    }
}

/// A file as body frames of at most 256 KiB, as it's read.
fn chunks(file: tokio::io::Take<tokio::fs::File>, sent: Arc<std::sync::atomic::AtomicU64>) -> impl futures::Stream<Item = std::io::Result<Frame<Bytes>>> {
    futures::stream::try_unfold(file, move |mut file| {
        let sent = sent.clone();
        async move {
        let mut buf = vec![0u8; 256 << 10];
        let n = file.read(&mut buf).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.truncate(n);
        sent.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Some((Frame::data(Bytes::from(buf)), file)))
        }
    })
}

/// Why [`into_daemon`] didn't put the image in the daemon.
#[derive(Debug)]
pub enum PullError {
    /// The registry got no request: the daemon can't reach this host's loopback (the node's
    /// fault, not the image's).
    Unreached(anyhow::Error),
    /// The image's own: it couldn't be served (too deep, too many descriptors, a damaged
    /// manifest), or the daemon refused what it pulled (a missing blob, another platform's).
    Image(anyhow::Error),
    /// The build was canceled.
    Canceled,
}

impl std::fmt::Display for PullError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PullError::Unreached(e) | PullError::Image(e) => write!(f, "{e:#}"),
            PullError::Canceled => f.write_str("canceled"),
        }
    }
}

impl std::error::Error for PullError {}

/// The image `root` of the layout at `dir` into the daemon as `tag`: pulled by digest from a
/// [`OnePull`] within `within` (or until `cancel`), then given its name. The pull's own name is
/// removed whatever happened, so a failed pull leaves nothing. What the image reaches, for
/// [`prune`], and the bytes of blobs the daemon took.
pub async fn into_daemon(dir: &Path, root: &str, tag: &str, within: Duration, cancel: &tokio_util::sync::CancellationToken) -> Result<(HashSet<String>, u64), PullError> {
    let (dir_, root_) = (dir.to_path_buf(), root.to_string());
    let image = tokio::task::spawn_blocking(move || Image::open(&dir_, &root_)).await.map_err(|e| PullError::Image(e.into()))?.map_err(PullError::Image)?;
    let digests = image.digests();
    let pull = image.serve().await.map_err(PullError::Unreached)?;
    let r = pull.reference.clone();
    let args = ["pull", "-q", r.as_str()];
    let pulled = tokio::select! {
        p = super::docker::docker_within(&args, Some(within)) => p.map_err(|e| match pull.requests() {
            0 => PullError::Unreached(e),
            _ => PullError::Image(e),
        }),
        _ = cancel.cancelled() => Err(PullError::Canceled),
    };
    let sent = pull.sent();
    drop(pull);
    let named = match pulled {
        Ok(_) => super::docker::docker(&["tag", &r, tag]).await.map(|_| ()).map_err(PullError::Image),
        Err(e) => Err(e),
    };
    let _ = super::docker::docker(&["image", "rm", &r]).await;
    named?;
    Ok((digests, sent))
}

/// After a pull, with no build writing to the layout at `dir`: its index (buildx adds an entry
/// each export, and nothing here reads it), unfinished writes and every blob `keep` doesn't name
/// go. The daemon has the image now; only its blobs spare the next export writing them again.
pub fn prune(dir: &Path, keep: &HashSet<String>) {
    let _ = std::fs::remove_file(dir.join("index.json"));
    let _ = std::fs::remove_dir_all(dir.join("ingest"));
    let blobs = dir.join("blobs").join("sha256");
    let Ok(listed) = std::fs::read_dir(&blobs) else { return };
    for e in listed.filter_map(|e| e.ok()) {
        let Ok(hex) = e.file_name().into_string() else { continue };
        if !keep.contains(&format!("sha256:{hex}")) {
            let _ = std::fs::remove_file(blobs.join(hex));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roll_crypto::sha2::{Digest, Sha256};

    fn put(dir: &Path, bytes: &[u8]) -> (String, u64) {
        let hex = hex::encode(Sha256::digest(bytes));
        std::fs::create_dir_all(dir.join("blobs/sha256")).unwrap();
        std::fs::write(dir.join("blobs/sha256").join(&hex), bytes).unwrap();
        (format!("sha256:{hex}"), bytes.len() as u64)
    }

    /// An index → manifest → config and layer, in `dir`.
    fn image(dir: &Path, layer: &[u8]) -> (String, String, String) {
        let (layer, lsize) = put(dir, layer);
        let (config, csize) = put(dir, br#"{"architecture":"amd64","os":"linux"}"#);
        let manifest = serde_json::json!({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config, "size": csize},
            "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": layer, "size": lsize}]});
        let (manifest, msize) = put(dir, manifest.to_string().as_bytes());
        let index = serde_json::json!({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [{"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": manifest, "size": msize}]});
        (put(dir, index.to_string().as_bytes()).0, manifest, layer)
    }

    /// One raw request's answer: its status line and body.
    async fn ask(port: u16, raw: &[u8]) -> (String, Vec<u8>) {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(raw).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
        let text = String::from_utf8_lossy(&out).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        (head.lines().next().unwrap_or_default().to_string(), body.as_bytes().to_vec())
    }

    #[tokio::test]
    async fn the_registry_serves_one_image_to_get_and_head_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (root, manifest, layer) = image(dir.path(), b"the layer");
        let (other_root, _, other_layer) = image(dir.path(), b"another image's layer");
        let pull = Image::open(dir.path(), &root).unwrap().serve().await.unwrap();
        let (addr, rest) = pull.reference.split_once('/').unwrap();
        let (repo, at) = rest.split_once('@').unwrap();
        assert_eq!((addr.split(':').next(), at), (Some("127.0.0.1"), root.as_str()));
        let port: u16 = addr.split(':').nth(1).unwrap().parse().unwrap();
        let req = |method: &str, path: &str| format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").into_bytes();
        // Its own manifests and blobs, by digest.
        let (status, body) = ask(port, &req("GET", &format!("/v2/{repo}/blobs/{layer}"))).await;
        assert_eq!((status.as_str(), body.as_slice()), ("HTTP/1.1 200 OK", b"the layer".as_slice()));
        assert_eq!(ask(port, &req("HEAD", &format!("/v2/{repo}/manifests/{root}"))).await.0, "HTTP/1.1 200 OK");
        assert_eq!(ask(port, &req("GET", &format!("/v2/{repo}/manifests/{manifest}"))).await.0, "HTTP/1.1 200 OK");
        // Not another manifest or blob in the layout, nor a tag, a blob as a manifest, another
        // repository's path or a path out of the layout.
        for path in [
            format!("/v2/{repo}/manifests/{other_root}"),
            format!("/v2/{repo}/blobs/{other_layer}"),
            format!("/v2/{repo}/manifests/latest"),
            format!("/v2/{repo}/manifests/{layer}"),
            format!("/v2/{REPOSITORY_PREFIX}other/blobs/{layer}"),
            format!("/v2/{repo}/blobs/../../index.json"),
            "/v2/_catalog".to_string(),
        ] {
            assert_eq!(ask(port, &req("GET", &path)).await.0, "HTTP/1.1 404 Not Found", "{path}");
        }
        // Nothing but GET and HEAD.
        for method in ["PUT", "POST", "DELETE", "PATCH"] {
            assert_eq!(ask(port, &req(method, &format!("/v2/{repo}/blobs/{layer}"))).await.0, "HTTP/1.1 405 Method Not Allowed", "{method}");
        }
        // A TLS hello gets plain HTTP back (containerd goes on over HTTP).
        assert!(ask(port, &[0x16, 3, 1, 0, 0]).await.0.starts_with("HTTP/1.1 400"));
        // A blob whose file isn't its descriptor's length isn't served.
        std::fs::write(blob_path(dir.path(), &layer).unwrap(), b"the layer, longer").unwrap();
        assert_eq!(ask(port, &req("GET", &format!("/v2/{repo}/blobs/{layer}"))).await.0, "HTTP/1.1 404 Not Found");
        // Gone with the pull.
        drop(pull);
        let mut closed = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                closed = true;
                break;
            }
        }
        assert!(closed, "the registry still listens after its pull");
        // A manifest that doesn't match its digest is refused before anything is served.
        std::fs::write(blob_path(dir.path(), &manifest).unwrap(), b"{}").unwrap();
        assert!(Image::open(dir.path(), &root).is_err());
    }
}
