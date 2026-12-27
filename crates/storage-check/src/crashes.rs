//! Lost answers, nodes that take a database from each other, `kill -9`, and the garbage they leave.

use crate::books::{Node, Product, keep};
use crate::run::{Run, encode};
use crate::wire::Trouble;
use anyhow::{Context, Result, bail, ensure};
use futures::TryStreamExt;
use futures::future::try_join_all;
use rand::Rng;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use tenant_log::{At, Error, LogConfig, State};

/// Every write may be refused with 503 or 409, stored without an answer, or sent twice at once.
pub async fn trouble(run: &Run) -> Result<()> {
    let node = Node::start(run, "trouble", "a", LogConfig::default(), true).await?;
    let ids: Vec<String> = Product::ALL.iter().flat_map(|p| (0..5).map(|i| p.id(i))).collect();
    for id in &ids {
        node.create(id).await?;
    }
    *run.meter.trouble.lock() = Trouble { busy: 0.05, conflict: 0.08, lost: 0.05, twice: 0.08, unfinished: false };
    let kept = try_join_all(ids.iter().map(|id| keep(&node, id, |n| n >= 150, |_| {}))).await;
    *run.meter.trouble.lock() = Trouble::default();
    let errors: u64 = kept?.iter().map(|k| k.1).sum();
    let other = Node::start(run, "trouble", "b", LogConfig::default(), true).await?;
    for id in &ids {
        let (book, last) = other.open(id).await?;
        ensure!(last == 150, "{id}: 150 commits were told, {last} are there");
        book.close().await?;
    }
    let made: Vec<u64> = run.meter.made.iter().map(|n| n.load(SeqCst)).collect();
    run.ok(format!("15 databases, 2,250 commits, with {} writes answered 503 (by this program: S3 doesn't do it at will), {} conditional writes answered 409 (of every other one storage has the write), {} answers lost, {} writes sent twice at once: another node finds every commit. {errors} commits were told as errors", made[0], made[3], made[1], made[2]));
    Ok(())
}

/// Two processes commit to one database, each as often as it gets it. No lease keeps them apart.
pub async fn contest(run: &Run) -> Result<()> {
    let log = run.log("contest", "judge", LogConfig::default()).await?;
    log.create("log/x", State::default(), Duration::ZERO).await?;
    let mut two = [run.process("contest", "contest", "a", 6000)?, run.process("contest", "contest", "b", 6000)?];
    let [a, b] = &mut two;
    tokio::try_join!(a.hear(Duration::from_secs(60), "over"), b.hear(Duration::from_secs(60), "over"))?;
    let mut said = Vec::new();
    for p in two {
        said.push(p.end(Duration::from_secs(10)).await?);
    }
    let mut o = log.open("log/x").await?;
    let mut there = BTreeMap::new();
    while let Some(f) = o.replay.try_next().await? {
        ensure!(f.lsn == there.len() as u64 + 1, "frame {} after {}", f.lsn, there.len());
        there.insert(f.lsn, String::from_utf8_lossy(&f.payload).into_owned());
    }
    o.tenant.close().await?;
    let all: HashSet<&String> = there.values().collect();
    ensure!(all.len() == there.len(), "a commit is there twice");
    let (mut n, mut wrong) = ([[0; 3]; 2], Vec::new());
    for (who, said) in said.iter().enumerate() {
        for line in said.iter().filter(|l| *l != "over") {
            let mut w = line.split(' ');
            let (what, lsn, payload) = (w.next().unwrap_or(""), w.next().and_then(|n| n.parse::<u64>().ok()).context("a number")?, w.next().unwrap_or("").to_string());
            let is_there = all.contains(&payload);
            match what {
                "stored" => {
                    n[who][0] += 1;
                    if there.get(&lsn) != Some(&payload) {
                        wrong.push(format!("{payload} was told as stored at {lsn}, where {:?} is", there.get(&lsn)));
                    }
                }
                "not" => {
                    n[who][1] += 1;
                    if is_there {
                        wrong.push(format!("{payload} was told as not stored, and is there"));
                    }
                }
                _ => n[who][2] += 1,
            }
        }
    }
    let what = format!("two processes take one database from each other: a and b were told (stored, not stored, maybe) {n:?}, {} commits are there", there.len());
    run.expect(wrong.is_empty() && n[0][0] > 0 && n[1][0] > 0, if wrong.is_empty() { what } else { format!("{what}; {} are wrong: {}", wrong.len(), wrong[..wrong.len().min(3)].join("; ")) });
    Ok(())
}

