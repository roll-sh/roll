//! `roll-fetch`: runs beside customer code in an isolated task (docs/cloud/README.md, "Isolated
//! work"), from roll's own small image, with no AWS credentials of its own.
//!
//! - `fetch --url <get> --tree <dir> --env <file> [--chown <uid>] [--cache <dir> --cache-mark
//!   <file>]`: download the run's bundle through its presigned URL and unpack it (`roll_fetch::unpack_run`) into `tree` (made if
//!   missing, and empty), the env to `env` (given to `uid` with its directory, when asked). A
//!   bundle that names a kept build's files instead of carrying a tree has them downloaded and
//!   unpacked there (`roll_fetch::unpack_files`, at most what the bundle says). With `--cache`,
//!   that folder is the build's package cache: opened to whoever the build runs as, filled from
//!   the repo's last one when the bundle names it, and its size noted in `--cache-mark`
//!   (`roll_fetch::cache::restore`; a cache that can't be restored is an empty one). The
//!   customer's container starts only once this exits 0; rolld deletes the run's object.
//!   With `--watch <file> --used <dir>` (a watched check, docs/code/proofs.md), roll's watcher is
//!   written to `file` and `dir` is opened to whoever the check runs as, for its report.
//! - `pack --listen <port> --token <token> --tree <dir> --stage <file> --max-bytes <n> --deadline
//!   <seconds> [--cache <dir> --cache-stage <file> --cache-mark <file> --cache-max-bytes <n>]`: a
//!   build's guard. It waits on the port nodes reach a task on for rolld to say
//!   where the build's files go (`roll_fetch::handoff`: a presigned URL with the task's token,
//!   sent once the build's process has ended), packs `tree` (`roll_fetch::pack_files`, at most
//!   `n` bytes) into `stage`, uploads it there in one PUT and answers. With `--cache` (a build of
//!   the repo's own code), rolld may then ask for the package cache the same way
//!   (`roll_fetch::cache::save`). It exits then, or at the deadline, ending the task either way.
//!
//! A flag a command doesn't know is an error, never skipped: a task asked for something this
//! build can't do fails where it's seen, instead of running without it.
//! - `deadline <seconds>`: exit after that long. It's an essential container of a check's task,
//!   so a check whose node went away still ends.
//! - `proxy --listen <port> --to <port> --idle <seconds>`: the fixed port fleet nodes reach a
//!   preview on, forwarded to the app's port; it exits (ending the task) once no byte has gone
//!   either way for `idle`, so a preview whose owner went away still stops.

use anyhow::{Context, bail};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn flags(args: &[String], known: &[&str]) -> anyhow::Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    let mut it = args.iter();
    while let Some(k) = it.next() {
        let k = k.strip_prefix("--").with_context(|| format!("unexpected argument {k:?}"))?;
        if !known.contains(&k) {
            bail!("--{k} isn't a flag this roll-fetch knows");
        }
        out.insert(k.to_string(), it.next().with_context(|| format!("--{k} needs a value"))?.clone());
    }
    Ok(out)
}

fn need<'a>(f: &'a HashMap<String, String>, k: &str) -> anyhow::Result<&'a str> {
    f.get(k).map(String::as_str).with_context(|| format!("--{k} is required"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("fetch") => fetch(&args[1..]).await,
        Some("deadline") => deadline(&args[1..]).await,
        Some("proxy") => proxy(&args[1..]).await,
        Some("pack") => pack(&args[1..]).await,
        _ => Err(anyhow::anyhow!("usage: roll-fetch fetch|deadline|proxy|pack …")),
    };
    if let Err(e) = r {
        eprintln!("roll-fetch: {e:#}");
        std::process::exit(1);
    }
}

async fn fetch(args: &[String]) -> anyhow::Result<()> {
    let f = flags(args, &["url", "tree", "env", "chown", "cache", "cache-mark", "watch", "used"])?;
    let (url, tree, env) = (need(&f, "url")?, PathBuf::from(need(&f, "tree")?), PathBuf::from(need(&f, "env")?));
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    std::fs::create_dir_all(&tree).with_context(|| format!("making {}", tree.display()))?;
    let staging = env.with_extension("bundle");
    roll_fetch::download(&client, url, &staging, roll_fetch::Limits::default().max_bytes).await.context("downloading the bundle")?;
    let file = std::fs::File::open(&staging)?;
    let run = roll_fetch::unpack_run(std::io::BufReader::new(file), &tree, &env, roll_fetch::Limits::default())?;
    std::fs::remove_file(&staging)?;
    let mut n = run.tree;
    // A kept build's files: the tree, in place of one the run's bundle would carry.
    if let Some(build) = run.build {
        roll_fetch::download(&client, &build.url, &staging, roll_fetch::MAX_PUT).await.context("downloading the build's files")?;
        let file = std::fs::File::open(&staging)?;
        n = roll_fetch::unpack_files(std::io::BufReader::new(file), &tree, roll_fetch::files_limits(build.max_bytes)).context("the build's files")?;
        std::fs::remove_file(&staging)?;
    }
    // The build's package cache: what the repo's last green build left, when there's one.
    match (f.get("cache"), run.cache) {
        (Some(dir), from) => {
            let had = roll_fetch::cache::restore(&client, from.as_ref(), &PathBuf::from(dir), &staging, &PathBuf::from(need(&f, "cache-mark")?)).await?;
            eprintln!("roll-fetch: the cache starts with {had} bytes");
        }
        (None, Some(_)) => bail!("the bundle names a cache and no --cache says where it goes"),
        (None, None) => {}
    }
    if let Some(file) = f.get("watch") {
        use std::os::unix::fs::PermissionsExt;
        let used = need(&f, "used")?;
        std::fs::set_permissions(used, std::fs::Permissions::from_mode(0o1777)).with_context(|| format!("opening {used} to the check"))?;
        match ci_watch::watcher() {
            Some(w) => {
                std::fs::write(file, w).with_context(|| format!("writing {file}"))?;
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))?;
            }
            // The check runs without it, and its pass stands for nothing.
            None => eprintln!("roll-fetch: this build has no watcher"),
        }
    }
    if let Some(uid) = f.get("chown") {
        let uid: u32 = uid.parse().context("--chown is a uid")?;
        if let Some(dir) = env.parent() {
            std::os::unix::fs::chown(dir, Some(uid), None)?;
        }
        std::os::unix::fs::chown(&env, Some(uid), None)?;
    }
    eprintln!("roll-fetch: {} files, {} bytes", n.files, n.bytes);
    Ok(())
}

