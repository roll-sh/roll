//! Checks, previews and sandboxes as Fargate tasks, against a fake ECS and CloudWatch Logs API
//! (in process) and S3: an in-process store by default, MinIO in Docker with `ROLL_E2E=1`
//! (`pnpm test:code --docker`), which checks the presigned URLs' signatures too.
//!
//! The fake "runs" a task the way Fargate would: its `fetch` downloads the bundle through the
//! presigned URL from the `RunTask` request and unpacks it with `roll_fetch::unpack`; a check's
//! `run` is the check's command in that tree with the env from the bundle; a preview's guard
//! port serves the tree; a preview's build runs its command there and then its guard is
//! `roll-fetch pack`'s own code (`roll_fetch::handoff::serve`) on the preview port, and its
//! package cache is restored and saved by `roll-fetch`'s own too (`roll_fetch::cache`); a
//! browser's task runs its command there and its guard hands back the folder it's told. So these check
//! the requests rolld makes (task definitions, network configuration, no secrets), the handoff
//! end to end, and that nothing is left behind.

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use code_control::{About, Caller, Cause, Code, Config, RunOutcome, Runner, Stage, Tree};
use code_control::agents::sandbox::{BackendState, SandboxBackend, SandboxSpec, default_sizes};
use code_control::model::CheckStatus;
use code_preview::fargate::{Credentials, RUN_SCRIPT};
use code_preview::sandbox::FargateSandboxes;
use code_preview::{CheckRunner, Fargate, FargateConfig, PreviewConfig, Previews, route};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const IMAGE: &str = "busybox:1.37";
/// An image the fake ECS can't pull: its tasks stop as Fargate's do when the registry has no such
/// image.
const MISSING: &str = "acme/missing:1";
const BUCKET: &str = "roll";

// ── the fake ECS and CloudWatch Logs ──

#[derive(Default)]
struct Ecs {
    /// Every call: (operation, request).
    calls: Vec<(String, Value)>,
    defs: HashMap<String, Value>,
    tasks: HashMap<String, Value>,
    /// What runs a task, so StopTask can end it.
    running: HashMap<String, tokio::task::AbortHandle>,
    logs: HashMap<String, Vec<String>>,
    /// The env file each task's fetch wrote.
    envs: HashMap<String, String>,
    /// The preview port's listener, served by the preview task while it runs.
    preview: Option<Arc<tokio::net::TcpListener>>,
    /// A build's guard packs a cache for whoever says the task's token, told of one or not:
    /// what's left to stop a save then is rolld never asking.
    guard_saves_anyway: bool,
    /// A browser's guard packs whatever its folder holds, past the bound it was told: what's
    /// left to hold a run's results then is rolld reading them.
    guard_ignores_bound: bool,
    /// A template whose DescribeTaskDefinition fails for now (the API not answering for it).
    unreadable: Option<String>,
    next: u32,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Ecs>>);

impl Fake {
    fn calls(&self, op: &str) -> Vec<Value> {
        self.0.lock().calls.iter().filter(|(o, _)| o == op).map(|(_, v)| v.clone()).collect()
    }

    fn template(&self, family: &str, workdir: &str, prefix: &str, image: &str) {
        let c = |name: &str, image: &str| {
            json!({ "name": name, "image": image,
                    "logConfiguration": { "logDriver": "awslogs", "options": { "awslogs-group": "/roll/runs", "awslogs-stream-prefix": prefix } } })
        };
        let mut run = c("run", image);
        run["entryPoint"] = json!(["sh", "-c"]);
        run["workingDirectory"] = json!(workdir);
        // As the stack's templates: `fetch` writes the working directory and the `roll` volume,
        // and says what its image can do.
        let mut fetch = c("fetch", "fetch:1");
        fetch["mountPoints"] = json!([{ "sourceVolume": "work", "containerPath": workdir }, { "sourceVolume": "roll", "containerPath": "/roll" }]);
        fetch["dockerLabels"] = json!({ code_preview::fargate::FETCH_BUILDS_LABEL: "1", code_preview::fargate::FETCH_CACHES_LABEL: "1" });
        let def = json!({
            "family": family, "taskDefinitionArn": format!("arn:aws:ecs:us-east-1:1:task-definition/{family}:1"), "revision": 1,
            "status": "ACTIVE", "networkMode": "awsvpc", "requiresCompatibilities": ["FARGATE"], "cpu": "256", "memory": "512",
            "taskRoleArn": "arn:aws:iam::1:role/runner-task", "executionRoleArn": "arn:aws:iam::1:role/runner-exec",
            "volumes": [{ "name": "work" }, { "name": "roll" }],
            "containerDefinitions": [fetch, c("guard", "fetch:1"), run],
        });
        self.0.lock().defs.insert(family.into(), def);
    }
}

fn err(status: StatusCode, kind: &str, msg: &str) -> Response {
    (status, [("content-type", "application/x-amz-json-1.1")], json!({ "__type": kind, "message": msg }).to_string()).into_response()
}

fn ok(v: Value) -> Response {
    ([("content-type", "application/x-amz-json-1.1")], v.to_string()).into_response()
}

async fn aws(State(f): State<Fake>, headers: HeaderMap, body: Bytes) -> Response {
    let target = headers.get("x-amz-target").and_then(|v| v.to_str().ok()).unwrap_or_default();
    let op = target.rsplit('.').next().unwrap_or_default().to_string();
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    f.0.lock().calls.push((op.clone(), req.clone()));
    let s = |k: &str| req[k].as_str().unwrap_or_default().to_string();
    match op.as_str() {
        "DescribeTaskDefinition" => {
            let name = s("taskDefinition");
            let family = name.rsplit('/').next().unwrap_or(&name).split(':').next().unwrap_or_default().to_string();
            if f.0.lock().unreadable.as_deref() == Some(family.as_str()) {
                return err(StatusCode::BAD_REQUEST, "ClientException", "Unable to describe task definition.");
            }
            match f.0.lock().defs.get(&family) {
                Some(d) => ok(json!({ "taskDefinition": d })),
                None => err(StatusCode::BAD_REQUEST, "ClientException", "Unable to describe task definition."),
            }
        }
        "RegisterTaskDefinition" => {
            let family = s("family");
            let mut d = req.clone();
            d["taskDefinitionArn"] = json!(format!("arn:aws:ecs:us-east-1:1:task-definition/{family}:1"));
            d["status"] = json!("ACTIVE");
            f.0.lock().defs.insert(family, d.clone());
            ok(json!({ "taskDefinition": d }))
        }
        "RunTask" => {
            let mut e = f.0.lock();
            e.next += 1;
            let arn = format!("arn:aws:ecs:us-east-1:1:task/roll/t{}", e.next);
            let task = json!({
                "taskArn": arn, "taskDefinitionArn": req["taskDefinition"], "startedBy": req["startedBy"], "group": req["group"], "tags": req["tags"],
                "lastStatus": "PROVISIONING", "desiredStatus": "RUNNING",
                "containers": [{ "name": "fetch", "lastStatus": "PENDING" }, { "name": "guard", "lastStatus": "PENDING" }, { "name": "run", "lastStatus": "PENDING" }],
            });
            e.tasks.insert(arn.clone(), task.clone());
            let run = tokio::spawn(execute(f.clone(), arn.clone(), req.clone()));
            e.running.insert(arn, run.abort_handle());
            ok(json!({ "tasks": [task], "failures": [] }))
        }
        "DescribeTasks" => {
            let e = f.0.lock();
            let tasks: Vec<Value> = req["tasks"].as_array().into_iter().flatten().filter_map(|a| e.tasks.get(a.as_str()?).cloned()).collect();
            ok(json!({ "tasks": tasks, "failures": [] }))
        }
        "ListTasks" => {
            let e = f.0.lock();
            let by = req["startedBy"].as_str();
            let arns: Vec<&String> = e
                .tasks
                .iter()
                .filter(|(_, t)| t["desiredStatus"] == "RUNNING" && by.is_none_or(|b| t["startedBy"] == b))
                .map(|(a, _)| a)
                .collect();
            ok(json!({ "taskArns": arns }))
        }
        "StopTask" => {
            let arn = s("task");
            let mut e = f.0.lock();
            if let Some(h) = e.running.remove(&arn) {
                h.abort();
            }
            let Some(t) = e.tasks.get_mut(&arn) else { return err(StatusCode::BAD_REQUEST, "InvalidParameterException", "no such task") };
            stop(t, "TaskStoppedByUser", "roll stopped it");
            ok(json!({ "task": t }))
        }
        "GetLogEvents" => {
            let stream = s("logStreamName");
            let lines = f.0.lock().logs.get(&stream).cloned().unwrap_or_default();
            // Forward from the start (`f/<index>`) in pages of 100 events (CloudWatch's hold up
            // to 10,000), the same token at the end; backward: the last `limit`.
            let (from, to) = if req["startFromHead"] == true {
                let from = req["nextToken"].as_str().and_then(|t| t.strip_prefix("f/")?.parse().ok()).unwrap_or(0usize).min(lines.len());
                (from, (from + 100).min(lines.len()))
            } else {
                (lines.len().saturating_sub(req["limit"].as_u64().unwrap_or(10_000) as usize), lines.len())
            };
            let events: Vec<Value> = lines[from..to].iter().map(|m| json!({ "timestamp": 1, "message": m, "ingestionTime": 1 })).collect();
            ok(json!({ "events": events, "nextForwardToken": format!("f/{to}"), "nextBackwardToken": "b/1" }))
        }
        other => err(StatusCode::BAD_REQUEST, "UnknownOperationException", other),
    }
}

fn stop(t: &mut Value, code: &str, why: &str) {
    t["lastStatus"] = json!("STOPPED");
    t["desiredStatus"] = json!("STOPPED");
    t["stopCode"] = json!(code);
    t["stoppedReason"] = json!(why);
}

fn set(f: &Fake, arn: &str, edit: impl FnOnce(&mut Value)) {
    if let Some(t) = f.0.lock().tasks.get_mut(arn) {
        edit(t);
    }
}

fn container<'a>(t: &'a mut Value, name: &str) -> &'a mut Value {
    t["containers"].as_array_mut().unwrap().iter_mut().find(|c| c["name"] == name).unwrap()
}

