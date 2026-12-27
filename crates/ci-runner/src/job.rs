//! One job on the runner: claim its attempt, fetch its tree with the attempt's grant, run its
//! container, send its output as it comes, keep its lease, report its end, remove what it made.
//! On roll's own machine there's no claim and no lease to keep, and what it sends goes on the
//! machine's link ([`crate::wire`]).

use crate::trees::Held;
use crate::{Engine, Event, Shared, container, docker};
use agent_proto::ci::{About, End, Ended, MAX_USED, Offer, PieceKind, Renewed, Start, Whose};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// How long a killed job's output is read on (its timeout, a stop, a lost lease).
const KILL_DRAIN: Duration = Duration::from_secs(10);
/// What one output call carries at most (roll takes up to 1 MiB).
const OUTPUT_BATCH: usize = 256 << 10;
const OUTPUT_EVERY: Duration = Duration::from_millis(250);
/// What one job sends at most: past it, one line says so and the rest is dropped (roll keeps
/// 16 MiB of a run's log; the summary has the end).
const OUTPUT_CAP: u64 = 64 << 20;
/// The largest tree bundle taken (roll_fetch's own bound on what it unpacks is the same).
const MAX_BUNDLE: u64 = 2 << 30;

fn url(shared: &Shared, job: &str, attempt: u32, what: &str) -> String {
    format!("{}/v1/code/ci/jobs/{}/{attempt}/{what}", shared.cfg.api.trim_end_matches('/'), urlencode(job))
}

fn urlencode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Why a job stopped before its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Halt {
    /// roll said to stop (a person cancelled it, or roll gave the attempt up).
    Cancelled,
    /// The lease couldn't be renewed for a whole lease: roll has given the attempt up.
    Lost,
}

pub(crate) async fn run(shared: &Arc<Shared>, offer: Offer) {
    let said = |s: String| (shared.on)(Event::Job { repo: offer.repo.clone(), check: offer.check.clone(), job: offer.job.clone(), said: s });
    // This process's key goes with the claim: the attempt's values come sealed to it.
    let body = agent_proto::ci::Claim { seal_key: shared.seal.1.clone() };
    let claim = shared.http.post(url(shared, &offer.job, offer.attempt, "claim")).bearer_auth(&shared.cfg.token).json(&body).send().await;
    // Not claimed: its slot is free again, and the offer may come again (another attempt, or the
    // same one once roll has room for this runner).
    let unclaimed = || async {
        shared.running.lock().await.remove(&offer.job);
        shared.claimed.lock().await.remove(&(offer.job.clone(), offer.attempt));
    };
    let start: Start = match claim {
        Ok(r) if r.status().is_success() => match r.json().await {
            Ok(s) => s,
            Err(e) => {
                unclaimed().await;
                return said(format!("roll's answer to the claim didn't parse: {e}"));
            }
        },
        // Another runner took it, it isn't waiting any more, or roll has no room for this runner.
        Ok(_) => return unclaimed().await,
        Err(e) => {
            unclaimed().await;
            return said(format!("claiming it: {e}"));
        }
    };
    let (halt_tx, halt_rx) = watch::channel(None::<Halt>);
    let renewer = tokio::spawn(renew(shared.clone(), start.job.clone(), start.attempt, start.lease_ms, halt_tx.clone()));
    let (ended, report) = attempt(shared, &start, halt_rx, halt_tx).await;
    renewer.abort();
    // Its end, tried a few times: roll counts it once whatever arrives twice.
    let mut wait = Duration::from_millis(500);
    for _ in 0..8 {
        match shared.http.post(url(shared, &start.job, start.attempt, "ended")).bearer_auth(&shared.cfg.token).json(&ended).send().await {
            Ok(r) if r.status().is_success() => break,
            Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => tokio::time::sleep(retry_after(&r)).await,
            // roll gave the attempt up (its lease, a cancel): nothing to report to.
            Ok(r) if r.status().is_client_error() => break,
            _ => {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
        }
    }
    shared.running.lock().await.remove(&start.job);
    said(report);
}

/// A job roll gave this machine of its own: run, and everything it says handed to the link.
pub(crate) fn start(shared: &Arc<Shared>, start: Start) {
    let (halt_tx, halt_rx) = watch::channel(None::<Halt>);
    shared.wire.open(&start.job, halt_tx.clone());
    let shared = shared.clone();
    tokio::spawn(async move {
        let (ended, report) = attempt(&shared, &start, halt_rx, halt_tx).await;
        shared.running.lock().await.remove(&start.job);
        let end = serde_json::to_vec(&ended).unwrap_or_default();
        shared.wire.send(&start.job, PieceKind::Ended, end).await;
        (shared.on)(Event::Job { repo: start.repo, check: start.check, job: start.job, said: report });
    });
}

/// Run a started attempt to its end and remove everything made for it: its end, and what the
/// runner's log says of it.
async fn attempt(shared: &Arc<Shared>, start: &Start, halt: watch::Receiver<Option<Halt>>, halt_tx: watch::Sender<Option<Halt>>) -> (Ended, String) {
    let name = format!("roll-ci-{}", docker::random_suffix());
    shared.running.lock().await.insert(start.job.clone(), name.clone());
    (shared.on)(Event::Job { repo: start.repo.clone(), check: start.check.clone(), job: start.job.clone(), said: format!("started (attempt {}) as {name}", start.attempt) });
    let dir = shared.jobs().join(format!("{}-{}", sanitize(&start.job), start.attempt));
    let began = Instant::now();
    let ended = execute(shared, start, &name, &dir, halt, halt_tx).await;
    if shared.cfg.engine == Engine::Docker {
        container::remove(&name).await;
    }
    let _ = tokio::fs::remove_dir_all(&dir).await;
    let report = match &ended.end {
        End::Exited { code } => format!("exited with {code} after {:.1}s", began.elapsed().as_secs_f64()),
        End::OutOfMemory => "ran out of memory".into(),
        End::TimedOut => "timed out".into(),
        End::Couldnt { why, .. } => format!("couldn't run: {why}"),
    };
    (ended, report)
}

/// What a 429 asks to wait (its `Retry-After`, a second to a minute).
fn retry_after(r: &reqwest::Response) -> Duration {
    let s = r.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1);
    Duration::from_secs(s.clamp(1, 60))
}

