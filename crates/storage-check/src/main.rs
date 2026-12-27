//! roll sqlite's and roll mysql's storage against a real S3 endpoint (docs/databases/real-storage.md).
//!
//! ```text
//! ROLL_E2E_S3_BUCKET=b ROLL_E2E_S3_ENDPOINT=http://127.0.0.1:59100 AWS_ACCESS_KEY_ID=… AWS_SECRET_ACCESS_KEY=… \
//!     cargo run --release -p storage-check [-- --requests 40000 --mb 4000 --minutes 15 --only races,wakes]
//! ```
//!
//! It writes under `dblog-test/<run>/` alone, sends no more requests than `--requests` (each retry
//! counts), ends within `--minutes`, removes what it wrote, and says so if something is left:
//! `storage-check clean` removes what a run that was killed left. AWS itself has to be asked for with
//! `--aws`. The status is 1 if anything was wrong or left.

mod books;
mod crashes;
mod latency;
mod rules;
mod run;
mod wire;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use futures::{StreamExt, TryStreamExt};
use futures::future::LocalBoxFuture;
use object_store::ObjectStore;
use object_store::path::Path;
use run::{Place, ROOT, Run};
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use wire::Trouble;

#[derive(Parser)]
struct Args {
    #[arg(long, env = "ROLL_E2E_S3_BUCKET", global = true, default_value = "")]
    bucket: String,
    /// Without one it is AWS, and `--aws` has to say so.
    #[arg(long, env = "ROLL_E2E_S3_ENDPOINT", global = true)]
    endpoint: Option<String>,
    #[arg(long, env = "AWS_REGION", global = true, default_value = "us-east-1")]
    region: String,
    /// Yes, this is AWS: requests there cost money.
    #[arg(long, global = true)]
    aws: bool,
    /// The most requests of all processes together. Cleaning up may add 5,000 (most cost nothing).
    #[arg(long, default_value_t = 40_000)]
    requests: u64,
    /// The most bytes all of them send and read, together.
    #[arg(long, default_value_t = 4000)]
    mb: u64,
    #[arg(long, default_value_t = 15)]
    minutes: u64,
    /// Only checks whose names begin with one of these.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    #[command(subcommand)]
    what: Option<What>,
}

#[derive(Subcommand)]
enum What {
    /// Remove everything under `dblog-test/`: what runs that were killed left.
    Clean,
    #[command(hide = true)]
    Other {
        what: String,
        #[arg(long)]
        prefix: String,
        #[arg(long)]
        part: String,
        #[arg(long)]
        node: String,
        #[arg(long)]
        requests: u64,
    },
}

type Check = for<'a> fn(&'a Run) -> LocalBoxFuture<'a, Result<()>>;

const CHECKS: [(&str, &str, u64, Check); 11] = [
    ("rules", "What S3 documents for conditional writes, and how it is read here", 60, |r| Box::pin(rules::conditions(r))),
    ("races", "Writers of one key at once", 120, |r| Box::pin(rules::races(r))),
    ("lists", "Lists, deletes and ranges", 90, |r| Box::pin(rules::lists_and_ranges(r))),
    ("large", "Large objects", 90, |r| Box::pin(rules::large(r))),
    ("trouble", "Requests refused, unanswered and doubled", 120, |r| Box::pin(crashes::trouble(r))),
    ("contest", "Two processes take a database from each other", 90, |r| Box::pin(crashes::contest(r))),
    ("killed", "kill -9 while it writes", 120, |r| Box::pin(crashes::killed(r))),
    ("parts", "kill -9 while a layer is stored in parts", 120, |r| Box::pin(crashes::unfinished(r))),
    ("garbage", "Garbage collection with a quarantine of 6 seconds", 120, |r| Box::pin(crashes::garbage(r))),
    ("commits", "Commits", 240, |r| Box::pin(latency::commits(r))),
    ("wakes", "Wakes and first reads", 600, |r| Box::pin(latency::wakes(r))),
];

#[tokio::main]
async fn main() -> Result<()> {
    let a = Args::parse();
    if a.bucket.is_empty() {
        bail!("which bucket? ROLL_E2E_S3_BUCKET");
    }
    if a.bucket.ends_with("--x-s3") {
        bail!("not for directory buckets: they have no conditional writes of this kind");
    }
    if a.aws != a.endpoint.as_ref().is_none_or(|e| e.contains("amazonaws.com")) {
        bail!("without ROLL_E2E_S3_ENDPOINT this is AWS itself, which costs money: say --aws, and only then");
    }
    // Never go and look for a machine's own role for some other server.
    if !a.aws && std::env::var_os("AWS_ACCESS_KEY_ID").is_none() {
        bail!("that server's keys go in AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY");
    }
    let place = Place { bucket: a.bucket, endpoint: a.endpoint, region: a.region };
    match a.what {
        Some(What::Other { what, prefix, part, node, requests }) => {
            let run = Run::new(place, prefix, requests, run::OTHERS_BYTES, true)?;
            // It ends when who started it does, however that was.
            std::thread::spawn(|| {
                let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
                std::process::exit(3);
            });
            tokio::select! {
                r = crashes::other(&run, &what, &part, &node) => r,
                _ = run.meter.spent() => bail!("another process used up its {requests} requests"),
            }
        }
        Some(What::Clean) => {
            let run = Run::new(place, ROOT.into(), 0, 0, false)?;
            clean(&run, 20_000).await
        }
        None => {
            tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "error".into())).with_writer(std::io::stderr).init();
            all(place, a.requests, a.mb << 20, a.minutes, &a.only).await
        }
    }
}