/// A build's guard: wait for rolld to say where the build's files go, pack them and upload them.
async fn pack(args: &[String]) -> anyhow::Result<()> {
    let f = flags(args, &["listen", "token", "tree", "stage", "max-bytes", "deadline", "cache", "cache-stage", "cache-mark", "cache-max-bytes"])?;
    let listen: u16 = need(&f, "listen")?.parse()?;
    let token = need(&f, "token")?;
    if token.len() < 32 {
        bail!("--token is too short to tell rolld by");
    }
    let (tree, stage) = (PathBuf::from(need(&f, "tree")?), PathBuf::from(need(&f, "stage")?));
    let limits = roll_fetch::files_limits(need(&f, "max-bytes")?.parse().context("--max-bytes is a number of bytes")?);
    let by = tokio::time::Instant::now() + Duration::from_secs(need(&f, "deadline")?.parse()?);
    // Only a guard told of a cache ever saves one.
    let cache = match f.get("cache") {
        Some(dir) => Some(roll_fetch::cache::Dir {
            dir: PathBuf::from(dir),
            stage: PathBuf::from(need(&f, "cache-stage")?),
            mark: PathBuf::from(need(&f, "cache-mark")?),
            max_bytes: need(&f, "cache-max-bytes")?.parse().context("--cache-max-bytes is a number of bytes")?,
        }),
        None => None,
    };
    let l = tokio::net::TcpListener::bind(("0.0.0.0", listen)).await?;
    let bytes = roll_fetch::handoff::serve(&l, token, &tree, &stage, limits, cache.as_ref(), by).await?;
    eprintln!("roll-fetch: kept the build's files, {bytes} bytes");
    Ok(())
}

async fn deadline(args: &[String]) -> anyhow::Result<()> {
    let secs: u64 = args.first().context("deadline <seconds>")?.parse().context("seconds")?;
    tokio::time::sleep(Duration::from_secs(secs)).await;
    eprintln!("roll-fetch: the run's deadline passed");
    Ok(())
}

async fn proxy(args: &[String]) -> anyhow::Result<()> {
    let f = flags(args, &["listen", "to", "idle"])?;
    let listen: u16 = need(&f, "listen")?.parse()?;
    let to: u16 = need(&f, "to")?.parse()?;
    let idle = Duration::from_secs(need(&f, "idle")?.parse()?);
    let l = tokio::net::TcpListener::bind(("0.0.0.0", listen)).await?;
    let start = Instant::now();
    let last = Arc::new(AtomicU64::new(0));
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            c = l.accept() => {
                let Ok((client, _)) = c else { continue };
                let last = last.clone();
                tokio::spawn(async move {
                    let Ok(upstream) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await else { return };
                    pipe(client, upstream, start, last).await;
                });
            }
            _ = tick.tick() => {
                let quiet = start.elapsed().saturating_sub(Duration::from_millis(last.load(Ordering::Relaxed)));
                if quiet > idle {
                    eprintln!("roll-fetch: nothing for {}s; stopping the preview", idle.as_secs());
                    return Ok(());
                }
            }
        }
    }
}

/// Copy both ways, noting when bytes last moved.
async fn pipe(a: tokio::net::TcpStream, b: tokio::net::TcpStream, start: Instant, last: Arc<AtomicU64>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (ar, aw) = a.into_split();
    let (br, bw) = b.into_split();
    let one = |mut r: tokio::net::tcp::OwnedReadHalf, mut w: tokio::net::tcp::OwnedWriteHalf, last: Arc<AtomicU64>| async move {
        let mut buf = vec![0u8; 16 << 10];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    last.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
                    if w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = w.shutdown().await;
    };
    tokio::join!(one(ar, bw, last.clone()), one(br, aw, last));
}