fn sanitize(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect()
}

/// Keep the attempt's lease: every third of it. roll may answer "stop"; a lease not renewed for
/// a whole lease is lost, and the job stops too.
async fn renew(shared: Arc<Shared>, job: String, attempt: u32, lease_ms: u64, halt: watch::Sender<Option<Halt>>) {
    let lease = Duration::from_millis(lease_ms.max(3_000));
    let mut ok = Instant::now();
    loop {
        tokio::time::sleep(lease / 3).await;
        let r = shared.http.post(url(&shared, &job, attempt, "renew")).bearer_auth(&shared.cfg.token).json(&serde_json::json!({})).timeout(lease / 3).send().await;
        match r {
            Ok(r) if r.status().is_success() => {
                ok = Instant::now();
                if r.json::<Renewed>().await.is_ok_and(|r| r.cancel) {
                    let _ = halt.send(Some(Halt::Cancelled));
                    return;
                }
            }
            // Too often for roll: it counts as a failed renewal, tried again next time.
            Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS && ok.elapsed() < lease => {}
            // roll refuses the attempt: it was given up.
            Ok(r) if r.status().is_client_error() && r.status() != reqwest::StatusCode::TOO_MANY_REQUESTS => {
                let _ = halt.send(Some(Halt::Cancelled));
                return;
            }
            _ if ok.elapsed() >= lease => {
                let _ = halt.send(Some(Halt::Lost));
                return;
            }
            _ => {}
        }
    }
}

fn couldnt(whose: Whose, why: String) -> End {
    End::Couldnt { whose, about: None, why }
}