async fn all(place: Place, requests: u64, bytes: u64, minutes: u64, only: &[String]) -> Result<()> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let run = Run::new(place, format!("{ROOT}{now:x}-{:04x}/", rand::random::<u16>()), requests, bytes, false)?;
    println!("{} in {}, region {}, under {}", run.place.bucket, run.place.endpoint.as_deref().unwrap_or("AWS"), run.place.region, run.prefix);
    println!("at most {requests} requests (${:.2} if all were writes, us-east-1) {} MB both ways, {minutes} minutes", requests as f64 * 0.005 / 1000.0, bytes >> 20);
    // Two minutes of it are for cleaning up.
    let end = Instant::now() + Duration::from_secs(minutes.max(3) * 60 - 120);
    let mut stopped = false;
    for (name, what, most, check) in CHECKS.into_iter().filter(|c| only.is_empty() || only.iter().any(|o| c.0.starts_with(o.as_str()))) {
        let (before, began) = (run.meter.tally(), Instant::now());
        if stopped || began >= end {
            run.wrong(format!("{name}: not run, the time or the requests are used up"));
            continue;
        }
        println!("\n{what} ({name})");
        let r = tokio::select! {
            r = tokio::time::timeout(Duration::from_secs(most).min(end - began), check(&run)) => r.unwrap_or_else(|_| Err(anyhow::anyhow!("not over after {:.0} s", began.elapsed().as_secs_f64()))),
            _ = run.meter.spent() => { stopped = true; Err(anyhow::anyhow!("the run's bound of requests or bytes is reached")) }
            _ = tokio::signal::ctrl_c() => { stopped = true; Err(anyhow::anyhow!("interrupted")) }
        };
        *run.meter.trouble.lock() = Trouble::default();
        if let Err(e) = r {
            run.wrong(format!("{name}: {e:#}"));
            // Nothing else can go well without the rules, and it may not even be allowed to write.
            stopped |= name == "rules";
        }
        let used = run.meter.tally().since(before);
        println!("  {:.0} s, {}", began.elapsed().as_secs_f64(), used.per(1.0));
    }

    println!("\nHow it answered\n  | request | status | S3's code | times |\n  | --- | ---: | --- | ---: |");
    let answers = std::mem::take(&mut *run.meter.answers.lock());
    for ((kind, status, code), seen) in &answers {
        println!("  | {kind:?} | {status} | {code} | {} |", seen.count);
    }
    for ((kind, status, _), seen) in answers.iter().filter(|(_, s)| !s.body.is_empty()) {
        println!("  {kind:?} {status}: {}", seen.body);
    }
    let count = |status: u16| answers.iter().filter(|(a, _)| a.1 == status).map(|(_, s)| s.count).sum::<u64>();
    run.note(format!("409: {}, 412: {}, 503: {} (from this process's requests)", count(409), count(412), count(503)));
    latency::requests(run.meter.take_times());

    println!("\nCleaning up");
    if let Err(e) = clean(&run, 5000).await {
        run.wrong(format!("cleaning up: {e:#}"));
    }
    let used = run.meter.tally();
    println!("\n{} requests: {}", used.all(), used.per(1.0));
    println!("${:.3} at S3 Standard's prices in us-east-1; {} MB written, {} MB read", used.dollars(), used.up >> 20, used.down >> 20);
    let found = run.found();
    if found.is_empty() {
        println!("everything was right");
        return Ok(());
    }
    println!("{} WRONG:", found.len());
    found.iter().for_each(|f| println!("- {f}"));
    std::process::exit(1)
}

/// Remove everything under the run's keys, unfinished uploads and old versions too, and look whether it is
/// gone.
async fn clean(run: &Run, more: u64) -> Result<()> {
    run.meter.close(more).await;
    let (bucket, prefix) = (run.bucket()?, Path::from(run.prefix.as_str()));
    let (mut gone, mut ended, mut old) = (0, 0, 0);
    // Again until there is nothing, and once more after a while: what a killed process had on its way.
    let mut quiet = false;
    for pass in 0..40 {
        let keys: Vec<Path> = bucket.list(Some(&prefix)).map_ok(|m| m.location).try_collect().await?;
        let uploads = match run.unfinished().await {
            Ok(all) => all,
            Err(e) if pass == 0 => {
                run.wrong(format!("nobody knows of unfinished uploads: {e:#}"));
                Vec::new()
            }
            Err(_) => Vec::new(),
        };
        let found = keys.len() + uploads.len();
        (gone, ended) = (gone + keys.len(), ended + uploads.len());
        bucket.delete_stream(Box::pin(futures::stream::iter(keys.into_iter().map(Ok)))).try_collect::<Vec<_>>().await?;
        futures::stream::iter(uploads.iter().map(|(key, id)| run.abort(key, id))).buffer_unordered(8).try_collect::<Vec<_>>().await?;
        // After the objects, whose markers are versions too.
        let versions = match run.versions().await {
            Ok(all) => all,
            Err(e) if pass == 0 && run.meter.versioned.load(SeqCst) => return Err(e.context("the bucket keeps old versions, and they are LEFT")),
            Err(e) if pass == 0 => {
                run.note(format!("old versions can't be looked for. Nothing said that the bucket keeps any. ({})", e.to_string().chars().take(120).collect::<String>()));
                Vec::new()
            }
            Err(_) => Vec::new(),
        };
        old += versions.len();
        futures::stream::iter(versions.iter().map(|(key, v)| run.delete_version(key, v))).buffer_unordered(16).try_collect::<Vec<_>>().await?;
        if found + versions.len() == 0 {
            if quiet {
                run.ok(format!("{gone} objects, {ended} unfinished uploads and {old} old versions removed; nothing is left under {}", run.prefix));
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        quiet = found + versions.len() == 0;
    }
    bail!("there is still something LEFT under {}: run `storage-check clean`", run.prefix)
}
