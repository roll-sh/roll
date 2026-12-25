//! An in-process roll storage server and clients for it.
#![allow(dead_code)]

pub mod fleet;
pub mod held;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use s3_server::{Config, Server};
use s3_store::{Store, StoreConfig};
use roll_crypto::sha2::{Digest, Sha256};
use std::sync::Arc;

pub const ACCESS: &str = "rolltestadmin";
pub const SECRET: &str = "rolltestsecret0123456789";
pub const REGION: &str = "us-east-1";

pub struct TestServer {
    pub store: Arc<Store>,
    pub endpoint: String,
    pub port: u16,
    pub client: Client,
    pub dir: tempfile::TempDir,
}

pub async fn start() -> TestServer {
    start_with(|_| {}).await
}

pub async fn start_with(tweak: impl FnOnce(&mut Config)) -> TestServer {
    start_full(|_| {}, tweak).await.0
}

/// A server with tweaked store and server configuration; also returns the `Server`.
pub async fn start_full(store_tweak: impl FnOnce(&mut StoreConfig), tweak: impl FnOnce(&mut Config)) -> (TestServer, Arc<Server>) {
    let dir = tempfile::tempdir().unwrap();
    let backend = s3_store::test_backend("s3-server").await;
    let mut scfg = StoreConfig::new(dir.path().join("meta")).manual();
    store_tweak(&mut scfg);
    let store = Store::open(scfg, backend).await.unwrap();
    store.ensure_key(ACCESS, SECRET, "admin").await.unwrap();
    let mut cfg = Config { spool_dir: dir.path().to_path_buf(), ..Config::default() };
    tweak(&mut cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = Server::new(store.clone(), cfg);
    let serving = server.clone();
    tokio::spawn(async move { s3_server::serve(listener, serving).await.unwrap() });
    let endpoint = format!("http://127.0.0.1:{port}");
    let client = client(&endpoint, ACCESS, SECRET);
    (TestServer { store, endpoint, port, client, dir }, server)
}

/// The SDK aborts a body that moves less than a byte a second for a few seconds ("stalled
/// stream protection"). On a heavily loaded test machine a starved test process trips it, which
/// says nothing about the server, so the test clients don't use it.
fn no_stall_check() -> aws_sdk_s3::config::StalledStreamProtectionConfig {
    aws_sdk_s3::config::StalledStreamProtectionConfig::disabled()
}

pub fn client(endpoint: &str, access: &str, secret: &str) -> Client {
    let conf = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_url(endpoint)
        .credentials_provider(Credentials::new(access, secret, None, None, "test"))
        .force_path_style(true)
        .stalled_stream_protection(no_stall_check())
        .build();
    Client::from_conf(conf)
}

/// Sends every request to 127.0.0.1:`port` whatever its host (`Host` stays the host the SDK
/// made, e.g. `<access point>-<account>.localhost:<port>` or `<account>.localhost:<port>` for
/// S3 Control), the way DNS for those names would.
#[derive(Debug)]
pub struct Loopback(pub u16);

impl aws_sdk_s3::config::Intercept for Loopback {
    fn name(&self) -> &'static str {
        "Loopback"
    }

    fn modify_before_transmit(
        &self,
        ctx: &mut aws_sdk_s3::config::interceptors::BeforeTransmitInterceptorContextMut<'_>,
        _rc: &aws_sdk_s3::config::RuntimeComponents,
        _cfg: &mut aws_sdk_s3::config::ConfigBag,
    ) -> Result<(), aws_sdk_s3::error::BoxError> {
        let req = ctx.request_mut();
        let uri = req.uri().to_string();
        let rest = uri.split_once("://").map(|(_, r)| r).unwrap_or(&uri);
        let authority = rest.split('/').next().unwrap_or_default().to_string();
        req.headers_mut().insert("host", authority.clone());
        let to = uri.replacen(&authority, &format!("127.0.0.1:{}", self.0), 1);
        req.set_uri(to.as_str())?;
        Ok(())
    }
}

/// An S3 client that addresses buckets by host (ARNs become `<name>-<account>.localhost`).
pub fn host_client(port: u16, access: &str, secret: &str) -> Client {
    let conf = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_url(format!("http://localhost:{port}"))
        .credentials_provider(Credentials::new(access, secret, None, None, "test"))
        .interceptor(Loopback(port))
        .stalled_stream_protection(no_stall_check())
        .build();
    Client::from_conf(conf)
}