async fn execute(shared: &Arc<Shared>, start: &Start, name: &str, dir: &Path, mut halt: watch::Receiver<Option<Halt>>, halt_tx: watch::Sender<Option<Halt>>) -> Ended {
    let t0 = Instant::now();
    let fail = |end: End| Ended { end, short: None, prepare_ms: t0.elapsed().as_millis() as u64, run_ms: 0 };
    // The tree, with this attempt's grant (never the runner's token).
    let tree = match tree(shared, start, dir).await {
        Ok(t) => t,
        Err(e) => return fail(couldnt(Whose::Runner, format!("fetching the tree: {e:#}"))),
    };
    // The values, opened with this process's key: they live in this job's memory and its
    // container's environment, and go when the job ends.
    let mut env = zeroize::Zeroizing::new(start.env.clone());
    if let Some(sealed) = &start.sealed_env {
        let opened = agent_proto::seal::open_with(&shared.seal.0, &Start::seal_context(&start.job, start.attempt), sealed)
            .ok()
            .and_then(|plain| serde_json::from_slice::<Vec<(String, String)>>(&plain).ok());
        match opened {
            Some(values) => env.extend(values),
            None => return fail(couldnt(Whose::Runner, "its secret values didn't open with this runner's key".into())),
        }
    }
    let spec = container::Spec { name, runner: shared.runner.get().map(String::as_str).unwrap_or("unknown"), image: &start.image, run: &start.run, env: &env, cpus: start.cpus, memory_mb: start.memory_mb, watch: start.watch.as_ref().filter(|_| shared.cfg.watch), layer: shared.cfg.machine.is_some().then_some(dir) };
    let mut watched = false;
    if shared.cfg.engine == Engine::Docker {
        let made = tokio::select! {
            r = container::prepare(&spec, tree.path()) => r,
            _ = halted(&mut halt) => Err(container::Couldnt { whose: Whose::Runner, about: None, why: "stopped before it started".into() }),
        };
        match made {
            Ok(w) => watched = w,
            Err(c) => return fail(End::Couldnt { whose: c.whose, about: c.about, why: c.why }),
        }
    }
    let prepared = t0.elapsed();
    let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
    let pump = tokio::spawn(send_output(shared.clone(), start.job.clone(), start.attempt, rx, halt_tx));
    let timeout = Duration::from_millis(start.timeout_ms.max(1));
    let mut job = Box::pin(async {
        match shared.cfg.engine {
            Engine::Docker => container::attach(name, tx).await,
            Engine::Fake => Ok(fake(&start.run, &env, tx).await),
        }
    });
    let got = tokio::select! {
        r = tokio::time::timeout(timeout, &mut job) => Ok(r),
        h = halted(&mut halt) => Err(h),
    };
    let mut short = None;
    let mut end = match got {
        Ok(Ok(Ok(137))) if shared.cfg.engine == Engine::Docker && container::oom_killed(name).await => End::OutOfMemory,
        Ok(Ok(Ok(code))) => End::Exited { code },
        Ok(Ok(Err(c))) => End::Couldnt { whose: c.whose, about: c.about, why: c.why },
        stopped => {
            // Still running (its timeout, a stop, a lost lease): killed, and its output read on
            // to its end, so what it printed up to then still goes to roll.
            if shared.cfg.engine == Engine::Docker {
                container::kill(name).await;
            }
            if tokio::time::timeout(KILL_DRAIN, &mut job).await.is_err() {
                short = Some(format!("the runner killed the job and couldn't read what it printed after that within {} s", KILL_DRAIN.as_secs()));
            }
            match stopped {
                Ok(_) => End::TimedOut,
                Err(Some(Halt::Lost)) => couldnt(Whose::Runner, "its lease couldn't be renewed, so the runner stopped it".into()),
                Err(_) => couldnt(Whose::Runner, "roll stopped it".into()),
            }
        }
    };
    let ran = t0.elapsed().saturating_sub(prepared);
    // Its output's end: the pump finishes once the attach is gone.
    drop(job);
    // What a pass used; and of a 127, whether there was a `sh` to run it at all (which Docker
    // itself says of an unwatched one).
    let mut used = None;
    if watched
        && let End::Exited { code: code @ (0 | 127) } = end
        && let Some(report) = container::used(name).await
        && let Some(r) = ci_watch::Report::parse(&report)
    {
        match r.no_shell {
            Some(errno) => end = End::Couldnt { whose: Whose::Spec, about: Some(About::Image), why: format!("the image has no sh it can run (errno {errno})") },
            None => used = (code == 0).then_some(report),
        }
    }
    if shared.cfg.engine == Engine::Docker {
        container::remove(name).await;
    }
    // Every byte it printed goes before its end; one that couldn't go is said.
    let unsent = pump.await.ok().flatten();
    if let Some(report) = used {
        send_used(shared, start, report).await;
    }
    Ended { end, short: short.or(unsent), prepare_ms: prepared.as_millis() as u64, run_ms: ran.as_millis() as u64 }
}

