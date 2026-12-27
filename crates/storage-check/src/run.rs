//! One run: its keys, its clients, its other processes, and what it found.

use crate::wire::{Kind, Meter, Tally, Wire};
use anyhow::{Context, Result, bail, ensure};
use http::Method;
use object_store::aws::{AmazonS3, AwsAuthorizer};
use object_store::client::{HttpClient, HttpConnector, HttpRequestBody};
use object_store::prefix::PrefixStore;
use object_store::{ClientOptions, ObjectStore};
use parking_lot::Mutex;
use pg_storage::Objects;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};

/// Everything this program ever writes is under it.
pub const ROOT: &str = "dblog-test/";

#[derive(Clone, Debug)]
pub struct Place {
    pub bucket: String,
    pub endpoint: Option<String>,
    pub region: String,
}

pub struct Run {
    pub place: Place,
    /// `dblog-test/<run>/`
    pub prefix: String,
    pub meter: Arc<Meter>,
    http: HttpClient,
    found: Mutex<Vec<String>>,
}

impl Run {
    /// `other`: this is another process of a run ([`Run::process`]).
    pub fn new(place: Place, prefix: String, requests: u64, bytes: u64, other: bool) -> Result<Run> {
        let meter = Meter::new(&place.bucket, &prefix, requests, bytes, other);
        let http = Wire::new(meter.clone()).connect(&ClientOptions::new().with_allow_http(true))?;
        Ok(Run { place, prefix, meter, http, found: Mutex::default() })
    }

    /// The bucket as production's client sees it, with every key as it is.
    pub fn bucket(&self) -> Result<AmazonS3> {
        let b = pg_storage::objects::s3_builder(&self.place.bucket, Some(&self.place.region), self.place.endpoint.as_deref())?;
        Ok(b.with_http_connector(Wire::new(self.meter.clone())).build()?)
    }

    /// A part of the run's keys: what a product takes for the whole bucket.
    pub fn store(&self, part: &str) -> Result<Arc<dyn ObjectStore>> {
        Ok(Arc::new(PrefixStore::new(self.bucket()?, format!("{}{part}", self.prefix))))
    }

    pub fn objects(&self, part: &str) -> Result<Objects> {
        Ok(Objects::over(self.store(part)?, part))
    }

    pub async fn log(&self, part: &str, node: &str, cfg: LogConfig) -> Result<Arc<Log>> {
        Ok(Log::start(node, self.objects(part)?, cfg).await?)
    }

    pub fn ok(&self, what: impl AsRef<str>) {
        println!("  ok    {}", what.as_ref());
    }

    /// Something to know that isn't wrong.
    pub fn note(&self, what: impl AsRef<str>) {
        println!("  note  {}", what.as_ref());
    }

    pub fn wrong(&self, what: impl AsRef<str>) {
        println!("  WRONG {}", what.as_ref());
        self.found.lock().push(what.as_ref().into());
    }

    pub fn expect(&self, right: bool, what: impl AsRef<str>) {
        if right { self.ok(what) } else { self.wrong(what) }
    }

    pub fn found(&self) -> Vec<String> {
        self.found.lock().clone()
    }

    /// A request object_store has no call for, to the bucket itself.
    async fn ask(&self, method: Method, key: &str, query: &str) -> Result<(u16, String)> {
        let host = self.place.endpoint.clone().unwrap_or_else(|| format!("https://s3.{}.amazonaws.com", self.place.region));
        let slash = if key.is_empty() { "" } else { "/" };
        let url = format!("{}/{}{slash}{key}?{query}", host.trim_end_matches('/'), self.place.bucket);
        let mut r = http::Request::builder().method(method).uri(url).body(HttpRequestBody::empty())?;
        let who = self.bucket()?.credentials().get_credential().await?;
        AwsAuthorizer::new(&who, "s3", &self.place.region).try_authorize(&mut r, None)?;
        let r = self.http.execute(r).await?;
        let status = r.status().as_u16();
        Ok((status, String::from_utf8_lossy(&r.into_body().bytes().await?).into_owned()))
    }

    /// Uploads in parts that were begun under the run's keys and never ended: (key, upload id). A
    /// thousand of them at most.
    pub async fn unfinished(&self) -> Result<Vec<(String, String)>> {
        let prefix = self.prefix.replace('/', "%2F");
        let body = self.list("unfinished uploads", &format!("max-uploads=1000&prefix={prefix}&uploads=")).await?;
        let all = body.split("<Upload>").skip(1).filter_map(|u| Some((tag(u, "Key")?, tag(u, "UploadId")?)));
        Ok(all.filter(|(key, _)| key.starts_with(&self.prefix)).collect())
    }

    /// What a bucket with versions still has of the run's keys, delete markers too: (key, version). A
    /// thousand of them at most. Without versions: nothing but objects that are there.
    pub async fn versions(&self) -> Result<Vec<(String, String)>> {
        let prefix = self.prefix.replace('/', "%2F");
        let body = self.list("old versions", &format!("max-keys=1000&prefix={prefix}&versions=")).await?;
        let all = body.split("<Version>").flat_map(|v| v.split("<DeleteMarker>")).skip(1).filter_map(|v| Some((tag(v, "Key")?, tag(v, "VersionId")?)));
        Ok(all.filter(|(key, _)| key.starts_with(&self.prefix)).collect())
    }