/// An S3 Control client for the server (`<account>.localhost` hosts).
pub fn control_client(port: u16, access: &str, secret: &str) -> aws_sdk_s3control::Client {
    let conf = aws_sdk_s3control::Config::builder()
        .behavior_version(aws_sdk_s3control::config::BehaviorVersion::latest())
        .region(aws_sdk_s3control::config::Region::new(REGION))
        .endpoint_url(format!("http://localhost:{port}"))
        .credentials_provider(aws_sdk_s3control::config::Credentials::new(access, secret, None, None, "test"))
        .interceptor(Loopback(port))
        .build();
    aws_sdk_s3control::Client::from_conf(conf)
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

pub fn md5_hex(b: &[u8]) -> String {
    use md5::Digest as _;
    hex::encode(md5::Md5::digest(b))
}

pub fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Deterministic test data.
pub fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| ((i as u64 * 31 + seed as u64 * 7) % 251) as u8).collect()
}

/// A raw request signed with SigV4 (every given header signed). `payload_hash` defaults to the
/// body's SHA-256.
pub struct Raw<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub headers: Vec<(&'a str, String)>,
    pub body: Vec<u8>,
    pub payload_hash: Option<String>,
    /// Signing time (Unix seconds), now by default.
    pub at: Option<i64>,
}

impl<'a> Raw<'a> {
    pub fn new(method: &'a str, path: &'a str) -> Self {
        Self { method, path, query: "", headers: Vec::new(), body: Vec::new(), payload_hash: None, at: None }
    }

    /// The `Authorization` value and the headers to send.
    pub fn sign(&self, t: &TestServer, access: &str, secret: &str) -> (String, Vec<(String, String)>) {
        let host = format!("127.0.0.1:{}", t.port);
        let amz_date = s3_proto::time::amz_date(self.at.unwrap_or_else(now_s));
        let hash = self.payload_hash.clone().unwrap_or_else(|| sha256_hex(&self.body));
        let mut headers: Vec<(String, String)> = vec![("host".into(), host), ("x-amz-date".into(), amz_date), ("x-amz-content-sha256".into(), hash)];
        headers.extend(self.headers.iter().map(|(k, v)| (k.to_string(), v.clone())));
        let refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let auth = s3_proto::sigv4::authorization(self.method, self.path, self.query, &refs, access, secret, REGION);
        (auth, headers)
    }

    pub async fn send(self, t: &TestServer) -> reqwest::Response {
        self.send_as(t, ACCESS, SECRET).await
    }

    pub async fn send_as(self, t: &TestServer, access: &str, secret: &str) -> reqwest::Response {
        let body = self.body.clone();
        self.request(t, access, secret).body(body).send().await.unwrap()
    }

    /// The signed request without its body (to send a streamed one).
    pub fn request(&self, t: &TestServer, access: &str, secret: &str) -> reqwest::RequestBuilder {
        let (auth, headers) = self.sign(t, access, secret);
        let url = if self.query.is_empty() { format!("{}{}", t.endpoint, self.path) } else { format!("{}{}?{}", t.endpoint, self.path, self.query) };
        let mut req = reqwest::Client::new().request(reqwest::Method::from_bytes(self.method.as_bytes()).unwrap(), url).header("authorization", auth);
        for (k, v) in headers {
            if k != "host" {
                req = req.header(k, v);
            }
        }
        req
    }

    /// Send over a bare connection with this `content-length` (whatever the body's size), so
    /// lengths and bodies can disagree. `half_close`: shut the write side after the body.
    pub async fn send_tcp(self, t: &TestServer, content_length: u64, half_close: bool) -> (u16, String) {
        let (auth, headers) = self.sign(t, ACCESS, SECRET);
        let target = if self.query.is_empty() { self.path.to_string() } else { format!("{}?{}", self.path, self.query) };
        let mut head = format!("{} {target} HTTP/1.1\r\nauthorization: {auth}\r\ncontent-length: {content_length}\r\n", self.method);
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        tcp(t, &head, &self.body, half_close).await
    }
}

/// Write `head` (request line and headers, each ending in CRLF) and `body` on a new connection;
/// returns the response status (0 if the server just closed) and everything after the headers.
pub async fn tcp(t: &TestServer, head: &str, body: &[u8], half_close: bool) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", t.port)).await.unwrap();
    let _ = s.write_all(format!("{head}connection: close\r\n\r\n").as_bytes()).await;
    let _ = s.write_all(body).await;
    if half_close {
        let _ = s.shutdown().await;
    }
    let mut out = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), s.read_to_end(&mut out)).await.expect("the server answers or closes");
    let text = String::from_utf8_lossy(&out).into_owned();
    let status = text.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    (status, text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default())
}

/// Status and S3 error code of a raw response.
pub async fn status_code(r: reqwest::Response) -> (u16, String) {
    let status = r.status().as_u16();
    (status, error_code(&r.text().await.unwrap()))
}

/// The `<Code>` of an S3 XML error body.
pub fn error_code(body: &str) -> String {
    body.split("<Code>").nth(1).and_then(|s| s.split("</Code>").next()).unwrap_or_default().to_string()
}