/// What a passing job used, before its end. The pass counts without it (roll just can't let it
/// stand for later changes), so what can't be sent isn't: never a reason to fail or hold a job.
async fn send_used(shared: &Shared, start: &Start, report: Vec<u8>) {
    let packed = tokio::task::spawn_blocking(move || {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &report).and_then(|()| gz.finish())
    });
    let Ok(Ok(packed)) = packed.await else { return };
    if packed.len() > MAX_USED {
        return;
    }
    if shared.cfg.machine.is_some() {
        shared.wire.send(&start.job, PieceKind::Used, packed).await;
        return;
    }
    for attempt in 0..3u32 {
        let r = shared.http.post(url(shared, &start.job, start.attempt, "used")).bearer_auth(&shared.cfg.token).timeout(Duration::from_secs(30)).body(packed.clone()).send().await;
        match r {
            Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => tokio::time::sleep(retry_after(&r)).await,
            Ok(r) if r.status().is_success() || r.status().is_client_error() => return,
            _ => tokio::time::sleep(Duration::from_millis(300 << attempt)).await,
        }
    }
}

/// Until roll says stop (or the lease is lost): why.
async fn halted(rx: &mut watch::Receiver<Option<Halt>>) -> Option<Halt> {
    rx.wait_for(Option::is_some).await.ok().and_then(|h| *h)
}

/// The attempt's tree: one a job of this runner already has, or fetched. roll lets an attempt
/// fetch it twice: a transfer that fails is tried once more, whole. A 503 or 429 (roll busy
/// packing, or this runner over its budget) spends no fetch, and is waited out.
async fn tree(shared: &Shared, start: &Start, dir: &Path) -> anyhow::Result<Held> {
    let fetch = |mut base: Option<(String, Held)>, tree: std::path::PathBuf| async move {
        let mut failed = None;
        let mut waits = 0;
        for _ in 0..2 {
            loop {
                match download(shared, start, dir, base.as_ref(), &tree).await {
                    Ok(()) => return Ok(()),
                    Err(Fetch::Wait(d)) if waits < 60 => {
                        waits += 1;
                        tokio::time::sleep(d).await;
                    }
                    Err(Fetch::Wait(_)) => anyhow::bail!("roll stayed too busy to send the tree"),
                    Err(Fetch::Failed(e)) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            base = None;
            let _ = tokio::fs::remove_dir_all(&tree).await;
        }
        Err(failed.unwrap_or_else(|| anyhow::anyhow!("the tree couldn't be fetched")))
    };
    shared.trees.get(&shared.jobs(), &start.repo, &start.changeset, fetch).await
}

enum Fetch {
    Wait(Duration),
    Failed(anyhow::Error),
}

macro_rules! failed_from {
    ($($t:ty),*) => {$(
        impl From<$t> for Fetch {
            fn from(e: $t) -> Fetch {
                Fetch::Failed(e.into())
            }
        }
    )*};
}
failed_from!(std::io::Error, reqwest::Error, anyhow::Error, tokio::task::JoinError);

async fn download(shared: &Shared, start: &Start, dir: &Path, base: Option<&(String, Held)>, tree: &Path) -> Result<(), Fetch> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    tokio::fs::create_dir_all(dir).await?;
    let bundle = dir.join("bundle");
    let (mut at, token) = match &shared.cfg.machine {
        Some(machine) => (format!("{}/v1/code/ci/machines/{machine}/trees/{}", shared.cfg.api.trim_end_matches('/'), urlencode(&start.changeset)), &shared.cfg.token),
        None => (url(shared, &start.job, start.attempt, "tree"), &start.grant),
    };
    if let Some((changeset, _)) = base {
        at = format!("{at}?have={changeset}");
    }
    let r = shared.http.get(at).bearer_auth(token).timeout(Duration::from_secs(600)).send().await?;
    if matches!(r.status(), reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE) {
        return Err(Fetch::Wait(retry_after(&r)));
    }
    if !r.status().is_success() {
        return Err(Fetch::Failed(anyhow::anyhow!("roll answered {}", r.status())));
    }
    let from = base.filter(|_| r.headers().contains_key(agent_proto::ci::DELTA)).map(|(_, held)| held.path().to_path_buf());
    let mut f = tokio::fs::File::create(&bundle).await?;
    let mut n = 0u64;
    let mut body = r.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        n += chunk.len() as u64;
        if n > MAX_BUNDLE {
            return Err(Fetch::Failed(anyhow::anyhow!("the tree is larger than {} GiB", MAX_BUNDLE >> 30)));
        }
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    drop(f);
    let (bundle, tree, env) = (bundle.clone(), tree.to_path_buf(), dir.join("env"));
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let file = std::fs::File::open(&bundle)?;
        let file = std::io::BufReader::new(file);
        // Open, it's read to its end; its bytes and the (empty) env go now, not with the job.
        std::fs::remove_file(&bundle)?;
        match from {
            Some(from) => {
                roll_fetch::link_tree(&from, &tree)?;
                roll_fetch::apply_delta(file, &tree, roll_fetch::Limits::default())?;
            }
            None => {
                std::fs::create_dir(&tree)?;
                roll_fetch::unpack(file, &tree, &env, roll_fetch::Limits::default())?;
                std::fs::remove_file(&env)?;
            }
        }
        Ok(())
    })
    .await??;
    Ok(())
}

