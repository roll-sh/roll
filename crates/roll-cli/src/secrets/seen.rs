//! Read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the newest beacon `seq`
//! roll's answers carried (`X-Roll-Seq`), per API and project, sent back on that project's later
//! requests to roll secrets as `X-Roll-Min-Seq`, so a read region never answers older than what
//! this machine wrote or read last. Kept in this process and in `~/.config/roll/seq.json` for
//! [`KEEP_MS`], so `roll secrets set` then `roll run` reads the value just set in any region. A
//! write outside roll secrets that its reads rest on (a token made, a member added, a service's
//! variables) carries one too, kept outside any project: `roll token create` then `roll run` with
//! that token reads with it in any region.
//! Best effort: a file that can't be read or written only loses the guarantee, never a command.

use std::collections::HashMap;
use std::sync::Mutex;

/// How long a `seq` is kept: past a minute, any region that answers from its replica has it
/// (`roll_region::MAX_STALE`), so it would never hold a read up.
const KEEP_MS: i64 = 120_000;
/// Entries kept at most (the oldest go first).
const KEEP_MAX: usize = 256;
/// The file is read up to this many bytes.
const FILE_MAX: u64 = 64 << 10;

/// `<api> <project>` (the project empty for a login and other routes outside one) → (`seq`, seen at).
type Seen = HashMap<String, (u64, i64)>;

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn path() -> Option<std::path::PathBuf> {
    Some(crate::sys::config_base().ok()?.join("roll").join("seq.json"))
}

fn load() -> Seen {
    use std::io::Read;
    let mut text = String::new();
    let read = path().and_then(|p| std::fs::File::open(p).ok()).and_then(|f| f.take(FILE_MAX).read_to_string(&mut text).ok());
    let all: Seen = read.and_then(|_| serde_json::from_str(&text).ok()).unwrap_or_default();
    let now = now_ms();
    all.into_iter().filter(|(_, (_, at))| now - at < KEEP_MS).collect()
}

fn save(all: &Seen) {
    use std::io::Write;
    let Some(path) = path() else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".seq.json.{}.{}", std::process::id(), now_ms()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let wrote = o.open(&tmp).and_then(|mut f| f.write_all(serde_json::to_string(all).unwrap_or_default().as_bytes()));
    if wrote.is_err() || std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The key for a request to `path` (with its query) on `base`: its roll secrets project's, or
/// outside any (a login's, and every other product's: the home stamps only the writes a read
/// region's reads rest on).
fn key(base: &str, path: &str) -> String {
    let rest = path.strip_prefix("/v1/secrets").unwrap_or_default();
    let project = rest.strip_prefix("/projects/").map_or("", |p| p.split(['/', '?']).next().unwrap_or_default());
    format!("{base} {project}")
}

/// The `X-Roll-Min-Seq` to send with a request to `path`: the newest `seq` seen for its project,
/// or outside any (a login's, a token's made). Only to roll secrets: a read region sends every
/// other product's request home, which is always current.
pub fn min_seq(base: &str, path: &str) -> Option<String> {
    path.strip_prefix("/v1/secrets").filter(|r| r.is_empty() || r.starts_with(['/', '?']))?;
    let k = key(base, path);
    let outside = format!("{base} ");
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let all = seen.get_or_insert_with(load);
    let now = now_ms();
    [&k, &outside].iter().filter_map(|k| all.get(*k)).filter(|(_, at)| now - at < KEEP_MS).map(|(s, _)| *s).max().map(|s| s.to_string())
}

/// How far behind the kept `seq` the home's answer may be (a minute of beats; a home node's answer
/// may trail another's by a beat or two): further back, its beacon went back.
const SEQ_BACK: u64 = 60;

/// An answer to a request to `path` carried these headers: keep its `X-Roll-Seq` when it's newer.
/// The home's answer (no `X-Roll-Region`) much further back replaces it, and this API's other kept
/// ones past it: the home's beacon (one for the deployment) went back (a restore, a reset), and the
/// kept ones would hold every read up, then send it home.
pub fn saw(base: &str, path: &str, headers: &reqwest::header::HeaderMap) {
    let Some(seq) = headers.get("x-roll-seq").and_then(|v| v.to_str().ok()).filter(|v| (1..=20).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit())).and_then(|v| v.parse::<u64>().ok()) else { return };
    let k = key(base, path);
    let back = |kept: u64| !headers.contains_key("x-roll-region") && seq.saturating_add(SEQ_BACK) < kept;
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let all = seen.get_or_insert_with(load);
    if all.get(&k).is_some_and(|(s, _)| *s >= seq && !back(*s)) {
        return;
    }
    // Another process may have kept newer ones since this one read the file.
    for (k, v) in load() {
        if all.get(&k).is_none_or(|(s, _)| *s < v.0) {
            all.insert(k, v);
        }
    }
    if all.get(&k).is_some_and(|(s, _)| back(*s)) {
        let api = format!("{base} ");
        for (other, kept) in all.iter_mut().filter(|(o, _)| o.starts_with(&api)) {
            if seq.saturating_add(SEQ_BACK) < kept.0 && *other != k {
                *kept = (seq, now_ms());
            }
        }
    }
    if all.get(&k).is_none_or(|(s, _)| *s < seq || back(*s)) {
        all.insert(k, (seq, now_ms()));
    }
    while all.len() > KEEP_MAX {
        let Some(oldest) = all.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone()) else { break };
        all.remove(&oldest);
    }
    save(all);
}
