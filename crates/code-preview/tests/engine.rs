//! roll CI against a fake Docker daemon on a unix socket: each way a check can't run, reported
//! as the Engine API's answers say (docs/code/ci.md, "When a check can't run"), the cold
//! fallback when layered volumes can't be made, and a job's output read to its end however late
//! Docker sends it (docs/code/ci-runs.md, "Logs").

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use code_control::model::{CheckStatus, OwnerKind, RepoRow};
use code_control::{About, Caller, Cause, Code, Config, Ran, Refused, RunOutcome, Runner, Stage, Tree};
use code_preview::engine::Engine;
use code_preview::images::{Images, Registries};
use code_preview::pool::docker::{DockerBackend, Drain};
use code_preview::pool::{Pool, PoolConfig, Size};
use code_preview::{CheckRunner, docker};
use code_store::ChangesetId;
use parking_lot::Mutex;
use pg_storage::{Objects, StorageConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const NO_USER: &str = "unable to find user app: no matching entries in passwd file";

/// What the fake daemon refuses.
#[derive(Clone, Copy, Default)]
struct Refusing {
    /// Pulls: the registry says the image doesn't exist.
    pull: bool,
    /// Container creates: the daemon errors.
    create: bool,
    /// Volumes with driver options (overlay): the daemon errors.
    overlay: bool,
    /// Starts: the image's `USER` isn't in its passwd file.
    no_user: bool,
    /// The job's container never ends.
    hang: bool,
    /// No volume exists yet (a node that never ran a warm check).
    no_store: bool,
    /// How the job's output comes.
    logs: Logs,
}

/// How the fake daemon streams the job's output (`logs?follow=1`). Removing the container ends
/// the stream, as Docker's does.
#[derive(Clone, Copy, Default, PartialEq)]
enum Logs {
    /// `hi`, and the end.
    #[default]
    Hi,
    /// A line, then (after the job's wait is answered) [`LATE_LINES`] more and `done`.
    Late,
    /// A line, then nothing.
    Stall,
    /// Lines without end; Docker's copy of its end is `the end`.
    Flood,
}

const LATE_LINES: usize = 3000;

fn frame(s: &str) -> axum::body::Bytes {
    let mut v = vec![1, 0, 0, 0];
    v.extend((s.len() as u32).to_be_bytes());
    v.extend(s.as_bytes());
    v.into()
}

/// The job's output as the fake streams it, until it's done or the container is removed.
fn stream(mode: Logs, mut removed: tokio::sync::watch::Receiver<bool>) -> Body {
    let (tx, rx) = tokio::sync::mpsc::channel::<axum::body::Bytes>(4);
    tokio::spawn(async move {
        let _ = tx.send(frame(if mode == Logs::Hi { "hi\n" } else { "line 1\n" })).await;
        match mode {
            Logs::Hi => {}
            Logs::Late => {
                // The job ended (its wait is answered at once) with most of its log still to come.
                tokio::time::sleep(Duration::from_millis(300)).await;
                for i in 2..=LATE_LINES {
                    if *removed.borrow() || tx.send(frame(&format!("line {i}\n"))).await.is_err() {
                        return;
                    }
                    if i % 100 == 0 {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                }
                let _ = tx.send(frame("done\n")).await;
            }
            Logs::Stall => {
                let _ = removed.wait_for(|r| *r).await;
            }
            Logs::Flood => {
                let line = format!("{}\n", "x".repeat(1023));
                while !*removed.borrow() && tx.send(frame(&line)).await.is_ok() {}
            }
        }
    });
    Body::from_stream(futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, std::io::Error>(b), rx)) }))
}

/// A fake Docker daemon: what a check's run needs, answering the way the real one does, and the
/// requests it got.
struct Fake {
    socket: std::path::PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    /// The fake registry check images are named on (`host:port`).
    registry: String,
    _dir: tempfile::TempDir,
}