/// The job's output to roll in numbered calls, batched; past [`OUTPUT_CAP`] one line says so and
/// the rest is dropped. roll may answer "stop".
/// `Some(why)` when not all of it could go.
async fn send_output(shared: Arc<Shared>, job: String, attempt: u32, mut rx: mpsc::Receiver<Vec<u8>>, halt: watch::Sender<Option<Halt>>) -> Option<String> {
    let mut seq = 0u64;
    let mut sent = 0u64;
    let mut buf: Vec<u8> = Vec::new();
    let mut open = true;
    while open || !buf.is_empty() {
        if open && buf.len() < OUTPUT_BATCH {
            match tokio::time::timeout(OUTPUT_EVERY, rx.recv()).await {
                Ok(Some(b)) => {
                    buf.extend_from_slice(&b);
                    if buf.len() < OUTPUT_BATCH {
                        continue;
                    }
                }
                Ok(None) => open = false,
                Err(_) => {}
            }
        }
        if buf.is_empty() {
            continue;
        }
        let take = buf.len().min(OUTPUT_BATCH);
        let mut piece: Vec<u8> = buf.drain(..take).collect();
        if sent >= OUTPUT_CAP {
            continue;
        }
        if sent + piece.len() as u64 > OUTPUT_CAP {
            piece.truncate((OUTPUT_CAP - sent) as usize);
            piece.extend_from_slice(b"\n[roll ci runner: the job printed more than 64 MiB; the rest wasn't sent]\n");
        }
        sent += piece.len() as u64;
        if shared.cfg.machine.is_some() {
            // roll let go of the job, which stops it.
            if !shared.wire.send(&job, PieceKind::Output, piece).await {
                return None;
            }
            continue;
        }
        seq += 1;
        let (mut failures, mut waits) = (0u32, 0u32);
        // Sent until taken: a 429 waits what roll asks (the job's output backs up meanwhile, and
        // the job with it); a few failures on the way are tried again. Told to stop, it goes on
        // sending: what the job printed up to the stop still counts.
        loop {
            let r = shared.http.post(format!("{}?seq={seq}", url(&shared, &job, attempt, "output"))).bearer_auth(&shared.cfg.token).body(piece.clone()).send().await;
            match r {
                Ok(r) if r.status().is_success() => {
                    if r.json::<Renewed>().await.is_ok_and(|r| r.cancel) {
                        let _ = halt.send(Some(Halt::Cancelled));
                    }
                    break;
                }
                Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS && waits < 120 => {
                    waits += 1;
                    tokio::time::sleep(retry_after(&r)).await;
                }
                // roll refuses the attempt (it was given up): nothing more of it is taken.
                Ok(r) if r.status().is_client_error() => {
                    let _ = halt.send(Some(Halt::Cancelled));
                    return Some(format!("roll refused the job's output ({})", r.status()));
                }
                _ if failures < 3 => {
                    tokio::time::sleep(Duration::from_millis(300 << failures)).await;
                    failures += 1;
                }
                _ => return Some("the runner couldn't send all of the job's output to roll".into()),
            }
        }
    }
    None
}

/// [`Engine::Fake`]: prints its command with `$NAME`s replaced by the job's environment, and
/// exits with a trailing `exit N`'s code.
async fn fake(run: &str, env: &[(String, String)], out: mpsc::Sender<Vec<u8>>) -> i32 {
    let mut text = run.to_string();
    let mut env: Vec<&(String, String)> = env.iter().collect();
    // Longest names first: `$TOKEN_X` before `$TOKEN`.
    env.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
    for (k, v) in env {
        text = text.replace(&format!("${k}"), v);
    }
    let code = text.rsplit_once("exit ").and_then(|(_, c)| c.trim().trim_end_matches(';').parse().ok()).unwrap_or(0);
    let _ = out.send(format!("{text}\n").into_bytes()).await;
    code
}