async fn contestant(run: &Run, part: &str, node: &str, say: &(dyn Fn(String) + Sync)) -> Result<()> {
    let log = run.log(part, node, LogConfig::default()).await?;
    let (end, mut n) = (Instant::now() + Duration::from_secs(15), 0);
    while Instant::now() < end {
        let Ok(o) = log.open("log/x").await else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        let commits = rand::thread_rng().gen_range(1..30);
        'open: for _ in 0..commits {
            // Some at a time, as sessions do.
            let mut some = Vec::new();
            for _ in 0..rand::thread_rng().gen_range(1..4) {
                n += 1;
                let payload = format!("{node}:{n}");
                match o.tenant.append(&[payload.as_bytes()]) {
                    Ok(lsn) => some.push((lsn, payload)),
                    Err(_) => break,
                }
            }
            if some.is_empty() {
                break;
            }
            let mut gone = false;
            for (lsn, payload) in some {
                match o.tenant.durable(lsn).await {
                    Ok(()) => say(format!("stored {lsn} {payload}")),
                    Err(Error::Fenced(_)) => (gone, _) = (true, say(format!("not {lsn} {payload}"))),
                    Err(_) => (gone, _) = (true, say(format!("maybe {lsn} {payload}"))),
                }
            }
            if gone {
                break 'open;
            }
        }
        if rand::thread_rng().gen_bool(0.3) {
            let _ = o.tenant.close().await;
        }
        let pause = rand::thread_rng().gen_range(0..150);
        tokio::time::sleep(Duration::from_millis(pause)).await;
    }
    Ok(())
}

fn victims() -> Vec<String> {
    Product::ALL.iter().flat_map(|p| (0..4).map(|i| p.id(i))).collect()
}

/// A process that commits to twelve databases is killed, five times; then what it told is looked for.
pub async fn killed(run: &Run) -> Result<()> {
    let judge = Node::start(run, "killed", "judge", LogConfig::default(), true).await?;
    for id in victims() {
        judge.create(&id).await?;
    }
    let (mut told, mut more) = (0, 0);
    for round in 0..5 {
        let mut p = run.process("write", "killed", &format!("n{round}"), 5000)?;
        ensure!(p.hear(Duration::from_secs(60), "ready").await?, "the process that writes doesn't begin: {:?}", p.said);
        let long = rand::thread_rng().gen_range(1500..4500);
        p.hear(Duration::from_millis(long), "").await?;
        let said = p.kill().await?;
        let mut last = BTreeMap::new();
        for line in said.iter().filter(|l| *l != "ready") {
            let (id, n) = line.split_once(' ').context("a database and a number")?;
            last.insert(id.to_string(), n.parse::<u64>()?);
        }
        told += said.len() - 1;
        for id in victims() {
            let (book, there) = judge.open(&id).await?;
            if let Some(last) = last.get(&id) {
                ensure!((*last..=last + 1).contains(&there), "round {round}, {id}: commit {last} was told before the kill, and {there} is there");
                more += there - last;
            }
            book.close().await?;
        }
    }
    run.ok(format!("kill -9 of a process that commits to 12 databases, 5 times: all {told} commits it told are there, each database whole; {more} more were stored and not told"));
    Ok(())
}

/// A node that dies while it stores a layer in parts leaves the parts.
pub async fn unfinished(run: &Run) -> Result<()> {
    let judge = Node::start(run, "parts", "judge", LogConfig::default(), false).await?;
    judge.create("sqlite/big").await?;
    let mut p = run.process("import", "parts", "n", 2000)?;
    if !p.hear(Duration::from_secs(90), "holding").await? {
        run.note("no upload in parts was begun by an import of 48 MB");
        return Ok(());
    }
    p.kill().await?;
    let left = run.unfinished().await?;
    // It opens, whichever of the import was stored.
    judge.open("sqlite/big").await?;
    run.expect(!left.is_empty(), format!("sqlite-store writes large layers in parts: {} unfinished upload is left by a node that died, billed until somebody ends it. The bucket needs AbortIncompleteMultipartUpload", left.len()));
    for (key, id) in &left {
        run.abort(key, id).await?;
    }
    let left = run.unfinished().await?.len();
    run.expect(left == 0, format!("ended by hand: {left} are left"));
    Ok(())
}