    async fn list(&self, what: &str, query: &str) -> Result<String> {
        let (status, body) = self.ask(Method::GET, "", query).await?;
        ensure!(status == 200, "listing {what}: {status} {}", body.chars().take(300).collect::<String>());
        Ok(body)
    }

    pub async fn abort(&self, key: &str, id: &str) -> Result<()> {
        self.remove(key, "uploadId", id).await
    }

    pub async fn delete_version(&self, key: &str, version: &str) -> Result<()> {
        self.remove(key, "versionId", version).await
    }

    async fn remove(&self, key: &str, what: &str, id: &str) -> Result<()> {
        let id: String = id.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect();
        let (status, body) = self.ask(Method::DELETE, key, &format!("{what}={id}")).await?;
        ensure!(status < 300 || status == 404, "removing {key} ({what}): {status} {}", body.chars().take(300).collect::<String>());
        Ok(())
    }

    /// Another process of this program, on the same keys. `requests`: what it may send. It ends with this
    /// one, however this one ends: its input is closed then.
    pub fn process(&self, what: &str, part: &str, node: &str, requests: u64) -> Result<Process> {
        let mut c = Command::new(std::env::current_exe()?);
        c.args(["other", what, "--prefix", &self.prefix, "--part", part, "--node", node]).args(["--requests", &requests.to_string()]);
        if self.place.endpoint.as_ref().is_none_or(|e| e.contains("amazonaws.com")) {
            c.arg("--aws");
        }
        let mut child = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).kill_on_drop(true).spawn()?;
        let out = BufReader::new(child.stdout.take().context("its output")?).lines();
        self.meter.lend(requests, OTHERS_BYTES);
        Ok(Process { child, out, meter: self.meter.clone(), lent: requests, used: Tally::default(), may_have: 0, ended: false, said: Vec::new() })
    }
}

/// What another process may send and read.
pub const OTHERS_BYTES: u64 = 200 << 20;

fn tag(s: &str, tag: &str) -> Option<String> {
    Some(s.split_once(&format!("<{tag}>"))?.1.split_once(&format!("</{tag}>"))?.0.to_string())
}

/// Another process. Each line it prints is `<requests it used> <what it says>`, or `!<n>`: it may send so many.
pub struct Process {
    child: Child,
    out: Lines<BufReader<ChildStdout>>,
    meter: Arc<Meter>,
    lent: u64,
    used: Tally,
    may_have: u64,
    /// By itself, and in good order: then `used` is all.
    ended: bool,
    pub said: Vec<String>,
}

impl Process {
    /// Hear it for so long, until it ends, or until it says `until`. True: it said that.
    pub async fn hear(&mut self, within: Duration, until: &str) -> Result<bool> {
        let end = Instant::now() + within;
        loop {
            let line = match tokio::time::timeout(end.saturating_duration_since(Instant::now()), self.out.next_line()).await {
                Err(_) | Ok(Ok(None)) => return Ok(false),
                Ok(line) => line?.expect("just looked"),
            };
            let Some((used, said)) = line.split_once(' ') else { bail!("another process says {line:?}") };
            self.used = decode(used).with_context(|| format!("another process says {line:?}"))?;
            if let Some(n) = said.strip_prefix('!') {
                self.may_have = n.parse()?;
                continue;
            }
            self.said.push(said.to_string());
            if said == until {
                return Ok(true);
            }
        }
    }

    /// `kill -9`, and hear what it had said.
    pub async fn kill(mut self) -> Result<Vec<String>> {
        self.child.start_kill()?;
        self.child.wait().await?;
        self.hear(Duration::from_secs(10), "").await?;
        Ok(std::mem::take(&mut self.said))
    }

    /// Wait for its end.
    pub async fn end(mut self, within: Duration) -> Result<Vec<String>> {
        self.hear(within, "").await?;
        match tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await {
            Ok(s) if s.as_ref().is_ok_and(|s| s.success()) => {
                self.ended = true;
                Ok(std::mem::take(&mut self.said))
            }
            Ok(s) => bail!("another process ended with {s:?}"),
            Err(_) => bail!("another process didn't end in {within:?}"),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Of one that was killed the most it can have used counts.
        let (n, bytes) = if self.ended { (self.used.all(), self.used.up + self.used.down) } else { (self.may_have, OTHERS_BYTES) };
        self.meter.returned(self.lent.saturating_sub(n), OTHERS_BYTES.saturating_sub(bytes), self.used);
    }
}

/// A [`Tally`] as one word.
pub fn encode(t: Tally) -> String {
    t.n.iter().chain([&t.up, &t.down]).map(u64::to_string).collect::<Vec<_>>().join(",")
}

fn decode(s: &str) -> Result<Tally> {
    let all = s.split(',').map(str::parse).collect::<Result<Vec<u64>, _>>()?;
    let [n @ .., up, down] = &all[..] else { bail!("no count") };
    Ok(Tally { n: <[u64; Kind::ALL.len()]>::try_from(n)?, up: *up, down: *down })
}