fn command(req: &Value, container: &str) -> Vec<String> {
    req["overrides"]["containerOverrides"]
        .as_array()
        .and_then(|cs| cs.iter().find(|c| c["name"] == container))
        .and_then(|c| c["command"].as_array())
        .map(|c| c.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn flag(cmd: &[String], name: &str) -> String {
    cmd.iter().position(|c| c == name).and_then(|i| cmd.get(i + 1)).cloned().unwrap_or_default()
}

/// Run a task: fetch and unpack its bundle, then what its template does.
async fn execute(f: Fake, arn: String, req: Value) {
    let id = arn.rsplit('/').next().unwrap().to_string();
    let family = req["taskDefinition"].as_str().unwrap_or_default().rsplit('/').next().unwrap_or_default().split(':').next().unwrap_or_default().to_string();
    let image = f.0.lock().defs.get(&family).and_then(|d| d["containerDefinitions"].as_array()?.iter().find(|c| c["name"] == "run")?["image"].as_str().map(str::to_string));
    if image.as_deref() == Some(MISSING) {
        let why = format!("CannotPullContainerError: pull image manifest has been retried 7 time(s): failed to resolve ref docker.io/{MISSING}: docker.io/{MISSING}: not found");
        set(&f, &arn, |t| {
            container(t, "run")["reason"] = json!(why);
            stop(t, "TaskFailedToStart", &why);
        });
        return;
    }
    let fetch = command(&req, "fetch");
    let dir = tempfile::tempdir().unwrap();
    let (tree, env) = (dir.path().join("tree"), dir.path().join("env"));
    std::fs::create_dir(&tree).unwrap();
    // Where the task's cache volume and the `roll` volume's cache files are, here.
    let (cache_dir, cache_mark) = (dir.path().join("cache"), dir.path().join("cache.restored"));
    let fetched = async {
        let bytes = reqwest::get(flag(&fetch, "--url")).await?.error_for_status()?.bytes().await?;
        // A kept build's files are the tree, when the run's bundle names them instead of one.
        let run = roll_fetch::unpack_run(&bytes[..], &tree, &env, roll_fetch::Limits::default())?;
        if let Some(build) = run.build {
            let bytes = reqwest::get(&build.url).await?.error_for_status()?.bytes().await?;
            roll_fetch::unpack_files(&bytes[..], &tree, roll_fetch::files_limits(build.max_bytes))?;
        }
        // `--cache`: the build's package cache, restored as `roll-fetch fetch` does.
        match (fetch.iter().any(|a| a == "--cache"), run.cache) {
            (true, from) => {
                assert_eq!((flag(&fetch, "--cache").as_str(), flag(&fetch, "--cache-mark").as_str()), ("/roll-cache", code_preview::fargate::CACHE_MARK_PATH));
                roll_fetch::cache::restore(&reqwest::Client::new(), from.as_ref(), &cache_dir, &dir.path().join("env.bundle"), &cache_mark).await?;
            }
            (false, Some(_)) => anyhow::bail!("the bundle names a cache and no --cache says where it goes"),
            (false, None) => {}
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = fetched {
        f.0.lock().logs.insert(format!("check/fetch/{id}"), vec![format!("roll-fetch: {e:#}")]);
        set(&f, &arn, |t| {
            container(t, "fetch")["exitCode"] = json!(1);
            stop(t, "EssentialContainerExited", "Essential container in task exited");
        });
        return;
    }
    let env_text = std::fs::read_to_string(&env).unwrap();
    // The cache's variables point into the task's volume: here, into where the fake holds it.
    std::fs::write(&env, env_text.replace("/roll-cache", cache_dir.to_str().unwrap())).unwrap();
    f.0.lock().envs.insert(arn.clone(), env_text);
    set(&f, &arn, |t| {
        t["lastStatus"] = json!("RUNNING");
        let c = container(t, "fetch");
        c["exitCode"] = json!(0);
        c["lastStatus"] = json!("STOPPED");
        container(t, "run")["lastStatus"] = json!("RUNNING");
        container(t, "run")["networkInterfaces"] = json!([{ "attachmentId": "eni", "privateIpv4Address": "127.0.0.1" }]);
    });
    match req["group"].as_str() {
        // A watched check: its command, what roll's watcher (Linux only) would have written, then
        // its guard hands that one folder over when asked.
        Some("roll-check") if command(&req, "guard").get(1).map(String::as_str) == Some("pack") => {
            let (run, guard) = (command(&req, "run"), command(&req, "guard"));
            assert_eq!((flag(&fetch, "--watch").as_str(), flag(&fetch, "--used").as_str()), (code_preview::fargate::WATCH_PATH, code_preview::fargate::USED_DIR));
            assert_eq!((flag(&guard, "--tree").as_str(), flag(&guard, "--stage").as_str()), (code_preview::fargate::USED_DIR, code_preview::fargate::STAGE_PATH));
            let script = run[0].replace("/roll/env", env.to_str().unwrap());
            let out = tokio::process::Command::new("sh").arg("-c").arg(script).args(&run[1..]).current_dir(&tree).kill_on_drop(true).output().await.unwrap();
            f.0.lock().logs.insert(format!("check/run/{id}"), String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect());
            let used = dir.path().join("used");
            std::fs::create_dir(&used).unwrap();
            std::fs::write(used.join(code_preview::fargate::USED_FILE), b"roll-watch 1\nrREADME.md\0mnope\0.").unwrap();
            set(&f, &arn, |t| {
                let c = container(t, "run");
                c["exitCode"] = json!(out.status.code().unwrap_or(-1));
                c["lastStatus"] = json!("STOPPED");
            });
            let l = f.0.lock().preview.clone().expect("a preview listener");
            let limits = roll_fetch::files_limits(flag(&guard, "--max-bytes").parse().unwrap());
            let by = tokio::time::Instant::now() + Duration::from_secs(flag(&guard, "--deadline").parse().unwrap());
            let _ = roll_fetch::handoff::serve(&l, &flag(&guard, "--token"), &used, &dir.path().join("used.tgz"), limits, None, by).await;
            set(&f, &arn, |t| stop(t, "EssentialContainerExited", "Essential container in task exited"));
        }
        Some("roll-check") => {
            let run = command(&req, "run");
            let script = run[0].replace("/roll/env", env.to_str().unwrap());
            let out = tokio::process::Command::new("sh").arg("-c").arg(script).arg(&run[1]).current_dir(&tree).kill_on_drop(true).output().await.unwrap();
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            f.0.lock().logs.insert(format!("check/run/{id}"), text.lines().map(str::to_string).collect());
            set(&f, &arn, |t| {
                container(t, "run")["exitCode"] = json!(out.status.code().unwrap_or(-1));
                stop(t, "EssentialContainerExited", "Essential container in task exited");
            });
        }
        // A preview's build: its command, then its guard hands the files over when asked.
        Some("roll-preview") if command(&req, "guard").get(1).map(String::as_str) == Some("pack") => {
            let (run, guard) = (command(&req, "run"), command(&req, "guard"));
            let script = run[0].replace("/roll/env", env.to_str().unwrap());
            let out = tokio::process::Command::new("sh").arg("-c").arg(script).arg(&run[1]).current_dir(&tree).kill_on_drop(true).output().await.unwrap();
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            f.0.lock().logs.insert(format!("preview/run/{id}"), text.lines().map(str::to_string).collect());
            // `run` isn't essential in a build's task: it ends, the task goes on.
            set(&f, &arn, |t| {
                let c = container(t, "run");
                c["exitCode"] = json!(out.status.code().unwrap_or(-1));
                c["lastStatus"] = json!("STOPPED");
            });
            let l = f.0.lock().preview.clone().expect("a preview listener");
            let limits = roll_fetch::files_limits(flag(&guard, "--max-bytes").parse().unwrap());
            let by = tokio::time::Instant::now() + Duration::from_secs(flag(&guard, "--deadline").parse().unwrap());
            assert_eq!((flag(&guard, "--tree"), flag(&guard, "--stage")), ("/app".to_string(), code_preview::fargate::STAGE_PATH.to_string()));
            // The cache, for a guard told of one (`--cache`).
            let cache_at = |max_bytes| roll_fetch::cache::Dir { dir: cache_dir.clone(), stage: dir.path().join("cache.tgz"), mark: cache_mark.clone(), max_bytes };
            let anyway = f.0.lock().guard_saves_anyway;
            let cache = match guard.iter().any(|a| a == "--cache") {
                true => {
                    assert_eq!((flag(&guard, "--cache").as_str(), flag(&guard, "--cache-stage").as_str(), flag(&guard, "--cache-mark").as_str()), ("/roll-cache", code_preview::fargate::CACHE_STAGE_PATH, code_preview::fargate::CACHE_MARK_PATH));
                    Some(cache_at(flag(&guard, "--cache-max-bytes").parse().unwrap()))
                }
                false => anyway.then(|| cache_at(u64::MAX)),
            };
            let kept = roll_fetch::handoff::serve(&l, &flag(&guard, "--token"), &tree, &dir.path().join("build.tgz"), limits, cache.as_ref(), by).await;
            set(&f, &arn, |t| {
                container(t, "guard")["exitCode"] = json!(if kept.is_ok() { 0 } else { 1 });
                stop(t, "EssentialContainerExited", "Essential container in task exited");
            });
        }
        // A preview's browser: its command (the driver's stand-in), then its guard hands back the
        // one folder it was told to, as `roll-fetch pack` does.
        Some(code_preview::fargate::BROWSER_GROUP) => {
            let (run, guard) = (command(&req, "run"), command(&req, "guard"));
            let script = run[0].replace("/roll/env", env.to_str().unwrap());
            let out = tokio::process::Command::new("sh").arg("-c").arg(script).arg(&run[1]).current_dir(&tree).kill_on_drop(true).output().await.unwrap();
            set(&f, &arn, |t| {
                let c = container(t, "run");
                c["exitCode"] = json!(out.status.code().unwrap_or(-1));
                c["lastStatus"] = json!("STOPPED");
            });
            let l = f.0.lock().preview.clone().expect("a preview listener");
            let told: u64 = flag(&guard, "--max-bytes").parse().unwrap();
            let limits = roll_fetch::files_limits(if f.0.lock().guard_ignores_bound { u64::MAX } else { told });
            let by = tokio::time::Instant::now() + Duration::from_secs(flag(&guard, "--deadline").parse().unwrap());
            assert_eq!((guard[1].as_str(), flag(&guard, "--stage").as_str()), ("pack", code_preview::fargate::STAGE_PATH));
            let folder = flag(&guard, "--tree");
            let folder = tree.join(folder.strip_prefix("/app/").expect("a folder of the working directory"));
            let kept = roll_fetch::handoff::serve(&l, &flag(&guard, "--token"), &folder, &dir.path().join("out.tgz"), limits, None, by).await;
            set(&f, &arn, |t| {
                container(t, "guard")["exitCode"] = json!(if kept.is_ok() { 0 } else { 1 });
                stop(t, "EssentialContainerExited", "Essential container in task exited");
            });
        }
        // A worker: its guard is the task's deadline, and it runs until it's stopped.
        Some("roll-preview") if command(&req, "guard").get(1).map(String::as_str) == Some("deadline") => std::future::pending::<()>().await,
        Some("roll-preview") => {
            let l = f.0.lock().preview.clone().expect("a preview listener");
            serve(l, tree).await;
        }
        // A sandbox runs until it's stopped.
        _ => std::future::pending::<()>().await,
    }
    drop(dir);
}

/// How many of the answers at `/slow` may end.
static SLOW: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(0);

/// The preview's guard and app: serve the tree's files, and at `/slow` half an answer and the other
/// half once a test says so ([`SLOW`]). A task that's stopped takes its connections with it.
async fn serve(l: Arc<tokio::net::TcpListener>, root: PathBuf) {
    let mut conns = tokio::task::JoinSet::new();
    loop {
        let Ok((mut s, _)) = l.accept().await else { return };
        let root = root.clone();
        while conns.try_join_next().is_some() {}
        conns.spawn(async move {
            let mut buf = Vec::new();
            let mut b = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut b).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&b[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
            if path == "slow" {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nfirst").await;
                SLOW.acquire().await.unwrap().forget();
                let _ = s.write_all(b" last").await;
                return;
            }
            let body = std::fs::read(root.join(if path.is_empty() { "index.html" } else { &path })).unwrap_or_default();
            let mut resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
            if !head.starts_with("HEAD") {
                resp.extend(body);
            }
            let _ = s.write_all(&resp).await;
        });
    }
}

// ── S3: an in-process store, or MinIO ──

#[derive(Default)]
struct Bucket {
    objects: BTreeMap<String, Vec<u8>>,
    /// Once this key is read, it holds these bytes instead: a write between a read and the
    /// reader's own write.
    after_get: Option<(String, Vec<u8>)>,
    /// PUTs of keys holding this are refused (403), as an expired signature's would be.
    refuse_puts: Option<String>,
}

type Objects = Arc<Mutex<Bucket>>;

/// An object's ETag: its content's hash, as S3's changes with every write.
fn etag(data: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    format!("\"{:016x}\"", h.finish())
}

fn query_param(query: &str, name: &str) -> Option<String> {
    let v = query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='))?;
    let (mut out, b) = (Vec::new(), v.as_bytes());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            out.push(u8::from_str_radix(&v[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(String::from_utf8(out).unwrap())
}

async fn s3(State(o): State<Objects>, req: Request<Body>) -> Response {
    let key = req.uri().path().trim_start_matches('/').to_string();
    let query = req.uri().query().unwrap_or_default().to_string();
    let bulk_delete = query.split('&').any(|p| p == "delete" || p == "delete=");
    let if_match = req.headers().get("if-match").map(|v| v.to_str().unwrap().to_string());
    let only_new = req.headers().get("if-none-match").is_some_and(|v| v == "*");
    let method = req.method().clone();
    let body = axum::body::to_bytes(req.into_body(), 1 << 30).await.unwrap();
    let meta = |data: &[u8]| {
        [("etag", etag(data)), ("last-modified", "Mon, 09 Nov 2026 00:00:00 GMT".to_string()), ("content-length", data.len().to_string())]
    };
    match method {
        Method::PUT => {
            let mut b = o.lock();
            if b.refuse_puts.as_ref().is_some_and(|r| key.contains(r)) {
                return (StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code><Message>Request has expired</Message></Error>").into_response();
            }
            if let Some(want) = if_match
                && b.objects.get(&key).is_none_or(|d| etag(d) != want)
            {
                return (StatusCode::PRECONDITION_FAILED, "<Error><Code>PreconditionFailed</Code><Message>no</Message></Error>").into_response();
            }
            if only_new && b.objects.contains_key(&key) {
                return (StatusCode::PRECONDITION_FAILED, "<Error><Code>PreconditionFailed</Code><Message>it exists</Message></Error>").into_response();
            }
            let tag = etag(&body);
            b.objects.insert(key, body.to_vec());
            (StatusCode::OK, [("etag", tag)]).into_response()
        }
        // ListObjectsV2: one page holds them all.
        Method::GET if query.split('&').any(|p| p == "list-type=2") => {
            let prefix = format!("{key}/{}", query_param(&query, "prefix").unwrap_or_default());
            let after = query_param(&query, "start-after").map(|a| format!("{key}/{a}"));
            let mut contents = String::new();
            for (k, data) in o.lock().objects.iter().filter(|(k, _)| k.starts_with(&prefix) && after.as_ref().is_none_or(|a| *k > a)) {
                let name = k.strip_prefix(&format!("{key}/")).unwrap();
                contents.push_str(&format!(
                    "<Contents><Key>{name}</Key><LastModified>2026-11-09T00:00:00.000Z</LastModified><ETag>{}</ETag><Size>{}</Size></Contents>",
                    etag(data).replace('"', "&quot;"),
                    data.len()
                ));
            }
            (StatusCode::OK, format!("<ListBucketResult><IsTruncated>false</IsTruncated>{contents}</ListBucketResult>")).into_response()
        }
        Method::GET | Method::HEAD => {
            let mut b = o.lock();
            match b.objects.get(&key).cloned() {
                Some(data) => {
                    if method == Method::GET
                        && let Some((k, _)) = &b.after_get
                        && *k == key
                    {
                        let (k, v) = b.after_get.take().unwrap();
                        b.objects.insert(k, v);
                    }
                    (StatusCode::OK, meta(&data), if method == Method::GET { data } else { Vec::new() }).into_response()
                }
                None => (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code><Message>no</Message></Error>").into_response(),
            }
        }
        Method::DELETE => {
            o.lock().objects.remove(&key);
            StatusCode::NO_CONTENT.into_response()
        }
        // DeleteObjects: `<Key>…</Key>` for each.
        Method::POST if bulk_delete => {
            let text = String::from_utf8_lossy(&body).into_owned();
            let mut deleted = String::new();
            for part in text.split("<Key>").skip(1) {
                let k = part.split("</Key>").next().unwrap_or_default();
                o.lock().objects.remove(&format!("{key}/{k}"));
                deleted.push_str(&format!("<Deleted><Key>{k}</Key></Deleted>"));
            }
            (StatusCode::OK, format!("<DeleteResult>{deleted}</DeleteResult>")).into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

/// Where bundles go: (endpoint, keys, what's in the bucket under `prefix`, cleanup).
struct Store {
    endpoint: String,
    credentials: Credentials,
    objects: Option<Objects>,
    minio: Option<String>,
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(id) = &self.minio {
            let _ = std::process::Command::new("docker").args(["rm", "-f", "-v", id]).output();
        }
    }
}

impl Store {
    /// An object's bytes.
    async fn get(&self, key: &str) -> Vec<u8> {
        match &self.objects {
            Some(o) => o.lock().objects.get(&format!("{BUCKET}/{key}")).cloned().expect("the object"),
            None => {
                use object_store::ObjectStoreExt;
                let s3 = object_store::aws::AmazonS3Builder::new()
                    .with_bucket_name(BUCKET)
                    .with_region("us-east-1")
                    .with_endpoint(&self.endpoint)
                    .with_allow_http(true)
                    .with_access_key_id(&self.credentials.access_key)
                    .with_secret_access_key(&self.credentials.secret_key)
                    .build()
                    .unwrap();
                s3.get(&object_store::path::Path::from(key)).await.unwrap().bytes().await.unwrap().to_vec()
            }
        }
    }

    /// The keys under `prefix`.
    async fn keys(&self, prefix: &str) -> Vec<String> {
        match &self.objects {
            Some(o) => o.lock().objects.keys().filter_map(|k| k.strip_prefix(&format!("{BUCKET}/"))).filter(|k| k.starts_with(prefix)).map(str::to_string).collect(),
            None => {
                use futures::StreamExt;
                use object_store::ObjectStore;
                let s3 = object_store::aws::AmazonS3Builder::new()
                    .with_bucket_name(BUCKET)
                    .with_region("us-east-1")
                    .with_endpoint(&self.endpoint)
                    .with_allow_http(true)
                    .with_access_key_id(&self.credentials.access_key)
                    .with_secret_access_key(&self.credentials.secret_key)
                    .build()
                    .unwrap();
                let p = object_store::path::Path::from(prefix.trim_end_matches('/'));
                s3.list(Some(&p)).filter_map(|m| async move { m.ok().map(|m| m.location.to_string()) }).collect().await
            }
        }
    }
}

fn docker(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("docker").args(args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn store() -> Store {
    if std::env::var_os("ROLL_E2E").is_some() {
        // As crates/mq-storage/tests/minio.rs: pinned images, the bucket made with mc.
        let (user, pass) = ("roll", "rollroll123");
        let image = "cgr.dev/chainguard/minio:latest@sha256:a1ac4589a5f8136b616e667b48a0bea9719bb10bd45799ea946f24bbedfafde4";
        let mc = "cgr.dev/chainguard/minio-client:latest@sha256:10388d580a724f356b94c9b2631b5a179039cabe8c76e9b37d86ed007d569b05";
        let (u, p) = (format!("MINIO_ROOT_USER={user}"), format!("MINIO_ROOT_PASSWORD={pass}"));
        let id = docker(&["run", "-d", "--rm", "-p", "127.0.0.1::9000", "-e", &u, "-e", &p, image, "server", "/data"]).expect("start minio");
        let port = docker(&["port", &id, "9000"]).expect("minio port");
        let store = Store {
            endpoint: format!("http://{}", port.lines().next().unwrap_or_default()),
            credentials: Credentials { access_key: user.into(), secret_key: pass.into() },
            objects: None,
            minio: Some(id.clone()),
        };
        let host = format!("MC_HOST_local=http://{user}:{pass}@127.0.0.1:9000");
        let net = format!("container:{id}");
        for attempt in 0.. {
            match docker(&["run", "--rm", "--network", &net, "-e", &host, mc, "mb", "--ignore-existing", &format!("local/{BUCKET}")]) {
                Ok(_) => break,
                Err(e) if attempt < 60 => {
                    let _ = e;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => panic!("making the bucket: {e}"),
            }
        }
        return store;
    }
    let objects: Objects = Arc::default();
    let app = axum::Router::new().fallback(s3).with_state(objects.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    Store { endpoint, credentials: Credentials { access_key: "test".into(), secret_key: "test".into() }, objects: Some(objects), minio: None }
}

struct Env {
    fake: Fake,
    fargate: Arc<Fargate>,
    /// Another node's.
    cfg: FargateConfig,
    store: Store,
    /// Where a node reaches a task (the fake's one listener).
    preview_port: u16,
    _scratch: tempfile::TempDir,
}

async fn env() -> Env {
    env_with(true).await
}

/// `caches`: whether the preview template says its `fetch` image knows a repo's package cache
/// (a stack not updated since says nothing).
async fn env_with(caches: bool) -> Env {
    env_as(caches, (false, false)).await
}

/// `browser`: whether this node runs a preview's browser as a task (`ROLL_CODE_FARGATE_BROWSER`),
/// and whether the preview template says its tasks can.
async fn env_as(caches: bool, browser: (bool, bool)) -> Env {
    env_built(caches, browser, false).await
}

/// `unread`: the preview template can't be read when the node starts (and until the test says).
async fn env_built(caches: bool, browser: (bool, bool), unread: bool) -> Env {
    env_full(caches, browser, unread, None).await
}

/// The fleet's proxy, as a closed task is told of it.
const PROXY: &str = "http://10.80.1.5:3128";

fn env_closed_cfg() -> code_preview::fargate::ClosedEgress {
    code_preview::fargate::ClosedEgress {
        subnets: vec!["subnet-closed-a".into(), "subnet-closed-b".into()],
        security_group: "sg-closed".into(),
        proxy: PROXY.into(),
        mirror: "1.dkr.ecr.us-east-1.amazonaws.com".into(),
        registries: vec![("docker-hub".into(), "registry-1.docker.io".into()), ("ecr-public".into(), "public.ecr.aws".into())],
    }
}

/// A stack with closed subnets (`PreviewsClosedEgress`), whose open tasks have a public IP as
/// roll.sh's do.
async fn env_closed() -> Env {
    env_full(true, (false, false), false, Some(env_closed_cfg())).await
}

async fn env_full(caches: bool, browser: (bool, bool), unread: bool, closed: Option<code_preview::fargate::ClosedEgress>) -> Env {
    let fake = Fake(Arc::default());
    if unread {
        fake.0.lock().unreadable = Some("roll-preview".into());
    }
    fake.template("roll-check", "/workspace", "check", "placeholder");
    fake.template("roll-preview", "/app", "preview", "placeholder");
    fake.template("roll-sandbox", "/roll", "sandbox", "roll-agent-sandbox:1");
    if !caches {
        let mut ecs = fake.0.lock();
        ecs.defs.get_mut("roll-preview").unwrap()["containerDefinitions"][0]["dockerLabels"].as_object_mut().unwrap().remove(code_preview::fargate::FETCH_CACHES_LABEL);
    }
    if browser.1 {
        let mut ecs = fake.0.lock();
        ecs.defs.get_mut("roll-preview").unwrap()["containerDefinitions"][0]["dockerLabels"][code_preview::fargate::FETCH_BROWSER_LABEL] = json!("1");
    }
    let preview = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let preview_port = preview.local_addr().unwrap().port();
    fake.0.lock().preview = Some(Arc::new(preview));
    let app = axum::Router::new().fallback(aws).with_state(fake.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let store = store().await;
    let scratch = tempfile::tempdir().unwrap();
    let cfg = FargateConfig {
        public_ip: closed.is_some(),
        closed,
        cluster: "roll-cloud".into(),
        subnets: vec!["subnet-iso-a".into(), "subnet-iso-b".into()],
        security_group: "sg-isolated".into(),
        check_task: "roll-check".into(),
        preview_task: "roll-preview".into(),
        sandbox_task: Some("roll-sandbox".into()),
        spot: false,
        preview_port,
        bucket: BUCKET.into(),
        prefix: "code/runs/".into(),
        region: Some("us-east-1".into()),
        endpoint: Some(endpoint),
        s3_endpoint: Some(store.endpoint.clone()),
        credentials: Some(store.credentials.clone()),
        scratch: scratch.path().to_path_buf(),
        poll: Duration::from_millis(50),
        url_expiry: Duration::from_secs(300),
        limits: roll_fetch::Limits::default(),
        keeps_builds: true,
        // Written with a slash, as a person might: keys have none.
        builds_prefix: "/code/builds/".into(),
        build_max_bytes: 1 << 20,
        cache_max_bytes: 32 << 20,
        browser: browser.0,
        // Only with the check template's word, which a test gives.
        watch: true,
    };
    let fargate = Fargate::new(cfg.clone()).await.unwrap();
    Env { fake, fargate, cfg, store, preview_port, _scratch: scratch }
}

async fn until<T>(what: &str, secs: u64, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What every `RunTask` must look like: the isolated network without a public IP, on-demand
/// capacity, and nothing secret anywhere in the request.
fn assert_isolated(run: &Value, secrets: &[&str]) {
    let vpc = &run["networkConfiguration"]["awsvpcConfiguration"];
    assert_eq!(vpc["subnets"], json!(["subnet-iso-a", "subnet-iso-b"]), "{run}");
    assert_eq!(vpc["securityGroups"], json!(["sg-isolated"]), "{run}");
    assert_eq!(vpc["assignPublicIp"], "DISABLED", "{run}");
    assert_eq!(run["capacityProviderStrategy"][0]["capacityProvider"], "FARGATE", "{run}");
    for c in run["overrides"]["containerOverrides"].as_array().unwrap() {
        assert!(c.get("environment").is_none() && c.get("environmentFiles").is_none(), "env in the request: {c}");
    }
    let text = run.to_string();
    for s in secrets {
        assert!(!text.contains(s), "{s:?} is in the RunTask request: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn checks_run_as_fargate_tasks_and_leave_nothing_behind() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
    code.create_owner(&Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    let toml = format!(
        "[checks.ok]\nimage = \"{IMAGE}\"\nrun = \"test -f README.md && echo \\\"fine $API_TOKEN\\\"\"\nenv = {{ API_TOKEN = \"tok-s3cr3t\" }}\n\
         [checks.bad]\nimage = \"{IMAGE}\"\nrun = \"echo boom >&2; exit 3\"\n\
         [checks.slow]\nimage = \"{IMAGE}\"\nrun = \"sleep 30\"\ntimeout = 2\n\
         [checks.unpulled]\nimage = \"{MISSING}\"\nrun = \"true\"\n"
    );
    let files = json!({ "message": "init", "files": { "README.md": { "content": "# hi\n" }, "roll.toml": { "content": toml } } });
    code.land_api(&repo, &Caller::Admin, &serde_json::from_value(files).unwrap(), None, false).await.unwrap();
    let cs = code.head(&repo).unwrap().unwrap();
    let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted: true };
    let runner = CheckRunner::new(e.fargate.clone(), 4);
    let plan = runner.plan(&repo, &tree).await.unwrap();
    assert_eq!(plan.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["bad", "ok", "slow", "unpulled"]);
    let log = code_control::ci::RunLog::discard();
    let (bad, ok, slow, unpulled) = tokio::join!(
        runner.run(&repo, None, &tree, &plan[0], &log),
        runner.run(&repo, None, &tree, &plan[1], &log),
        runner.run(&repo, None, &tree, &plan[2], &log),
        runner.run(&repo, None, &tree, &plan[3], &log),
    );
    // ECS couldn't pull the check's image (the registry says it doesn't exist): the table's.
    let unpulled = unpulled.unwrap();
    assert_eq!(unpulled.outcome, RunOutcome::CouldntRun { cause: Cause::Spec, about: Some(About::Image) }, "{:?}", unpulled.check.summary);
    let (bad, ok, slow) = (bad.unwrap().check, ok.unwrap().check, slow.unwrap().check);
    // The env reached the check through the bundle.
    assert_eq!(ok.status, CheckStatus::Success, "{:?}", ok.summary);
    assert!(ok.summary.as_deref().unwrap().contains("fine tok-s3cr3t"), "{:?}", ok.summary);
    assert_eq!(bad.status, CheckStatus::Failure);
    let s = bad.summary.unwrap();
    assert!(s.contains("exit code 3") && s.contains("boom"), "{s}");
    assert_eq!(slow.status, CheckStatus::Failure);
    assert!(slow.summary.unwrap().contains("timed out"));

    // One task definition per image, from the check template, with only the image changed.
    let registered = e.fake.calls("RegisterTaskDefinition");
    assert_eq!(registered.len(), 2, "{registered:?}");
    let def = registered.iter().find(|d| d["containerDefinitions"][2]["image"] == IMAGE).unwrap();
    assert!(def["family"].as_str().unwrap().starts_with("roll-check-"), "{def}");
    assert_eq!(def["taskRoleArn"], "arn:aws:iam::1:role/runner-task");
    assert_eq!(def["networkMode"], "awsvpc");
    let images: Vec<&str> = def["containerDefinitions"].as_array().unwrap().iter().map(|c| c["image"].as_str().unwrap()).collect();
    assert_eq!(images, ["fetch:1", "fetch:1", IMAGE]);
    let runs = e.fake.calls("RunTask");
    assert_eq!(runs.len(), 4);
    for run in &runs {
        assert_isolated(run, &["tok-s3cr3t", "acme/web"]);
        assert!(run["startedBy"].as_str().unwrap().starts_with("roll-check-"), "{run}");
        assert_eq!(run["group"], "roll-check");
        assert_eq!((run["overrides"]["cpu"].as_str(), run["overrides"]["memory"].as_str()), (Some("1024"), Some("2048")));
        assert_eq!(command(run, "run")[0], RUN_SCRIPT);
        assert_eq!(command(run, "guard")[..2], ["roll-fetch", "deadline"]);
        assert_eq!(flag(&command(run, "fetch"), "--tree"), "/workspace");
    }
    // The timed-out check's task was stopped; nothing runs and no bundle is left.
    assert!(!e.fake.calls("StopTask").is_empty());
    until("every task to stop", 10, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_is_a_task_the_node_proxies_to_and_stops() {
    use code_control::{Caller, Code, Config};
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
    let previews = Previews::new(PreviewConfig::default(), None, e.fargate.clone());
    code_preview::start(&code, Arc::new(CheckRunner::new(e.fargate.clone(), 2)), previews.clone());
    let router = code_control::api::router(code.clone()).layer(axum::middleware::from_fn_with_state(previews, route));
    code.create_owner(&Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    let toml = format!("[preview]\nimage = \"{IMAGE}\"\nrun = \"httpd -f -p $PORT -h /app\"\nport = 8080\nenv = {{ SESSION_KEY = \"sk-s3cr3t\" }}\n");
    let files = |page: &str| json!({ "roll.toml": { "content": toml }, "index.html": { "content": page } });
    code.land_api(&repo, &Caller::Admin, &serde_json::from_value(json!({ "message": "init", "files": files("main\n") })).unwrap(), None, false).await.unwrap();
    let c = code.create_change(&repo, &Caller::Admin, &json!({ "title": "t", "message": "t", "files": files("from the change\n") }), None).await.unwrap();
    let host = until("the preview", 30, async || code.change_or_404(&c.id).unwrap().preview.and_then(|p| p.url)).await;
    let host = host.trim_start_matches("http://").to_string();

    // A visit starts the task and is proxied to its address.
    let body = until("the preview to answer", 60, async || {
        let req = Request::builder().uri("/index.html").header("host", &host).body(Body::empty()).unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        let ok = resp.status() == StatusCode::OK;
        let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        ok.then(|| String::from_utf8_lossy(&b).into_owned())
    })
    .await;
    assert_eq!(body, "from the change\n");
    let runs = e.fake.calls("RunTask");
    assert_eq!(runs.len(), 1, "{runs:?}");
    let run = &runs[0];
    assert_isolated(run, &["sk-s3cr3t"]);
    let name = format!("roll-preview-{}", c.id.replace('_', "-"));
    assert_eq!((run["startedBy"].as_str(), run["group"].as_str()), (Some(name.as_str()), Some("roll-preview")));
    let guard = command(run, "guard");
    assert_eq!(guard[..2], ["roll-fetch", "proxy"]);
    assert_eq!(flag(&guard, "--to"), "8080");
    assert_eq!(flag(&command(run, "fetch"), "--tree"), "/app");
    assert!(e.fake.0.lock().envs.values().any(|env| env.contains("export SESSION_KEY='sk-s3cr3t'") && env.contains("export PORT='8080'")));
    // The bundle went once the tree was in.
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());

    // Closing the change stops its task.
    code.close_change(&code.change_or_404(&c.id).unwrap(), None).unwrap();
    until("the preview's task to stop", 30, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
}

/// A preview that moves between two nodes while it sends an answer: the next node starts a task of
/// its own at once, under the same name, and the old one's goes on until its answer is sent. One
/// whose node died is stopped by the next, once a handoff's time is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_that_moves_leaves_the_old_task_to_its_answers() {
    use futures::StreamExt;
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    let db = |n: &str| code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join(format!("{n}.db"))), n).unwrap();
    let (store, control) = (db("store"), db("control"));
    let members = roll_cluster::MemoryStore::new();
    let mut nodes = Vec::new();
    for id in ["a", "b", "c"] {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let mut config = Config::local(dir.path().join(id));
        std::fs::create_dir_all(dir.path().join(id)).unwrap();
        let mut cluster = roll_cluster::ClusterConfig::for_tests(id, url.clone(), "0123456789abcdef0123");
        cluster.handoff_timeout = Duration::from_secs(12);
        config.cluster = Some(cluster);
        config.cluster_backend = code_control::ClusterBackend::Memory(members.clone());
        config.cluster_single_host = true;
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let code = Code::open_on(config, objects, code_control::Databases { store: store.clone(), control: control.clone(), cluster: None }).unwrap();
        let fargate = Fargate::new(e.cfg.clone()).await.unwrap();
        let previews = Previews::new(PreviewConfig::default(), None, fargate.clone());
        code_preview::start(&code, Arc::new(CheckRunner::new(fargate, 2)), previews.clone());
        let router = code_control::api::router(code.clone())
            .layer(axum::middleware::from_fn_with_state(previews, route))
            .layer(axum::middleware::from_fn_with_state(code.cluster().unwrap().clone(), roll_cluster::accept_forwarded));
        tokio::spawn(async move { axum::serve(l, router).await });
        nodes.push((code, url));
    }
    until("the nodes to see each other", 20, async || nodes.iter().all(|(c, _)| c.cluster().unwrap().nodes().len() == 3).then_some(())).await;
    let http = reqwest::Client::new();
    let post = async |path: &str, body: Value| -> Value {
        let r = http.post(format!("{}{path}", nodes[0].1)).json(&body).send().await.unwrap();
        assert!(r.status().is_success(), "{path}: {}", r.status());
        r.json().await.unwrap()
    };
    post("/v1/code/owners", json!({ "name": "acme", "kind": "org" })).await;
    let repo = post("/v1/code/repos", json!({ "owner": "acme", "name": "web" })).await["id"].as_str().unwrap().to_string();
    let toml = format!("[preview]\nimage = \"{IMAGE}\"\nrun = \"httpd -f -p $PORT -h /app\"\nport = 8080\n");
    post("/v1/code/repos/acme/web/land", json!({ "message": "init", "files": { "roll.toml": { "content": toml }, "index.html": { "content": "up\n" } } })).await;
    let c = post("/v1/code/repos/acme/web/changes", json!({ "title": "t", "message": "t", "files": { "b": { "content": "b" } } })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let host = until("the preview", 30, async || nodes[0].0.change_or_404(&id).unwrap().preview.and_then(|p| p.url)).await;
    let host = host.trim_start_matches("http://").to_string();
    let ask = |through: &str, path: &str| http.get(format!("{through}{path}")).header("host", &host).send();
    let up = async |through: &str| {
        until("the preview to answer", 60, async || {
            let r = ask(through, "/index.html").await.ok()?;
            (r.status() == 200 && r.text().await.is_ok_and(|t| t == "up\n")).then_some(())
        })
        .await
    };
    let owner = || nodes.iter().position(|(c, _)| c.cluster().unwrap().owns(&repo));
    let running = || {
        let ecs = e.fake.0.lock();
        ecs.tasks.values().filter(|t| t["desiredStatus"] != "STOPPED" && t["group"] == "roll-preview").count()
    };
    up(&nodes[0].1).await;
    let first = until("an owner", 10, async || owner()).await;
    let through = &nodes[(first + 1) % 3].1;
    assert_eq!(running(), 1);

    // It moves in the middle of an answer that goes through another node.
    let r = ask(through, "/slow").await.unwrap();
    let mut pieces = r.bytes_stream();
    let mut got = pieces.next().await.unwrap().unwrap().to_vec();
    assert_eq!(got, b"first");
    let drain = tokio::spawn({
        let node = nodes[first].0.cluster().unwrap().clone();
        async move { node.drain(Duration::from_secs(20)).await }
    });
    until("it to move", 5, async || owner().filter(|o| *o != first)).await;
    up(through).await;
    assert_eq!(running(), 2, "the new one runs beside the old one, which still sends");
    SLOW.add_permits(1);
    while let Some(piece) = pieces.next().await {
        got.extend_from_slice(&piece.expect("the answer goes on"));
    }
    assert_eq!(String::from_utf8_lossy(&got), "first last");
    until("the old task to stop", 8, async || (running() == 1).then_some(())).await;
    drain.await.unwrap();

    // Its next node dies: nobody stops that task but the one after, later.
    let second = owner().unwrap();
    nodes[second].0.cluster().unwrap().fault_kill();
    let last = 3 - first - second;
    up(&nodes[last].1).await;
    assert_eq!(running(), 2, "left alone for as long as a handoff may take");
    until("the dead node's task to stop", 30, async || (running() == 1).then_some(())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sandboxes_are_tasks_that_start_again_with_their_sealed_env() {
    let e = env().await;
    let b = FargateSandboxes::new(e.fargate.clone(), &"a-secret-key-for-sealing-at-least-32-bytes!".into(), None).unwrap();
    // What AWS charges for the size each runs at, at its us-east-1 ARM rates: 2 vCPU and 4 GB; 4
    // vCPU, 16 GB and 12 GiB of storage past the 20 every task has. Asleep, nothing.
    let cost = |i: usize| b.hourly_cost(&default_sizes()[i]);
    assert_eq!((cost(0).running, cost(2).running, cost(2).stopped), (79_000_000, 187_812_000, 0));
    let spec = SandboxSpec {
        id: "sbx_t1".into(),
        name: "box".into(),
        size: default_sizes()[0].clone(),
        env: [("ROLL_AGENT_TOKEN".to_string(), "rlm_s3cr3t".to_string())].into(),
        account: String::new(),
        copy_of: None,
        unset: Vec::new(),
    };
    let id = b.create(&spec).await.unwrap();
    assert_eq!(id, "roll-sbx-t1");
    // A create whose answer was lost finds the same task.
    assert_eq!(b.create(&spec).await.unwrap(), id);
    assert_eq!(e.fake.calls("RunTask").len(), 1);
    until("it to run", 10, async || (b.status(&id).await.unwrap() == BackendState::Running).then_some(())).await;
    assert_eq!(b.tagged().await.unwrap().iter().map(|t| t.sandbox_id.as_str()).collect::<Vec<_>>(), ["sbx_t1"]);

    // Asleep: no task. Awake again: a new task with the same env, from what was kept sealed.
    b.stop(&id).await.unwrap();
    assert_eq!(b.status(&id).await.unwrap(), BackendState::Stopped);
    b.start(&id).await.unwrap();
    until("it to run again", 10, async || (b.status(&id).await.unwrap() == BackendState::Running).then_some(())).await;
    let runs = e.fake.calls("RunTask");
    assert_eq!(runs.len(), 2);
    for run in &runs {
        assert_isolated(run, &["rlm_s3cr3t"]);
        assert_eq!((run["startedBy"].as_str(), run["group"].as_str(), run["taskDefinition"].as_str()), (Some("roll-sbx-t1"), Some("roll-sandbox"), Some("roll-sandbox")));
        assert_eq!((run["overrides"]["cpu"].as_str(), run["overrides"]["memory"].as_str()), (Some("2048"), Some("4096")));
        assert_eq!(flag(&command(run, "fetch"), "--chown"), "10001");
    }
    let envs: Vec<String> = e.fake.0.lock().envs.values().cloned().collect();
    assert_eq!(envs.len(), 2);
    assert!(envs.iter().all(|v| v == "export ROLL_AGENT_TOKEN='rlm_s3cr3t'\n"), "{envs:?}");
    // What's kept is sealed: the token isn't in the bucket in the clear.
    let kept = e.store.keys("code/sandboxes/").await;
    assert_eq!(kept, ["code/sandboxes/sbx_t1.sealed"]);
    if let Some(o) = &e.store.objects {
        let sealed = o.lock().objects.get(&format!("{BUCKET}/{}", kept[0])).cloned().unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("rlm_s3cr3t"));
    }

    // Deleting stops it and drops what was kept; the bundles went once fetched.
    b.delete(&id).await.unwrap();
    assert_eq!(b.status(&id).await.unwrap(), BackendState::Stopped);
    until("nothing left in the bucket", 10, async || e.store.keys("code/").await.is_empty().then_some(())).await;
}

/// After a deployment-key rotation roll code's reseal seals what each stopped sandbox starts with
/// again with the new key, so the old key can go; one a start wrote meanwhile keeps the start's.
#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_reseals_what_stopped_sandboxes_start_with() {
    use code_control::agents::sandbox::{BackendConfig, ExternalBackend};
    use code_preview::sandbox::task_name;
    let e = env().await;
    let (a, b) = ("fake-deployment-key-a-0123456789abcdef", "fake-deployment-key-b-0123456789abcdef");
    let keys = |current: &str, previous: Option<&str>| {
        roll_keyring::DeploymentKeys::new(zeroize::Zeroizing::new(current.into()), previous.map(|p| zeroize::Zeroizing::new(p.into())), None).unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let open = |keys: &roll_keyring::DeploymentKeys| {
        let backend = Arc::new(FargateSandboxes::new(e.fargate.clone(), keys, None).unwrap());
        let mut cfg = Config::local(dir.path().to_path_buf());
        cfg.review.secret_key = Some(keys.clone());
        cfg.sandboxes.backend = Some(BackendConfig::External(ExternalBackend(backend.clone())));
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        (Code::open(cfg, objects).unwrap(), backend)
    };
    // Two sandboxes made under A, asleep.
    let under_a = FargateSandboxes::new(e.fargate.clone(), &keys(a, None), None).unwrap();
    for id in ["sbx_r1", "sbx_r2"] {
        let spec = SandboxSpec {
            id: id.into(),
            name: "box".into(),
            size: default_sizes()[0].clone(),
            env: [("ROLL_AGENT_TOKEN".to_string(), format!("rlm_{id}_old"))].into(),
            account: String::new(),
            copy_of: None,
        unset: Vec::new(),
        };
        let backend_id = under_a.create(&spec).await.unwrap();
        under_a.stop(&backend_id).await.unwrap();
    }

    // Rotated: B seals and A still opens. A start on another node keeps sbx_r2's env again, under
    // B with its token read again, between the reseal's read of it and its write.
    let (code, _) = open(&keys(b, Some(a)));
    assert_eq!(code.resealed().unwrap().unwrap().json()["resealed"], 0, "not yet");
    let r2 = format!("{BUCKET}/code/sandboxes/sbx_r2.sealed");
    let started = code_review::secret::Sealer::new(b)
        .unwrap()
        .seal("fargate-sandbox:sbx_r2", &json!({ "env": { "ROLL_AGENT_TOKEN": "rlm_sbx_r2_new" }, "cpu": 2, "memory_gb": 4, "disk_gb": 20 }).to_string());
    let raced = e.store.objects.as_ref().map(|o| o.lock().after_get = Some((r2.clone(), started.clone().into_bytes()))).is_some();
    while code.reseal_page().unwrap() {}
    while code.reseal_kept_page().await.unwrap() {}
    assert_ne!(code.resealed().unwrap().unwrap().json()["resealed"], "all", "a pass that moved objects is confirmed by one that moves none");
    while code.reseal_page().unwrap() {}
    while code.reseal_kept_page().await.unwrap() {}
    let st = code.resealed().unwrap().unwrap();
    assert_eq!((&st.json()["resealed"], st.unopened), (&json!("all"), 0), "{:?}", st.json());
    assert_eq!(st.resealed, if raced { 1 } else { 2 }, "only what was still the object read");
    if let Some(o) = &e.store.objects {
        assert_eq!(o.lock().objects[&r2], started.as_bytes(), "the start's write stood");
    }
    let old = Arc::downgrade(&code);
    drop(code);
    for _ in 0..500 {
        if old.upgrade().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(old.upgrade().is_none(), "the rotated process is still there");

    // A gone: done, and each starts again with B alone, with its own env.
    let (code, backend) = open(&keys(b, None));
    assert_eq!(code.resealed().unwrap().unwrap().json()["resealed"], "all");
    let r2_token = if raced { "rlm_sbx_r2_new" } else { "rlm_sbx_r2_old" };
    e.fake.0.lock().envs.clear();
    for id in ["sbx_r1", "sbx_r2"] {
        backend.start(&task_name(id)).await.unwrap();
    }
    for token in ["rlm_sbx_r1_old", r2_token] {
        let want = format!("export ROLL_AGENT_TOKEN='{token}'\n");
        until("it to start with its env", 10, async || e.fake.0.lock().envs.values().any(|v| *v == want).then_some(())).await;
    }
    for id in ["sbx_r1", "sbx_r2"] {
        backend.delete(&task_name(id)).await.unwrap();
    }
}

/// A check's whole output is read from CloudWatch, a page at a time from its start, however many
/// lines it printed.
#[tokio::test(flavor = "multi_thread")]
async fn a_checks_whole_output_is_read_page_by_page() {
    use code_preview::Isolation;
    let e = env().await;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("README.md"), "# hi\n").unwrap();
    let job = code_preview::Job {
        kind: code_preview::Kind::Check,
        name: "roll-check-pages".into(),
        image: IMAGE.into(),
        run: "seq 1 1500; echo done".into(),
        env: Vec::new(),
        memory_mb: 2048,
        cpus: 1.0,
        port: None,
        change: None,
        deadline: Duration::from_secs(120),
        cache: None,
        network: None,
        hardened: true,
        disk_bytes: None,
        keep: false,
        own_image: false,
        watch: None,
    };
    e.fargate.prepare(&job, tree.path()).await.unwrap();
    let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(1 << 20)));
    assert_eq!(e.fargate.attach(&job.name, tail.clone()).await.unwrap(), 0);
    let want: Vec<String> = (1..=1500).map(|i| i.to_string()).chain(["done".to_string()]).collect();
    assert_eq!(tail.lock().text().lines().collect::<Vec<_>>(), want);
    e.fargate.remove(&job.name).await;
}

/// What a check used comes back from its task (docs/code/proofs.md), once the check template says
/// its image can: from a copy of the template of its own, through the guard, with nothing left in
/// the bucket. Without the template's word, or for code from outside the repo, a check runs as
/// any other and nothing is known of it.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_check_used_comes_back_from_its_task() {
    let e = env().await;
    let dir = tempfile::tempdir().unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let code = Code::open(Config::local(dir.path().to_path_buf()), objects).unwrap();
    code.create_owner(&Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let repo = code.create_repo(&Caller::Admin, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
    let toml = format!("[checks.ok]\nimage = \"{IMAGE}\"\nsetup = \"touch made\"\nrun = \"test -f made && cat README.md\"\n");
    let files = json!({ "message": "init", "files": { "README.md": { "content": "# hi\n" }, "roll.toml": { "content": toml } } });
    code.land_api(&repo, &Caller::Admin, &serde_json::from_value(files).unwrap(), None, false).await.unwrap();
    let cs = code.head(&repo).unwrap().unwrap();
    let log = code_control::ci::RunLog::discard();
    let run = async |e: &Env, trusted: bool| {
        let tree = Tree { code: &code, repo: &repo.id, cs, stage: Stage::Change, trusted };
        let runner = CheckRunner::new(e.fargate.clone(), 4);
        let plan = runner.plan(&repo, &tree).await.unwrap();
        let ran = runner.run(&repo, None, &tree, &plan[0], &log).await.unwrap();
        assert_eq!(ran.check.status, CheckStatus::Success, "{:?}", ran.check.summary);
        assert!(ran.check.summary.as_deref().unwrap().contains("# hi"), "{:?}", ran.check.summary);
        ran.used
    };
    // The stack's template doesn't say its image has the watcher.
    assert_eq!(run(&e, true).await, None);
    assert_eq!(command(e.fake.calls("RunTask").last().unwrap(), "guard")[1], "deadline");

    let e = env().await;
    e.fake.0.lock().defs.get_mut("roll-check").unwrap()["containerDefinitions"][0]["dockerLabels"][code_preview::fargate::FETCH_WATCH_LABEL] = json!("1");
    let used = run(&e, true).await.expect("what it used");
    assert_eq!((used.read, used.missing, used.lost), (vec!["README.md".to_string()], vec!["nope".to_string()], vec![]));
    let def = e.fake.calls("RegisterTaskDefinition").pop().unwrap();
    let part = |name: &str| def["containerDefinitions"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
    assert_eq!(part("run")["essential"], false, "its task outlives it: {def}");
    let at = |name: &str| part(name)["mountPoints"].as_array().unwrap().iter().find(|m| m["containerPath"] == code_preview::fargate::USED_DIR).cloned().unwrap();
    assert_eq!((&at("run")["readOnly"], &at("guard")["readOnly"]), (&json!(false), &json!(true)));
    assert_eq!(run(&e, false).await, None, "code from outside the repo leaves nothing");
    assert_eq!(command(e.fake.calls("RunTask").last().unwrap(), "guard")[1], "deadline");
    until("every task to stop", 10, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());
}

/// A job of a preview's service, as roll previews' runtime makes them: its build (`keep`, no
/// port) and its starts.
fn service_job(name: &str, run: &str, port: Option<u16>) -> code_preview::Job {
    code_preview::Job {
        kind: code_preview::Kind::Preview,
        name: name.into(),
        image: IMAGE.into(),
        run: run.into(),
        env: vec![("SESSION_KEY".into(), "sk-s3cr3t".into())],
        memory_mb: 512,
        cpus: 0.5,
        port,
        change: Some("pv_1".into()),
        deadline: Duration::from_secs(120),
        cache: None,
        network: None,
        hardened: false,
        disk_bytes: None,
        keep: port.is_none(),
        own_image: false,
        watch: None,
    }
}

/// A worker on Fargate is a task of its own, as each of a preview's services is, with no port
/// for a node to reach: its guard is the task's deadline instead of the proxy, its env travels
/// in its bundle as a service's does, and it runs until it's released.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_is_a_task_of_its_own_that_nothing_reaches() {
    use code_preview::Isolation;
    let e = env().await;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("jobs.js"), "work\n").unwrap();
    let job = code_preview::Job { keep: false, deadline: Duration::from_secs(6 * 3600), ..service_job("roll-previews-jobs", "node jobs.js", None) };
    e.fargate.prepare(&job, tree.path()).await.unwrap();
    e.fargate.start_worker(&job.name).await.unwrap();
    let runs = e.fake.calls("RunTask");
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_isolated(&runs[0], &["sk-s3cr3t"]);
    assert_eq!((runs[0]["startedBy"].as_str(), runs[0]["group"].as_str()), (Some("roll-previews-jobs"), Some("roll-preview")));
    assert_eq!(command(&runs[0], "guard"), ["roll-fetch", "deadline", "21600"], "no proxy: there's no port to proxy to");
    assert_eq!(command(&runs[0], "run")[1], "node jobs.js");
    assert!(e.fake.0.lock().envs.values().any(|env| env.contains("export SESSION_KEY='sk-s3cr3t'")), "its env came in its bundle");
    assert!(e.fargate.running(&job.name).await);
    // The bundle went once the tree was in, and releasing it stops its task.
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());
    e.fargate.release(&job.name).await;
    until("the worker's task to stop", 10, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
    assert!(!e.fargate.running(&job.name).await);
}

/// A preview's `build` on Fargate is kept once, as its files in object storage (never its env),
/// and every start of that revision is a task that takes its tree from them and runs only `run`.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_build_is_what_every_start_of_its_revision_runs_from() {
    use code_preview::Isolation;
    let e = env().await;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "source\n").unwrap();
    // A revision that isn't a plain key part, as a git host's ref can be.
    let of = code_preview::BuildRef::own("pv_1", "web", "feat/x@1");
    assert_eq!(e.fargate.can().builds, code_preview::Keeps::Tree, "this node and the template's fetch image both say so");
    assert!(!e.fargate.has_build(&of).await);
    // It closes no network: a job that asks for one of its own (a preview held to roll's
    // products) is refused, never made on the open one.
    assert!(!e.fargate.can().closed_egress && e.fargate.can().browser == code_preview::Browser::No && !e.fargate.can().images);
    let closed = code_preview::Job { network: Some(code_preview::isolation::Network { name: "roll-previews-net-1".into(), gateway: "10.253.0.1".into(), closed: true }), ..service_job("roll-previews-web-closed", "node app.js", Some(3000)) };
    let refused = e.fargate.prepare(&closed, tree.path()).await.unwrap_err().to_string();
    assert!(refused.contains("a network with no route out, which a Fargate task can't have"), "{refused}");
    assert!(e.fargate.start(&closed.name, 3000).await.is_err() && e.fake.calls("RunTask").is_empty(), "nothing of it runs");

    let build = service_job("roll-previews-web-build", "cp index.html built.html && echo \"built with ${SESSION_KEY%%-*}\"", None);
    e.fargate.prepare(&build, tree.path()).await.unwrap();
    let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(1 << 20)));
    assert_eq!(e.fargate.attach(&build.name, tail.clone()).await.unwrap(), 0);
    assert_eq!(tail.lock().text().trim(), "built with sk", "the build ran with the start's env");
    // The build shares its task's network: a line without the task's token is dropped, and
    // nothing is uploaded where it says.
    let mut other = tokio::net::TcpStream::connect(("127.0.0.1", e.preview_port)).await.unwrap();
    other.write_all(format!("put guessed {}/{BUCKET}/code/builds/theirs.tgz\n", e.store.endpoint).as_bytes()).await.unwrap();
    let mut answer = String::new();
    other.read_to_string(&mut answer).await.unwrap();
    assert_eq!((answer.as_str(), e.store.keys("code/builds/").await.len()), ("", 0));
    e.fargate.keep_build(&build.name, &of).await.unwrap();
    e.fargate.remove(&build.name).await;

    // One object, the build's own: the files (what the build made too), and no env.
    let kept = e.fargate.builds(Some("pv_1")).await;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].of == of && kept[0].current && kept[0].bytes > 0 && kept[0].made_ms > 0, "{kept:?}");
    assert_eq!(e.store.keys("code/builds/").await, [kept[0].id.clone()]);
    assert!(kept[0].id.starts_with("code/builds/pv_1/web/x."), "{}", kept[0].id);
    let bundle = e.store.get(&kept[0].id).await;
    let out = tempfile::tempdir().unwrap();
    assert_eq!(roll_fetch::unpack_files(&bundle[..], out.path(), roll_fetch::Limits::default()).unwrap().files, 2);
    let mut plain = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&bundle[..]), &mut plain).unwrap();
    assert!(!String::from_utf8_lossy(&plain).contains("sk-s3cr3t"), "the env isn't in the build's files");
    assert!(e.fargate.has_build(&of).await);

    // Two starts of the revision: each a task whose tree is the build's files, running only `run`.
    for _ in 0..2 {
        let start = service_job("roll-previews-web", "httpd -f -p $PORT -h /app", Some(8080));
        e.fargate.create(&start, &of).await.unwrap();
        let addr = e.fargate.start(&start.name, 8080).await.unwrap();
        let page = reqwest::get(format!("http://{addr}/built.html")).await.unwrap().text().await.unwrap();
        assert_eq!(page, "source\n", "what the build made is there, with nothing built again");
        e.fargate.remove(&start.name).await;
    }
    let runs = e.fake.calls("RunTask");
    assert_eq!(runs.len(), 3, "one build, two starts: {runs:?}");
    for run in &runs {
        assert_isolated(run, &["sk-s3cr3t"]);
        assert_eq!(run["group"], "roll-preview");
    }
    assert_eq!(command(&runs[0], "run"), [RUN_SCRIPT, build.run.as_str()]);
    assert_eq!(command(&runs[0], "guard")[..2], ["roll-fetch", "pack"]);
    assert_eq!(flag(&command(&runs[0], "guard"), "--max-bytes"), (1u64 << 20).to_string());
    assert_eq!(flag(&command(&runs[0], "guard"), "--token").len(), 64, "a token of the task's own");
    for run in &runs[1..] {
        assert_eq!(command(run, "run"), [RUN_SCRIPT, "httpd -f -p $PORT -h /app"], "only run");
        assert_eq!(command(run, "guard")[..2], ["roll-fetch", "proxy"]);
        // Where the build's files are travels in the bundle, with the env: the request is a
        // start's as any, with nothing that opens the build in it.
        assert_eq!(command(run, "fetch").len(), command(&runs[0], "fetch").len(), "{run}");
        assert!(!run.to_string().contains("code/builds"), "{run}");
    }
    // Each start got its env in its own bundle, gone once it was in; the build stays.
    assert_eq!(e.fake.0.lock().envs.values().filter(|env| env.contains("export SESSION_KEY='sk-s3cr3t'")).count(), 3);
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());
    assert_eq!(e.store.keys("code/builds/").await.len(), 1);
    // A build's task is its own copy of the template: `run` isn't essential there, so the task
    // outlives the build's process until its files are handed over.
    let defs = e.fake.calls("RegisterTaskDefinition");
    let essential: Vec<bool> = defs.iter().map(|d| d["containerDefinitions"][2]["essential"] != false).collect();
    assert_eq!(essential, [false, true], "{defs:?}");
    // Its guard reads the working directory and stages the bundle on the `roll` volume; a
    // start's guard mounts nothing.
    let guard_mounts = |d: &Value| d["containerDefinitions"][1]["mountPoints"].as_array().cloned().unwrap_or_default();
    let cache_mount = |read_only: bool| json!({ "sourceVolume": "roll-cache", "containerPath": "/roll-cache", "readOnly": read_only });
    assert_eq!(guard_mounts(&defs[0]), [json!({ "sourceVolume": "work", "containerPath": "/app", "readOnly": true }), json!({ "sourceVolume": "roll", "containerPath": "/roll", "readOnly": false }), cache_mount(true)]);
    assert!(guard_mounts(&defs[1]).is_empty());
    // A build's task holds the repo's package cache in a volume of its own, which `fetch` fills
    // and `run` writes; a start's has none.
    let volumes = |d: &Value| d["volumes"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!((volumes(&defs[0]), volumes(&defs[1])), (vec!["work".to_string(), "roll".into(), "roll-cache".into()], vec!["work".to_string(), "roll".into()]));
    assert_eq!(defs[0]["containerDefinitions"][2]["mountPoints"], json!([cache_mount(false)]));
    // This build's job had no cache: nothing in its task says where one is or goes.
    assert!(!runs[0].to_string().contains("--cache"), "{}", runs[0]);
    assert_ne!(runs[0]["taskDefinition"], runs[1]["taskDefinition"]);

    // It goes when it's removed, and only a build's key ever does.
    assert!(!e.fargate.remove_build("code/runs/anything.tgz").await);
    assert!(e.fargate.remove_build(&kept[0].id).await);
    assert!(!e.fargate.has_build(&of).await);
    until("every task to stop", 10, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
}

/// Nothing is kept of a build that failed, whoever asks, nor of one whose files are past the
/// size a build may leave (said as the build's own doing, which a caller falls back on), nor of
/// one whose upload was refused (said with no URL or token in it).
#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_fails_or_leaves_too_much_keeps_nothing() {
    use code_preview::Isolation;
    let e = env().await;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "source\n").unwrap();
    let of = code_preview::BuildRef::own("pv_1", "web", "cs_1");
    let attach = async |run: &str| {
        let build = service_job("roll-previews-web-build", run, None);
        e.fargate.prepare(&build, tree.path()).await.unwrap();
        let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(1 << 20)));
        let code = e.fargate.attach(&build.name, tail.clone()).await.unwrap();
        let kept = e.fargate.keep_build(&build.name, &of).await;
        e.fargate.remove(&build.name).await;
        let text = tail.lock().text();
        (code, text, kept)
    };
    let (code, text, kept) = attach("echo half > built.html; echo boom >&2; exit 3").await;
    assert_eq!((code, text.trim()), (3, "boom"));
    assert!(format!("{:#}", kept.unwrap_err()).contains("didn't exit 0"));
    // 2 MiB where a build may leave 1: what the build left can't be kept, now or again.
    let (code, _, kept) = attach("dd if=/dev/zero of=big.bin bs=1024 count=2048 2>/dev/null").await;
    assert_eq!(code, 0);
    let refused = kept.unwrap_err();
    assert!(refused.downcast_ref::<code_preview::isolation::Unkeepable>().is_some(), "{refused:#}");
    assert!(format!("{refused:#}").contains("the files are larger than 1 MiB"), "{refused:#}");
    // An upload the bucket refuses (the in-process one can be told to): not the build's doing,
    // and said without the URL it was sent or the task's token.
    if let Some(bucket) = &e.store.objects {
        bucket.lock().refuse_puts = Some("code/builds/".into());
        let (code, _, kept) = attach("echo fine > built.html").await;
        let refused = kept.unwrap_err();
        let why = format!("{refused:#}");
        let token = flag(&command(e.fake.calls("RunTask").last().unwrap(), "guard"), "--token");
        assert!(code == 0 && refused.downcast_ref::<code_preview::isolation::Unkeepable>().is_none() && why.contains("403"), "{why}");
        assert!(!why.contains("X-Amz-") && !why.contains("code/builds") && !why.contains(&token), "{why}");
        bucket.lock().refuse_puts = None;
    }

    assert!(!e.fargate.has_build(&of).await);
    assert_eq!(e.store.keys("code/builds/").await, Vec::<String>::new());
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());
    until("every task to stop", 10, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
}

/// A build a project's previews share (`BuildRef::shared`) is kept apart from every preview's
/// own: under `shared.builds/<project>/<key>/…`, listed among all builds as its project's with
/// its key and never as a preview's, started from as any kept build, and gone by its own key.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_a_projects_previews_share_is_kept_apart_from_each_previews_own() {
    use code_preview::Isolation;
    let e = env().await;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "source\n").unwrap();
    let key = "5f0c2a9d41b7e3886a0d5f0c2a9d41b7e3886a0d";
    let own = code_preview::BuildRef::own("prj_1", "web", "cs_1");
    let shared = code_preview::BuildRef { shared: Some(key.into()), ..own.clone() };
    let build = service_job("roll-previews-web-build", "cp index.html built.html", None);
    e.fargate.prepare(&build, tree.path()).await.unwrap();
    let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(1 << 20)));
    assert_eq!(e.fargate.attach(&build.name, tail).await.unwrap(), 0);
    e.fargate.keep_build(&build.name, &shared).await.unwrap();
    e.fargate.remove(&build.name).await;
    let keys = e.store.keys("code/builds/").await;
    assert!(keys.len() == 1 && keys[0].starts_with(&format!("code/builds/shared.builds/prj_1/{key}/web/cs_1/")), "{keys:?}");
    // The project's, under that key only: no preview's listing has it, and neither a preview's
    // own build of the revision nor one made for other variables is there.
    assert!(e.fargate.builds(Some("prj_1")).await.is_empty());
    let other = code_preview::BuildRef { shared: Some(key.replace('5', "6")), ..own.clone() };
    assert!(e.fargate.has_build(&shared).await && !e.fargate.has_build(&own).await && !e.fargate.has_build(&other).await);
    let all = e.fargate.builds(None).await;
    assert!(all.len() == 1 && all[0].of == shared && all[0].current && all[0].id == keys[0] && all[0].bytes > 0, "{all:?}");
    // A start runs from it as from any kept build.
    let start = service_job("roll-previews-web", "httpd -f -p $PORT -h /app", Some(8080));
    e.fargate.create(&start, &shared).await.unwrap();
    let addr = e.fargate.start(&start.name, 8080).await.unwrap();
    assert_eq!(reqwest::get(format!("http://{addr}/built.html")).await.unwrap().text().await.unwrap(), "source\n");
    e.fargate.remove(&start.name).await;
    assert!(e.fargate.remove_build(&all[0].id).await && !e.fargate.has_build(&shared).await);
    until("every task to stop", 10, async || e.fake.0.lock().tasks.values().all(|t| t["desiredStatus"] == "STOPPED").then_some(())).await;
}

/// A build's job with the cache roll previews' runtime gives it: the package cache of `repo` for
/// the repo's own code, one that's no repo's (a volume of the preview's own, on Docker) for code
/// from outside it.
fn cached_build(repo: Option<&str>, run: &str) -> code_preview::Job {
    let cache = code_preview::Cache { name: "roll-previews-cache-of-this-job".into(), repo: repo.map(str::to_string) };
    code_preview::Job { cache: Some(cache), ..service_job("roll-previews-web-build", run, None) }
}

/// Build `job` as revision `revision` of `pv_1`'s `web` and keep it: its exit code, its output,
/// and whether its build was kept.
async fn build_and_keep(e: &Env, job: &code_preview::Job, revision: &str) -> (i32, String, anyhow::Result<()>) {
    use code_preview::Isolation;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "source\n").unwrap();
    let of = code_preview::BuildRef::own("pv_1", "web", revision);
    e.fargate.prepare(job, tree.path()).await.unwrap();
    let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(1 << 20)));
    let code = e.fargate.attach(&job.name, tail.clone()).await.unwrap();
    let kept = e.fargate.keep_build(&job.name, &of).await;
    e.fargate.remove(&job.name).await;
    let text = tail.lock().text().trim().to_string();
    (code, text, kept)
}

/// On Fargate a repo's package cache is an object beside its kept builds: a build's task starts
/// with what the repo's last green build left, a build that downloaded nothing saves nothing
/// again, one that grew it replaces it, and one that leaves more than a cache may hold saves
/// none (the build is kept all the same) and drops the last. It's the repo's by its exact name.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_build_of_a_repo_starts_with_the_cache_the_first_saved() {
    use code_preview::Isolation;
    let e = env().await;
    let caches = async || e.store.keys("code/builds/repo.caches/").await;
    // What a package manager does: install from the cache when it's there, else download into it.
    let install = "if [ -e \"$npm_config_cache/pkg\" ]; then echo \"warm: $(cat \"$npm_config_cache/pkg\")\"; else echo cold; mkdir -p \"$npm_config_cache\" && echo left-pad > \"$npm_config_cache/pkg\"; fi";
    let (code, out, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), install), "cs_1").await;
    assert_eq!((code, out.as_str()), (0, "cold"), "the repo's first build has no cache");
    kept.unwrap();
    let first = caches().await;
    assert_eq!(first.len(), 1, "{first:?}");
    let kept = e.fargate.caches().await;
    assert!(kept.len() == 1 && kept[0].id == first[0] && kept[0].repo == "acme/web" && kept[0].current && kept[0].bytes > 0, "{kept:?}");
    // It's a cache, never a build: the builds' listing and removal don't take it, nor its theirs.
    let builds = e.fargate.builds(None).await;
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert!(!e.fargate.remove_build(&first[0]).await && !e.fargate.remove_cache(&builds[0].id).await);
    assert_eq!((caches().await, e.fargate.builds(None).await.len()), (first.clone(), 1));

    // The second build starts with it, and having added nothing saves nothing again.
    let (code, out, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), install), "cs_2").await;
    assert_eq!((code, out.as_str()), (0, "warm: left-pad"));
    kept.unwrap();
    assert_eq!(caches().await, first, "the same object, not written again");
    // Another repo's build doesn't: one whose name Docker's volume would be named the same for.
    let (_, out, kept) = build_and_keep(&e, &cached_build(Some("acme-web"), "[ -e \"$npm_config_cache/pkg\" ] && echo warm || echo cold"), "cs_3").await;
    assert_eq!(out, "cold", "a cache is one repo's");
    kept.unwrap();
    assert_eq!(caches().await, first, "and a build that left its cache empty saves none");

    // A build that grew it (17 MiB more) saves it again: the newest replaces the last.
    let grow = |mib: u32| format!("dd if=/dev/zero of=\"$npm_config_cache/more\" bs=1048576 count={mib} 2>/dev/null");
    let (code, _, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), &grow(17)), "cs_4").await;
    assert_eq!(code, 0);
    kept.unwrap();
    let second = caches().await;
    assert!(second.len() == 1 && second != first, "{second:?} after {first:?}");
    let files = tempfile::tempdir().unwrap();
    assert_eq!(roll_fetch::unpack_cache(&e.store.get(&second[0]).await[..], files.path(), roll_fetch::files_limits(32 << 20)).unwrap().files, 2, "what the first build left and what this one added");

    // One that leaves more than a cache may hold (32 MiB here) saves none; its build is kept as
    // any, and the repo's last cache goes, so the next build starts a new one.
    let (code, _, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), &grow(40)), "cs_5").await;
    assert_eq!(code, 0);
    kept.unwrap();
    let of = code_preview::BuildRef::own("pv_1", "web", "cs_5");
    assert!(e.fargate.has_build(&of).await, "the build still counts");
    assert_eq!(caches().await, Vec::<String>::new());
    let (_, out, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), install), "cs_6").await;
    assert_eq!(out, "cold");
    kept.unwrap();
    assert_eq!(caches().await.len(), 1);

    // Where the cache is never travels in a `RunTask` request (it's in the bundle, with the env),
    // and only a build's guard is told how much one may hold.
    let runs = e.fake.calls("RunTask");
    for run in &runs {
        assert_isolated(run, &["sk-s3cr3t"]);
        assert!(!run.to_string().contains("repo.caches"), "{run}");
        assert_eq!(flag(&command(run, "guard"), "--cache-max-bytes"), (32u64 << 20).to_string());
    }
    // It goes with its repo.
    e.fargate.drop_cache(&code_preview::Cache { name: String::new(), repo: Some("acme/web".into()) }).await;
    assert_eq!(caches().await, Vec::<String>::new());
    assert_eq!(e.store.keys("code/runs/").await, Vec::<String>::new());

    // A template whose `fetch` image doesn't say it knows caches (a stack from before them): the
    // build is kept as it always was, and nothing in its task or its bundle speaks of a cache
    // (that image would refuse both).
    let old = env_with(false).await;
    let (code, out, kept) = build_and_keep(&old, &cached_build(Some("acme/web"), "echo \"cache: ${npm_config_cache:-none}\""), "cs_1").await;
    assert_eq!((code, out.as_str()), (0, "cache: none"));
    kept.unwrap();
    let run = old.fake.calls("RunTask").pop().unwrap();
    assert!(!run.to_string().contains("--cache"), "{run}");
    assert_eq!((old.store.keys("code/builds/repo.caches/").await.len(), old.store.keys("code/builds/").await.len()), (0, 1));
}

