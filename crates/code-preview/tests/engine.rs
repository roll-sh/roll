//! roll CI against a fake Docker daemon on a unix socket: each way a check can't run, reported
//! as the Engine API's answers say (docs/code/ci.md, "When a check can't run"), and the cold
//! fallback when layered volumes can't be made.

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use code_control::model::{CheckStatus, OwnerKind, RepoRow};
use code_control::{About, Caller, Cause, Code, Config, Ran, Refused, RunOutcome, Runner, Stage, Tree};
use code_preview::engine::Engine;
use code_preview::pool::docker::DockerBackend;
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
}

/// A fake Docker daemon: what a check's run needs, answering the way the real one does, and the
/// requests it got.
struct Fake {
    socket: std::path::PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

async fn fake(refusing: Refusing) -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("docker.sock");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let log = log.clone();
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
                (Method::DELETE, _) => Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap(),
                _ => answer(StatusCode::NOT_FOUND, json!({ "message": format!("the fake has no {p}") })),
            }
        }
    });
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fake { socket, seen, _dir: dir }
}

fn runner(f: &Fake) -> (CheckRunner, Arc<Pool>) {
    let config = PoolConfig { node: Size { millicpus: 2000, memory_mb: 4096 }, disk_mb: 1 << 10, promote_every: Duration::ZERO, max_layers: 16, keep: Duration::from_secs(3600), promote_max_mb: 8 << 10, promote_max_entries: 600_000, disk_max_entries: 5_000_000 };
    let pool = Pool::new(DockerBackend::with_prefix(Engine::at(f.socket.clone()), "roll-ci-fake"), config);
    (CheckRunner::pooled(Arc::new(docker::Docker), pool.clone()), pool)
}

async fn repo(toml: &str) -> (Arc<Code>, RepoRow, ChangesetId, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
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

const CHECK: &str = "[checks.t]\nimage = \"busybox:1.37\"\nrun = \"echo hi\"\n";

#[tokio::test]
async fn an_image_the_registry_refuses_is_the_tables() {
    let f = fake(Refusing { pull: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo("[checks.t]\nimage = \"nope/missing\"\nrun = \"echo hi\"\n").await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Image)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn an_image_whose_user_doesnt_exist_is_the_tables() {
    let f = fake(Refusing { no_user: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(CHECK).await;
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
    let (code, repo, cs, _dir) = repo(&format!("{CHECK}secrets = \"production\"\n")).await;
    let r = ran(&runner(&f).0.with_secrets(Arc::new(Protected)), &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Spec, Some(About::Secrets)), "{:?}", r.check.summary);
}

#[tokio::test]
async fn a_size_beyond_the_node_is_the_tables() {
    let f = fake(Refusing::default()).await;
    let (code, repo, cs, _dir) = repo(&format!("{CHECK}cpus = 8\n")).await;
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
    let (code, repo, cs, _dir) = repo(CHECK).await;
    let r = ran(&runner(&f).0, &code, &repo, cs).await;
    assert_eq!(couldnt(&r), (Cause::Roll, None), "{:?}", r.check.summary);
}

#[tokio::test]
async fn without_layered_volumes_checks_run_cold() {
    let f = fake(Refusing { overlay: true, ..Default::default() }).await;
    let (code, repo, cs, _dir) = repo(CHECK).await;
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
    let (code, repo, cs, _dir) = repo(CHECK).await;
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