/// A registry where every image is public, with one digest: on loopback, which only
/// development's allowance (`ROLL_CODE_RUNNER_REGISTRY_ALLOW_PRIVATE`) lets roll ask.
async fn registry() -> String {
    let app = axum::Router::new().fallback(|| async { Response::builder().status(StatusCode::OK).header("docker-content-digest", format!("sha256:{}", "ab".repeat(32))).body(Body::empty()).unwrap() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr.to_string()
}

async fn fake(refusing: Refusing) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("docker.sock");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let removed = Arc::new(tokio::sync::watch::channel(false).0);
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let log = log.clone();
        let removed = removed.clone();
        async move {
            let (method, path) = (req.method().clone(), req.uri().path().to_string());
            let query = req.uri().query().unwrap_or_default().to_string();
            let body = axum::body::to_bytes(req.into_body(), 64 << 20).await.unwrap_or_default();
            // Decoded, as roll named things (the engine client percent-encodes every name).
            let decode = |t: &str| percent_encoding::percent_decode_str(t).decode_utf8_lossy().into_owned();
            log.lock().push(format!("{method} {}?{}", decode(&path), decode(&query)));
            if path.ends_with("/exec") || path == "/volumes/create" {
                log.lock().push(format!("BODY {}", String::from_utf8_lossy(&body)));
            }
            let answer = |status: StatusCode, v: Value| Response::builder().status(status).header("content-type", "application/json").body(Body::from(v.to_string())).unwrap();
            let p = path.as_str();
            match (method, p) {
                (Method::GET, _) if p.starts_with("/images/") => {
                    if refusing.pull { answer(StatusCode::NOT_FOUND, json!({ "message": "No such image" })) } else { answer(StatusCode::OK, json!({})) }
                }
                (Method::POST, "/images/create") => answer(StatusCode::NOT_FOUND, json!({ "message": "pull access denied for nope/missing, repository does not exist or may require 'docker login'" })),
                (Method::GET, "/info") => answer(StatusCode::OK, json!({ "Runtimes": { "runc": {} } })),
                (Method::GET, _) if p.starts_with("/networks/") => answer(StatusCode::OK, json!({})),
                (Method::POST, "/volumes/create") => {
                    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
                    if refusing.overlay && v.get("DriverOpts").is_some() {
                        answer(StatusCode::INTERNAL_SERVER_ERROR, json!({ "message": "invalid argument" }))
                    } else {
                        answer(StatusCode::CREATED, json!({}))
                    }
                }
                // A node that never ran a warm check: no store, no helper.
                (Method::GET, _) if p.starts_with("/containers/") && p.ends_with("/json") && refusing.no_store => answer(StatusCode::NOT_FOUND, json!({ "message": "No such container" })),
                (Method::GET, _) if p.starts_with("/volumes/") && refusing.no_store => answer(StatusCode::NOT_FOUND, json!({ "message": "get roll-ci-fake-store: no such volume" })),
                (Method::GET, _) if p.starts_with("/volumes/") => answer(StatusCode::OK, json!({ "Mountpoint": "/var/lib/docker/volumes/store/_data" })),
                (Method::POST, "/containers/create") => {
                    if refusing.create { answer(StatusCode::INTERNAL_SERVER_ERROR, json!({ "message": "the daemon is out of something" })) } else { answer(StatusCode::CREATED, json!({ "Id": "c0ffee" })) }
                }
                (Method::PUT, _) if p.ends_with("/archive") => answer(StatusCode::OK, json!({})),
                (Method::POST, _) if p.ends_with("/start") && p.starts_with("/containers/") => {
                    if refusing.no_user { answer(StatusCode::INTERNAL_SERVER_ERROR, json!({ "message": NO_USER })) } else { Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap() }
                }
                (Method::GET, "/containers/c0ffee/logs") if query.contains("follow=1") => Response::builder().status(StatusCode::OK).body(stream(refusing.logs, removed.subscribe())).unwrap(),
                // Docker's copy of the output's end (`tail=`).
                (Method::GET, "/containers/c0ffee/logs") => {
                    let end = if refusing.logs == Logs::Flood { "xx\nthe end\n" } else { "line 1\n" };
                    Response::builder().status(StatusCode::OK).body(Body::from(frame(end))).unwrap()
                }
                (Method::GET, _) if p.ends_with("/logs") => Response::builder().status(StatusCode::OK).body(Body::from(vec![1, 0, 0, 0, 0, 0, 0, 3, b'h', b'i', b'\n'])).unwrap(),
                // The job's container is created as `c0ffee`; roll's own are waited for by name.
                (Method::POST, "/containers/c0ffee/wait") if refusing.hang => {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    answer(StatusCode::OK, json!({ "StatusCode": 0 }))
                }
                (Method::POST, _) if p.ends_with("/wait") => answer(StatusCode::OK, json!({ "StatusCode": 0 })),
                (Method::GET, _) if p.starts_with("/containers/") && p.ends_with("/json") => {
                    // Docker's state after a start it refused: its default code, its own words.
                    let (code, error) = if refusing.no_user { (128, NO_USER) } else { (0, "") };
                    answer(StatusCode::OK, json!({ "State": { "Running": false, "ExitCode": code, "OOMKilled": false, "Error": error } }))
                }
                (Method::POST, _) if p.ends_with("/exec") => answer(StatusCode::CREATED, json!({ "Id": "e1" })),
                (Method::POST, _) if p.starts_with("/exec/") => Response::builder().status(StatusCode::OK).body(Body::empty()).unwrap(),
                (Method::GET, _) if p.starts_with("/exec/") => answer(StatusCode::OK, json!({ "ExitCode": 0 })),
                (Method::DELETE, _) => {
                    if p == "/containers/c0ffee" {
                        removed.send_replace(true);
                    }
                    Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap()
                }
                _ => answer(StatusCode::NOT_FOUND, json!({ "message": format!("the fake has no {p}") })),
            }
        }
    });
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fake { socket, seen, registry: registry().await, _dir: dir }
}