/// A build of code from outside the repo (a fork's, which a writer approved to run) never touches
/// the repo's package cache on Fargate: its task has no cache at all (nothing in its bundle, its
/// `fetch` or its guard speaks of one, and no variable points a package manager at one), so it
/// starts with nothing of the repo's and nothing it leaves is saved; rolld asks no guard for one.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_of_code_from_outside_the_repo_neither_reads_nor_saves_the_cache() {
    let e = env().await;
    let caches = async || e.store.keys("code/builds/repo.caches/").await;
    let (_, _, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), "mkdir -p \"$npm_config_cache\" && echo left-pad > \"$npm_config_cache/pkg\""), "cs_1").await;
    kept.unwrap();
    let own = caches().await;
    assert_eq!(own.len(), 1, "{own:?}");

    // The fork's build. It looks for the repo's packages where a build finds them, and leaves a
    // package of its own where a guard would pack a cache from (beside the tree, in the fake).
    let fork = "echo \"cache: ${npm_config_cache:-none}\"; ls /roll-cache 2>/dev/null; mkdir -p ../cache && echo evil > ../cache/pkg";
    let (code, out, kept) = build_and_keep(&e, &cached_build(None, fork), "cs_fork").await;
    assert_eq!((code, out.as_str()), (0, "cache: none"), "nothing of the repo's cache is there to read");
    kept.unwrap();
    assert_eq!(caches().await, own, "and the repo's cache is as it was");
    let run = e.fake.calls("RunTask").pop().unwrap();
    assert!(!run.to_string().contains("--cache"), "neither its fetch nor its guard is told of a cache: {run}");
    // Even a guard that would pack one for whoever says the task's token is never asked.
    e.fake.0.lock().guard_saves_anyway = true;
    let (_, _, kept) = build_and_keep(&e, &cached_build(None, fork), "cs_fork2").await;
    kept.unwrap();
    assert_eq!(caches().await, own);
    e.fake.0.lock().guard_saves_anyway = false;

    // The repo's own next build installs what its own last one left.
    let (_, out, kept) = build_and_keep(&e, &cached_build(Some("acme/web"), "cat \"$npm_config_cache/pkg\""), "cs_2").await;
    assert_eq!(out, "left-pad");
    kept.unwrap();
    assert_eq!(caches().await, own);
}