/// What nobody needs goes after a quarantine of some seconds, and nothing else.
pub async fn garbage(run: &Run) -> Result<()> {
    let cfg = LogConfig { quarantine: Duration::from_secs(6), ..Default::default() };
    let node = Node::start(run, "garbage", "a", cfg.clone(), true).await?;
    let o = run.objects("garbage")?;
    let ids: Vec<String> = Product::ALL.iter().flat_map(|p| (0..4).map(|i| p.id(i))).collect();
    for id in &ids {
        node.create(id).await?;
        node.log.set_retention(id, Duration::ZERO).await?;
    }
    try_join_all(ids.iter().map(|id| keep(&node, id, |n| n >= 130, |_| {}))).await?;
    // A branch keeps what its parent lets go; the parents of one kind go altogether.
    for p in Product::ALL {
        node.log.branch(&p.id(0), &p.id("branch"), At::Now, Duration::ZERO).await?;
    }
    try_join_all(ids.iter().filter(|id| !id.ends_with("/1")).map(|id| keep(&node, id, |n| n >= 260, |_| {}))).await?;
    let dead: Vec<&String> = ids.iter().filter(|id| id.ends_with("/0") || id.ends_with("/1")).collect();
    for id in &dead {
        node.log.delete(id).await?;
    }
    let before = o.list("dblog/").await?;
    let (began, mut passes, mut gone) = (Instant::now(), 0, 0);
    while began.elapsed() < Duration::from_secs(45) {
        let c = node.log.collect_garbage().await?;
        (passes, gone) = (passes + 1, gone + c.gone);
        ensure!(c.held.is_empty(), "a pass wants somebody to look: {:?}", c.held);
        let Some(next) = c.next_ms else { break };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
        tokio::time::sleep(Duration::from_millis((next - now).clamp(200, 5000) as u64)).await;
    }
    let after = o.list("dblog/").await?;
    let bytes = |l: &[(String, u64)]| l.iter().map(|k| k.1).sum::<u64>() / 1000;
    run.note(format!("garbage: {passes} passes in {:.0} s deleted {gone} objects; {} objects of {} KB before, {} of {} KB after", began.elapsed().as_secs_f64(), before.len(), bytes(&before), after.len(), bytes(&after)));
    run.expect(gone > 0 && after.len() < before.len(), "a pass finds garbage");
    // Everything alive is whole, as another node sees it.
    let other = Node::start(run, "garbage", "b", cfg, true).await?;
    for id in ids.iter().filter(|id| !dead.contains(id)) {
        let (_, last) = other.open(id).await?;
        ensure!(last == 260, "{id}: {last} of 260 commits after garbage collection");
    }
    for p in Product::ALL {
        let (_, last) = other.open(&p.id("branch")).await?;
        ensure!(last == 130, "{}: {last} of 130 commits after its parent went", p.id("branch"));
    }
    run.ok("what is alive is whole after garbage collection, and so are branches of what was deleted");
    let of_dead: BTreeSet<&str> = after.iter().map(|k| k.0.as_str()).filter(|k| k.starts_with("dblog/t/log/1/") || k.starts_with("dblog/t/sqlite/1/") || k.starts_with("dblog/t/mysql/1/")).collect();
    run.expect(of_dead.is_empty(), format!("of deleted databases without branches nothing is left {of_dead:?}"));
    Ok(())
}

/// What the other processes do ([`Run::process`]).
pub async fn other(run: &Run, what: &str, part: &str, name: &str) -> Result<()> {
    let say = |s: String| println!("{} {s}", encode(run.meter.tally()));
    match what {
        "contest" => {
            contestant(run, part, name, &say).await?;
            say("over".into());
        }
        "write" => {
            let node = Node::start(run, part, name, LogConfig::default(), true).await?;
            say("ready".into());
            let ids = victims();
            try_join_all(ids.iter().map(|id| keep(&node, id, |_| false, move |n| say(format!("{id} {n}"))))).await?;
        }
        "import" => {
            run.meter.trouble.lock().unfinished = true;
            let log = run.log(part, name, LogConfig::default()).await?;
            let store = sqlite_store::Store::start(log, sqlite_store::StoreConfig { spill_bytes: 24 << 20, ..Default::default() })?;
            let db = store.open("sqlite/big").await?;
            let import = async {
                let mut w = db.write(None, crate::books::WAIT).await?;
                for some in 0..24u32 {
                    w.put((0..512).map(|i| (some * 512 + i + 1, crate::books::value(0, sqlite_store::PAGE))).collect()).await?;
                }
                let v = w.commit(vec![], 24 * 512).await?.version;
                db.durable(v).await?;
                db.settled().await;
                Ok::<_, sqlite_store::Error>(())
            };
            tokio::pin!(import);
            loop {
                if run.meter.holds.load(SeqCst) {
                    say("holding".into());
                    std::future::pending::<()>().await;
                }
                tokio::select! {
                    r = &mut import => return Ok(r?),
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
        }
        _ => bail!("no such process: {what}"),
    }
    Ok(())
}