fn runner(f: &Fake) -> (CheckRunner, Arc<Pool>) {
    runner_draining(f, Drain::default())
}

fn runner_draining(f: &Fake, drain: Drain) -> (CheckRunner, Arc<Pool>) {
    let config = PoolConfig { node: Size { millicpus: 2000, memory_mb: 4096 }, disk_mb: 1 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000, host_access: code_preview::pool::HostAccess::Allow };
    let images = Images::new(Registries::Listed(vec![f.registry.clone()]), true).unwrap();
    let pool = Pool::new(DockerBackend::with_images(Engine::at(f.socket.clone()), "roll-ci-fake", drain, Arc::new(images)), config);
    (CheckRunner::pooled(Arc::new(docker::Docker), pool.clone()), pool)
}

async fn repo(toml: &str) -> (Arc<Code>, RepoRow, ChangesetId, tempfile::TempDir) {
    repo_with(toml, |_| {}).await
}

async fn repo_with(toml: &str, tune: impl FnOnce(&mut Config)) -> (Arc<Code>, RepoRow, ChangesetId, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let mut config = Config::local(dir.path().to_path_buf());
    tune(&mut config);
    let code = Code::open(config, objects).unwrap();
    code.create_owner(&Caller::Admin, "acme", OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    let files = json!({ "roll.toml": { "content": toml }, "README.md": { "content": "hi\n" } });
    let l = code.land_api(&repo, &Caller::Admin, &serde_json::from_value(json!({ "message": "init", "files": files })).unwrap(), None, false).await.unwrap();
    let cs = code.store.resolve_or_404(&repo.id, l["changeset"].as_str().unwrap()).unwrap();
    (code, repo, cs, dir)
}

async fn ran(runner: &CheckRunner, code: &Code, repo: &RepoRow, cs: ChangesetId) -> Ran {
    let tree = Tree { code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    runner.run(repo, None, &tree, &code_preview::runner::queued("t"), &code_control::ci::RunLog::discard()).await.unwrap()
}

fn couldnt(r: &Ran) -> (Cause, Option<About>) {
    assert_eq!(r.check.status, CheckStatus::Failure, "{:?}", r.check.summary);
    match r.outcome {
        RunOutcome::CouldntRun { cause, about } => (cause, about),
        RunOutcome::Ran => panic!("it ran: {:?}", r.check.summary),
    }
}

fn check(f: &Fake) -> String {
    format!("[checks.t]\nimage = \"{}/acme/busybox:1.37\"\nrun = \"echo hi\"\n", f.registry)
}

#[tokio::test]
async fn an_image_the_registry_refuses_is_the_tables() {
    let f = fake(Refusing { pull: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(&format!("[checks.t]\nimage = \"{}/nope/missing\"\nrun = \"echo hi\"\n", f.registry)).await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Image)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn an_image_whose_user_doesnt_exist_is_the_tables() {
    let f = fake(Refusing { no_user: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(&check(&f)).await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Image)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn secrets_roll_secrets_refuses_are_the_tables() {
    struct Protected;
    #[async_trait::async_trait]
    impl code_control::SecretEnv for Protected {
        async fn for_repo(&self, _: &str, environment: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
            Err(Refused(format!("{environment} is protected: protected environments never go to checks or sandboxes")).into())
        }
        async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
            anyhow::bail!("not in this test")
        }
        async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
            Ok(Vec::new())
        }
    }
    let f = fake(Refusing::default()).await;
    let (code, repo, cs, _dir) = repo(&format!("{}secrets = \"production\"\n", check(&f))).await;
    let r = ran(&runner(&f).0.with_secrets(Arc::new(Protected)), &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Secrets)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn a_size_beyond_the_node_is_the_tables() {
    let f = fake(Refusing::default()).await;
    let (code, repo, cs, _dir) = repo(&format!("{}cpus = 8\n", check(&f))).await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Size)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn a_roll_toml_that_doesnt_load_is_the_tables() {
    let f = fake(Refusing::default()).await;
    let (code, repo, cs, _dir) = repo("[checks.t]\nimage = 3\n").await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Table)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn a_daemon_error_is_rolls() {
    let f = fake(Refusing { create: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(&check(&f)).await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Roll, None), "{:?}", r.check.summary);
}

#[tokio::test]
async fn without_layered_volumes_checks_run_cold() {
    let f = fake(Refusing { overlay: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(&check(&f)).await;
    let (runner, pool) = runner(&f);
    for _ in 0..2 {
        let r = ran(&runner, &code, &repo, cs).await;
        assert_eq!((r.check.status, r.outcome), (CheckStatus::Success, RunOutcome::Ran), "{:?}", r.check.summary);
        let s = r.check.summary.unwrap();
        assert!(s.contains("cold: layered volumes don't work on this node") && s.ends_with("hi"), "{s}");
    }
    let c = pool.counts();
    assert_eq!((c.fallback, c.cold, c.warm), (2, 2, 0));
    // Probed once (on the first warm run); the next try waits for its backoff, and the counters
    // say so, as does the pool's reason, in Docker's words.
    assert_eq!(c.probes_failed, 1);
    assert!(pool.cold_because().is_some_and(|w| w.contains("invalid argument")), "{:?}", pool.cold_because());
    // The tree went into the check's own container.
    assert!(f.seen.lock().iter().any(|r| r.starts_with("PUT /containers/c0ffee/archive?path=/workspace")), "{:?}", f.seen.lock());
}

/// A run dropped part-way (a queue's timeout, a stopped queue) leaves nothing: its container, its
/// writable layer and its volumes are removed, and only then is its room given back.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_run_leaves_no_container_volume_or_layer() {
    let f = fake(Refusing { hang: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(&check(&f)).await;
    let (runner, pool) = runner(&f);
    let runner = Arc::new(runner);
    let task = {
        let (runner, code, repo) = (runner.clone(), code.clone(), repo.clone());
        tokio::spawn(async move { ran(&runner, &code, &repo, cs).await })
    };
    let started = || f.seen.lock().iter().any(|r| r.starts_with("POST /containers/c0ffee/start"));
    for _ in 0..200 {
        if started() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(started(), "{:?}", f.seen.lock());
    task.abort();
    let _ = task.await;
    pool.settled().await;
    assert_eq!(pool.counts().aborted, 1);
    let seen = f.seen.lock().clone();
    // The job's container, by the name roll gave it.
    let created = seen.iter().find_map(|r| r.strip_prefix("POST /containers/create?name=roll-check-").map(|n| format!("roll-check-{n}"))).expect("a job container");
    assert!(seen.iter().any(|r| r.starts_with(&format!("DELETE /containers/{created}?"))), "{seen:?}");
    // Its run's volumes and writable layer.
    let run = seen.iter().find_map(|r| r.split("\"Name\":\"roll-ci-fake-run-").nth(1).and_then(|t| t.split('-').next()).map(str::to_string)).expect("a run volume");
    for part in ["ws", "cache"] {
        assert!(seen.iter().any(|r| r.starts_with(&format!("DELETE /volumes/roll-ci-fake-run-{run}-{part}"))), "{part}: {seen:?}");
    }
    assert!(seen.iter().any(|r| r.starts_with("BODY") && r.contains("rm -rf") && r.contains(&run)), "{seen:?}");
    // And its room is back: the whole node can be reserved at once.
    tokio::time::timeout(Duration::from_secs(5), pool.reserve(Size { millicpus: 2000, memory_mb: 4096 })).await.expect("the room is given back").unwrap();
}

/// A daemon that starts the pool, adopts what an earlier one left and measures its disk, but runs
/// no check, makes nothing on the host: no store volume, no helper container (one per roll home would outlive
/// every test daemon).
#[tokio::test]
async fn a_pool_that_runs_no_check_makes_nothing_on_the_host() {
    let f = fake(Refusing { no_store: true, ..Default::default() }).await;
    let (_runner, pool) = runner(&f);
    // What `Runner::remove_leftovers` does on the pool (its other half sweeps the host's check
    // containers through the CLI, not this daemon).
    pool.adopt().await;
    // And the disk look, every few minutes on an idle node.
    assert_eq!(pool.backend().usage().await, Some(code_preview::pool::Usage::default()));
    pool.settled().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seen = f.seen.lock().clone();
    assert!(!seen.iter().any(|r| r.starts_with("POST /volumes/create") || r.starts_with("POST /containers/create")), "{seen:?}");
}

/// A change's check run as roll CI runs it, with its record and log: the run as the API shows it,
/// and its whole stored log.
async fn checked(code: &Arc<Code>, repo: &RepoRow, runner: &CheckRunner) -> (Value, String) {
    use tower::ServiceExt;
    let c = code.create_change(repo, &Caller::Admin, &json!({ "title": "c", "message": "c", "files": { "src/x": { "content": "1" } } }), None).await.unwrap();
    let settings = code.settings(repo).await;
    let cs = code.store.resolve(&repo.id, &c.head).unwrap().unwrap();
    let numbers = [c.number];
    let job = code_control::ci::Job { repo, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&c), base: None, only: None, probe: false, changes: &numbers, rerun: None };
    code.ci_check(&job, runner, &|| true, &|_| {}).await.unwrap();
    let get = async |path: String| {
        let req = Request::builder().uri(path).body(Body::empty()).unwrap();
        let res = code_control::api::router(code.clone()).oneshot(req).await.unwrap();
        serde_json::from_slice::<Value>(&axum::body::to_bytes(res.into_body(), 64 << 20).await.unwrap()).unwrap()
    };
    let run = get(format!("/v1/code/changes/{}/runs", c.id)).await["runs"][0].clone();
    let (mut log, mut offset) = (String::new(), 0);
    loop {
        let v = get(format!("/v1/code/repos/acme/web/ci/runs/{}/log?offset={offset}&limit=1048576", run["number"])).await;
        log.push_str(v["text"].as_str().unwrap());
        offset = v["next"].as_u64().unwrap();
        if offset >= v["size"].as_u64().unwrap() {
            return (run, log);
        }
    }
}

/// Docker still has most of a job's output to send when its wait is answered: all of it is read
/// before the container goes, in order, to the job's last line, in the log and the summary.
#[tokio::test(flavor = "multi_thread")]
async fn output_still_coming_when_the_job_ends_is_kept_whole() {
    let f = fake(Refusing { logs: Logs::Late, ..Default::default() }).await;
    let (code, repo, _, _dir) = repo(&check(&f)).await;
    let (run, log) = checked(&code, &repo, &runner(&f).0).await;
    let want: String = (1..=LATE_LINES).map(|i| format!("line {i}\n")).chain(["done\n".to_string()]).collect();
    assert!(log == want, "the log ends {:?}", &log[log.len().saturating_sub(200)..]);
    assert_eq!((run["status"].as_str(), run["log"]["incomplete"].as_bool(), run["log"]["cut"].as_bool()), (Some("success"), Some(false), Some(false)), "{run}");
    assert!(run["summary"].as_str().unwrap().ends_with(&format!("line {LATE_LINES}\ndone")), "{}", run["summary"]);
}

/// A stream that stalls past the drain's bound: the run's log says it stops short, and why.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_output_stream_leaves_the_log_marked_incomplete() {
    let f = fake(Refusing { logs: Logs::Stall, ..Default::default() }).await;
    let (code, repo, _, _dir) = repo(&check(&f)).await;
    let drain = Drain { ended: Duration::from_secs(60), killed: Duration::from_secs(60), stall: Duration::from_millis(300) };
    let (run, log) = checked(&code, &repo, &runner_draining(&f, drain).0).await;
    assert_eq!((run["status"].as_str(), run["log"]["incomplete"].as_bool()), (Some("success"), Some(true)), "{run}");
    let why = run["log"]["short_why"].as_str().unwrap();
    assert!(why.contains("sent nothing more"), "{why}");
    assert_eq!(log, format!("line 1\n{}", code_control::ci::logs::short_marker(why)));
}

/// Past the log's cap the output isn't read on (however long it goes): the log is cut, said so,
/// and the summary still ends with the output's end, from Docker's copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_log_stops_reading_and_the_summary_keeps_the_end() {
    let f = fake(Refusing { logs: Logs::Flood, ..Default::default() }).await;
    let (code, repo, _, _dir) = repo_with(&check(&f), |c| c.ci_runs.log_cap = 256 << 10).await;
    let drain = Drain { ended: Duration::from_secs(60), killed: Duration::from_secs(60), stall: Duration::from_secs(60) };
    let started = std::time::Instant::now();
    let (run, log) = checked(&code, &repo, &runner_draining(&f, drain).0).await;
    assert!(started.elapsed() < Duration::from_secs(20), "it read on past the cap: {:?}", started.elapsed());
    assert_eq!((run["log"]["cut"].as_bool(), run["log"]["incomplete"].as_bool()), (Some(true), Some(false)), "{run}");
    assert!(log.ends_with(&code_control::ci::logs::cut_marker(256 << 10)), "{}", &log[log.len() - 200..]);
    assert!(run["summary"].as_str().unwrap().ends_with("xx\nthe end"), "{}", run["summary"]);
}