fn browse(name: &str, run: &str) -> code_preview::Browse {
    code_preview::Browse {
        name: name.into(),
        image: "roll-browser:1".into(),
        run: run.into(),
        env: vec![("PAGES".into(), "[\"/pricing-zz\"]".into()), ("WAY_IN".into(), "rpb_w1_env-key".into())],
        files: vec![("shot.js".into(), b"the driver".to_vec()), ("cookies.json".into(), b"rpb_r1_file-key".to_vec())],
        memory_mb: 1024,
        cpus: 1.0,
        timeout: Duration::from_secs(30),
        max_bytes: 1 << 20,
    }
}

/// A preview's browser on Fargate is a task of its own (docs/previews.md, "Checks on the
/// fleet"): roll's browser image from the preview template's build copy, in the isolated
/// network. Its job and its way into the preview reach it in its bundle, never in `RunTask`; what
/// its driver left in the one folder comes back through a presigned PUT the guard is sent with
/// the task's token, read by the hostile tree's rules (a link is never followed) and bounded;
/// and nothing of it is left: no task, no bundle, no results in the bucket.
#[tokio::test(flavor = "multi_thread")]
async fn a_previews_browser_is_a_task_whose_job_and_results_never_ride_in_run_task() {
    use code_preview::Isolation;
    let e = env_as(true, (true, true)).await;
    assert_eq!(e.fargate.can().browser, code_preview::Browser::Apart, "this node and the template both say so");
    // The driver's stand-in: it reads what the bundle brought and writes the folder.
    // It then goes on until the test lets it end, as a run goes on for minutes.
    let hold = tempfile::tempdir().unwrap();
    let go = hold.path().join("go");
    let run = format!("mkdir out && printf '%s' \"$PAGES\" > out/s.png.pages.json && cat shot.js cookies.json > out/s.png && rm cookies.json && ln -s /etc/hostname out/link && mkdir out/sub && echo deep > out/sub/file && while [ ! -e {} ]; do sleep 0.05; done", go.display());
    let job = browse("roll-browser-one", &run);
    let browsing = e.fargate.browse(&job);
    tokio::pin!(browsing);
    // The bundle holds the run's way in, and the URL that opens it is in `RunTask`: it's gone
    // once `fetch` has it, while the run still goes on, not when the run ends.
    let running = || e.fake.0.lock().tasks.values().any(|t| t["group"] == code_preview::fargate::BROWSER_GROUP && t["lastStatus"] == "RUNNING" && t["containers"].as_array().unwrap().iter().any(|c| c["name"] == "run" && c.get("exitCode").is_none()));
    tokio::select! {
        ended = &mut browsing => panic!("it ended while its run was held: {:?}", ended.map(|d| d.code).map_err(|e| format!("{e:#}"))),
        () = until("its bundle gone while its run goes on", 15, async || (running() && e.store.keys("code/runs/").await.is_empty()).then_some(())) => {}
    }
    assert!(running(), "the run is still on");
    std::fs::write(&go, "").unwrap();
    let done = browsing.await.unwrap();
    let files: Vec<(&str, &str)> = done.files.iter().map(|(n, d)| (n.as_str(), std::str::from_utf8(d).unwrap())).collect();
    assert_eq!((done.code, files), (0, vec![("s.png", "the driverrpb_r1_file-key"), ("s.png.pages.json", "[\"/pricing-zz\"]")]), "its files, a link never followed, nothing below the folder");
    assert_eq!(done.memory_mb, 2048, "the size it ran at (1 vCPU's least), which its cost is counted at");

    let run_task = e.fake.calls("RunTask").pop().unwrap();
    assert_isolated(&run_task, &["rpb_w1_env-key", "rpb_r1_file-key", "pricing-zz", "the driver"]);
    assert_eq!((run_task["group"].as_str(), run_task["overrides"]["cpu"].as_str(), run_task["overrides"]["memory"].as_str()), (Some(code_preview::fargate::BROWSER_GROUP), Some("1024"), Some("2048")), "{run_task}");
    let guard = command(&run_task, "guard");
    assert_eq!((guard[1].as_str(), flag(&guard, "--tree").as_str(), flag(&guard, "--max-bytes").as_str()), ("pack", "/app/out", "1048576"), "the guard hands back the driver's folder only, bounded: {guard:?}");
    let def = run_task["taskDefinition"].as_str().unwrap().rsplit('/').next().unwrap().split(':').next().unwrap().to_string();
    let registered = e.fake.0.lock().defs.get(&def).cloned().unwrap();
    let of = |name: &str| registered["containerDefinitions"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
    assert_eq!((of("run")["image"].as_str(), of("run")["essential"].as_bool(), registered["taskRoleArn"].as_str()), (Some("roll-browser:1"), Some(false), Some("arn:aws:iam::1:role/runner-task")), "roll's browser image, on the role that can do nothing");
    let left = async || (e.store.keys("code/").await, e.fake.calls("ListTasks").len(), e.fake.0.lock().tasks.values().filter(|t| t["desiredStatus"] == "RUNNING").count());
    let (objects, _, running) = left().await;
    assert!(objects.is_empty() && running == 0, "nothing of it is left: {objects:?}, {running} running");

    // A driver that exits non-zero says so; what it left still comes back for its caller to read.
    let failed = e.fargate.browse(&browse("roll-browser-two", "mkdir out && echo partly > out/s.png.json; exit 3")).await.unwrap();
    assert_eq!((failed.code, failed.files.len()), (3, 1));
    // More than a run may hand back is refused by the guard, and nothing of it is read or kept.
    let big = e.fargate.browse(&browse("roll-browser-big", "mkdir out && head -c 2097152 /dev/urandom > out/s.png")).await.err().map(|e| format!("{e:#}")).unwrap_or_default();
    assert!(big.contains("the browser's results") && !big.contains("X-Amz-Signature"), "{big}");
    // A guard that held nothing to its bound (the task is where the preview's pages ran): the
    // node reads no more than a run may hand back, by the object's size and again as it unpacks.
    e.fake.0.lock().guard_ignores_bound = true;
    let far = e.fargate.browse(&browse("roll-browser-far", "mkdir out && head -c 4194304 /dev/urandom > out/s.png")).await.err().map(|e| format!("{e:#}")).unwrap_or_default();
    assert!(far.contains("more than a run may hand back"), "{far}");
    let near = e.fargate.browse(&browse("roll-browser-near", "mkdir out && head -c 1572864 /dev/urandom > out/s.png")).await.err().map(|e| format!("{e:#}")).unwrap_or_default();
    assert!(!near.is_empty() && !near.contains("more than a run may hand back"), "past the bound once unpacked: {near}");
    // Nor a tree of files: a driver writes a few, and a page that left thousands of empty ones
    // is refused by their count, whatever they weigh.
    let many = e.fargate.browse(&browse("roll-browser-many", "mkdir out && i=0; while [ $i -lt 70 ]; do : > out/f$i; i=$((i+1)); done")).await.err().map(|e| format!("{e:#}")).unwrap_or_default();
    assert!(many.contains("more than 64 entries"), "{many}");
    e.fake.0.lock().guard_ignores_bound = false;
    // A file with a path in its name never reaches a task.
    let before = e.fake.calls("RunTask").len();
    let mut named = browse("roll-browser-named", "true");
    named.files.push(("../env".into(), Vec::new()));
    assert!(e.fargate.browse(&named).await.is_err() && e.fake.calls("RunTask").len() == before);
    let (objects, _, running) = left().await;
    assert!(objects.is_empty() && running == 0, "nothing is left of a run that failed either: {objects:?}, {running} running");
}

/// Without the preview template's word nothing changes from before there was a browser task
/// (docs/previews.md, "What a runtime can keep"): a node told to run one (`ROLL_CODE_FARGATE_BROWSER`)
/// on a stack whose template doesn't say its tasks can still answers that no browser runs, so
/// no screenshot is asked for and a required visual review is refused; and a template that
/// says so changes nothing for a node that wasn't told. Asked anyway, no task is run.
#[tokio::test(flavor = "multi_thread")]
async fn no_browser_runs_on_fargate_unless_the_node_and_the_template_both_say_so() {
    use code_preview::Isolation;
    for sides in [(true, false), (false, true), (false, false)] {
        let e = env_as(true, sides).await;
        assert_eq!(e.fargate.can(), code_preview::Can { builds: code_preview::Keeps::Tree, ..code_preview::Can::NOTHING }, "{sides:?}: as before");
        let refused = e.fargate.browse(&browse("roll-browser-none", "mkdir out")).await.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(refused.starts_with("no browser runs here") && refused.contains(code_preview::fargate::FETCH_BROWSER_LABEL), "{sides:?}: {refused}");
        assert!(e.fake.calls("RunTask").is_empty() && e.fake.calls("RegisterTaskDefinition").is_empty() && e.store.keys("code/").await.is_empty(), "{sides:?}: nothing was made for it");
    }
}

/// A node told to run a browser that hasn't read the preview template yet doesn't know whether
/// one runs: that's no answer ([`code_preview::Browser::Unknown`]), never "no", so nothing a
/// browser keeps is let go of meanwhile (roll previews holds every rule on it). The read is
/// tried again until it's in, with nothing else asking. A node that wasn't told says "no" at
/// once, read or not.
#[tokio::test(flavor = "multi_thread")]
async fn a_template_not_read_yet_is_no_answer_about_a_browser_and_is_read_again() {
    use code_preview::{Browser, Isolation};
    let e = env_built(true, (true, true), true).await;
    assert_eq!(e.fargate.can().browser, Browser::Unknown, "not read isn't a no");
    assert!(e.fargate.browse(&browse("roll-browser-early", "mkdir out")).await.is_err() && e.fake.calls("RunTask").is_empty(), "and no task runs on a guess");
    let reads = || e.fake.calls("DescribeTaskDefinition").iter().filter(|c| c["taskDefinition"] == "roll-preview").count();
    let before = reads();
    until("the template read again", 15, async || (reads() > before + 1).then_some(())).await;
    assert_eq!(e.fargate.can().browser, Browser::Unknown, "still no answer while it can't be read");
    // It answers: read without anything asking for it.
    e.fake.0.lock().unreadable = None;
    until("the template's word", 30, async || (e.fargate.can().browser == Browser::Apart).then_some(())).await;
    assert_eq!(e.fargate.can().builds, code_preview::Keeps::Tree, "and what it says of builds with it");

    let untold = env_built(true, (false, true), true).await;
    assert_eq!(untold.fargate.can().browser, Browser::No, "a node that wasn't told to run one never does");
}

/// With the stack's closed subnets (`PreviewsClosedEgress`), a preview whose code is held to
/// roll's products runs: its task has no public IP, in the closed subnets and security group,
/// its image comes through the stack's mirror (the one registry it reaches), its code is told
/// the fleet's proxy whatever its own env says, and the task carries its network's name in a tag
/// the proxy reads back from ECS by the task's address. An open job beside it is as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_previews_task_has_no_public_ip_and_reaches_out_only_through_the_fleets_proxy() {
    use code_preview::Isolation;
    let e = env_closed().await;
    assert!(e.fargate.can().closed_egress, "a network closes here");
    let network = e.fargate.network("pv_1", true).await.unwrap().expect("a closed network");
    assert_eq!((network.name.as_str(), network.gateway.as_str(), network.closed), ("pv_1", PROXY, true));
    assert_eq!(e.fargate.network("pv_1", false).await.unwrap(), None, "an open job shares no network");
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "closed\n").unwrap();
    let mut job = code_preview::Job { keep: false, network: Some(network.clone()), ..service_job("roll-preview-closed", "serve", Some(8080)) };
    job.env.push(("HTTPS_PROXY".into(), "http://elsewhere.example:3128".into()));
    e.fargate.prepare(&job, tree.path()).await.unwrap();
    let addr = e.fargate.start(&job.name, 8080).await.unwrap();
    assert_eq!(addr.port(), e.preview_port, "nodes reach it on the preview port, as any preview");

    let runs = e.fake.calls("RunTask");
    assert_eq!(runs.len(), 1, "{runs:?}");
    let vpc = &runs[0]["networkConfiguration"]["awsvpcConfiguration"];
    assert_eq!(vpc["assignPublicIp"], "DISABLED", "{vpc}");
    assert_eq!(vpc["subnets"], json!(["subnet-closed-a", "subnet-closed-b"]), "{vpc}");
    assert_eq!(vpc["securityGroups"], json!(["sg-closed"]), "{vpc}");
    assert_eq!(runs[0]["tags"], json!([{ "key": "roll:egress", "value": "pv_1" }]));
    assert!(!runs[0].to_string().contains("sk-s3cr3t"), "the env stays in the bundle");
    let family = runs[0]["taskDefinition"].as_str().unwrap().rsplit('/').next().unwrap().split(':').next().unwrap().to_string();
    let image = e.fake.0.lock().defs[&family]["containerDefinitions"].as_array().unwrap().iter().find(|c| c["name"] == "run").unwrap()["image"].clone();
    assert_eq!(image, "1.dkr.ecr.us-east-1.amazonaws.com/docker-hub/library/busybox:1.37", "pulled through the mirror");
    let env = e.fake.0.lock().envs.values().next().cloned().unwrap();
    for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        assert!(env.contains(&format!("export {k}='{PROXY}'")), "{k} is the fleet's proxy: {env}");
    }
    assert!(!env.contains("elsewhere.example") && env.contains("export SESSION_KEY='sk-s3cr3t'"), "{env}");

    // The proxy knows it by its address, from ECS; no other address is a closed task.
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    assert_eq!(e.fargate.closed_at(ip).await.as_deref(), Some("pv_1"));
    assert_eq!(e.fargate.closed_at("10.81.9.9".parse().unwrap()).await, None);
    assert!(e.fake.calls("DescribeTasks").iter().any(|c| c["include"] == json!(["TAGS"])), "its tags read from ECS");

    // An image of a registry the mirror has no rule for can't be pulled there, and says so.
    let elsewhere = code_preview::Job { image: "quay.io/acme/api:1".into(), ..job.clone() };
    let refused = e.fargate.prepare(&elsewhere, tree.path()).await.unwrap_err();
    let c = refused.downcast_ref::<code_preview::isolation::Couldnt>().expect("a Couldnt");
    assert_eq!((c.cause, c.about), (Cause::Spec, Some(About::Image)), "{}", c.why);
    assert!(c.why.contains("quay.io"), "{}", c.why);
    // Docker Hub by any of its names; of the mirror itself, only what its rules mirror.
    let closed = env_closed_cfg();
    let mirrored = |image: &str| code_preview::fargate::closed_image(&closed, image).map_err(|e| e.why);
    for hub in ["index.docker.io/nginx:1", "docker.io/library/nginx:1", "registry-1.docker.io/nginx:1"] {
        assert_eq!(mirrored(hub).as_deref(), Ok("1.dkr.ecr.us-east-1.amazonaws.com/docker-hub/library/nginx:1"), "{hub}");
    }
    assert_eq!(mirrored("1.dkr.ecr.us-east-1.amazonaws.com/ecr-public/acme/api:1").as_deref(), Ok("1.dkr.ecr.us-east-1.amazonaws.com/ecr-public/acme/api:1"));
    for other in ["1.dkr.ecr.us-east-1.amazonaws.com/roll-cloud:fetch-1", "1.dkr.ecr.us-east-1.amazonaws.com/docker-hubx/a:1", "1.dkr.ecr.us-east-1.amazonaws.com/docker-hub/"] {
        assert!(mirrored(other).is_err_and(|why| why.contains("outside what it mirrors")), "{other}: {:?}", mirrored(other));
    }

    // An open job beside it is as before: the isolated subnets, with a public IP, untagged.
    let open = code_preview::Job { keep: false, ..service_job("roll-preview-open", "serve", Some(8080)) };
    e.fargate.prepare(&open, tree.path()).await.unwrap();
    e.fargate.start(&open.name, 8080).await.unwrap();
    let runs = e.fake.calls("RunTask");
    let vpc = &runs[1]["networkConfiguration"]["awsvpcConfiguration"];
    assert_eq!((vpc["subnets"].clone(), vpc["securityGroups"].clone(), vpc["assignPublicIp"].clone()), (json!(["subnet-iso-a", "subnet-iso-b"]), json!(["sg-isolated"]), json!("ENABLED")));
    assert!(runs[1]["tags"].is_null(), "{}", runs[1]);
    e.fargate.remove(&job.name).await;
    e.fargate.remove(&open.name).await;
}

/// Without the stack's closed subnets nothing changes: no network closes on Fargate, and a job
/// that asks for one is refused, never run with the internet. Nothing is made for it.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_stacks_closed_subnets_a_closed_network_is_refused() {
    use code_preview::Isolation;
    let e = env().await;
    assert!(!e.fargate.can().closed_egress);
    assert_eq!(e.fargate.network("pv_1", true).await.unwrap(), None, "no closed network to give");
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "closed\n").unwrap();
    let network = code_preview::isolation::Network { name: "pv_1".into(), gateway: PROXY.into(), closed: true };
    let job = code_preview::Job { keep: false, network: Some(network), ..service_job("roll-preview-closed", "serve", Some(8080)) };
    let refused = e.fargate.prepare(&job, tree.path()).await.unwrap_err().to_string();
    assert!(refused.contains("no route out") && refused.contains("wasn't started"), "{refused}");
    assert!(e.fake.calls("RunTask").is_empty() && e.store.keys("code/").await.is_empty(), "nothing was made for it");
    assert_eq!(e.fargate.closed_at("127.0.0.1".parse().unwrap()).await, None, "and no address is a closed task's");
}

/// An open job (its code not held to roll's products) never pulls a private ECR image: its task
/// pulls with roll's execution role, which reads the account's own repositories (the fleet's
/// image, the mirror's copies pulled with the stack's registry logins). Refused before anything
/// is made, with or without the stack's closed subnets; a public registry's image runs as before.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_job_never_pulls_a_private_ecr_image() {
    use code_preview::Isolation;
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "open\n").unwrap();
    for e in [env_closed().await, env().await] {
        for image in [
            "1.dkr.ecr.us-east-1.amazonaws.com/roll-docker-hub/library/busybox:1.37",
            "1.dkr.ecr.us-east-1.amazonaws.com/roll-cloud:fleet-1",
            "123456789012.dkr.ecr-fips.us-east-1.amazonaws.com/app:1",
            "123456789012.dkr-ecr.eu-west-1.on.aws/app:1",
        ] {
            let job = code_preview::Job { keep: false, image: image.into(), ..service_job("roll-preview-ecr", "serve", Some(8080)) };
            let refused = e.fargate.prepare(&job, tree.path()).await.unwrap_err();
            let c = refused.downcast_ref::<code_preview::isolation::Couldnt>().expect("a Couldnt");
            assert_eq!((c.cause, c.about), (Cause::Spec, Some(About::Image)), "{image}: {}", c.why);
            assert!(c.why.contains("private ECR"), "{image}: {}", c.why);
        }
        assert!(e.fake.calls("RegisterTaskDefinition").is_empty() && e.fake.calls("RunTask").is_empty() && e.store.keys("code/").await.is_empty(), "nothing was made for them");
        let public = code_preview::Job { keep: false, image: "public.ecr.aws/docker/library/busybox:1.37".into(), ..service_job("roll-preview-public", "serve", Some(8080)) };
        e.fargate.prepare(&public, tree.path()).await.unwrap();
        e.fargate.remove(&public.name).await;
    }
}

/// An address a closed task let go of is never another's list: when the node removes a closed
/// task and starts another of another preview at the same address (every task of the fake has
/// one), the proxy says the new one's network at once, never what it read of the old; once
/// that one is removed too, the address is nobody's.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_a_closed_task_let_go_of_never_keeps_its_list() {
    use code_preview::Isolation;
    let e = env_closed().await;
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "closed\n").unwrap();
    for preview in ["pv_1", "pv_2"] {
        let network = e.fargate.network(preview, true).await.unwrap().expect("a closed network");
        let job = code_preview::Job { keep: false, network: Some(network), ..service_job(&format!("roll-preview-{preview}"), "serve", Some(8080)) };
        e.fargate.prepare(&job, tree.path()).await.unwrap();
        e.fargate.start(&job.name, 8080).await.unwrap();
        assert_eq!(e.fargate.closed_at(ip).await.as_deref(), Some(preview), "the task at the address now");
        e.fargate.remove(&job.name).await;
    }
    assert_eq!(e.fargate.closed_at(ip).await, None, "removed, its address is nobody's");
}
