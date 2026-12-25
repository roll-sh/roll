//! Room on a sandbox's disk (docs/code/agents.md, "Usage"): the build outputs, installed packages
//! and downloads on it that its tools make again by themselves, and clearing the ones its owner
//! picks.
//!
//! What's offered is decided here and nowhere else: a request names folders of the last look, and
//! only one that a new look still finds is cleared. A folder is offered when a tool marked it as
//! one it can make again (`CACHEDIR.TAG`), or when it's one of the few known names and git ignores
//! it. Never one git tracks anything in, one with a repository inside, or one that holds a project.
//! One that's in use (a build that's running, something changed in the last minutes) is shown and
//! stays.
//!
//! Everything reads and removes with the agents' own rights ([`crate::user::as_agent`]), and no
//! symlink is followed.

use crate::git;
use agent_proto::{DiskItem, DiskKind, Gauge};
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Something changed in it this recently: it's in use.
const RECENT: Duration = Duration::from_secs(10 * 60);
/// Smaller ones aren't worth a line.
const MIN_BYTES: u64 = 1 << 20;
const MAX_ITEMS: usize = 100;
/// How deep folders are looked for, and how long: a look answers within the relay's 30 s.
const MAX_DEPTH: usize = 12;
const FIND_FOR: Duration = Duration::from_secs(8);
const LOOK_FOR: Duration = Duration::from_secs(22);
/// How long a clear is waited for; it goes on by itself after that.
const CLEAR_FOR: Duration = Duration::from_secs(22);

/// The first line of a cache folder's `CACHEDIR.TAG` (<https://bford.info/cachedir/>): Cargo, uv,
/// Gradle and others write it.
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
/// What a cleared folder is called until it's gone. One left by a restart is offered again.
const CLEARING: &str = ".roll-clearing-";
/// Build output of JavaScript tools, beside a `package.json`.
const JS_BUILDS: &[&str] = &[".next", ".nuxt", ".turbo", ".svelte-kit", ".parcel-cache", ".angular"];
/// Package managers' downloads in the home that have no tag.
const DOWNLOADS: &[&str] = &[
    ".npm/_cacache",
    ".cache/go-build",
    ".cache/pip",
    ".cache/uv",
    ".cache/yarn",
    ".cache/pnpm",
    ".cache/sccache",
    ".cache/ccache",
    ".cache/node-gyp",
    ".bun/install/cache",
];
/// While one of these runs, no download is cleared.
const INSTALLERS: &[&str] = &["cargo", "npm", "npx", "pnpm", "yarn", "bun", "go", "uv", "pip", "pip3", "sccache", "ccache", "make", "ninja"];
/// What runs a JavaScript project from its folder.
const JS_RUNTIMES: &[&str] = &["node", "bun", "deno", "next-server"];

/// Where to look.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    pub home: PathBuf,
    /// The home, and what agents work in: projects, worktrees. None of these is ever offered.
    pub roots: Vec<PathBuf>,
}

/// What a look found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    pub items: Vec<DiskItem>,
    /// Time ran out: there may be more, and the last ones may be larger.
    pub partial: bool,
}

/// What clearing did so far.
#[derive(Debug, Default)]
pub(crate) struct Cleared {
    freed: AtomicU64,
    kept: std::sync::Mutex<Vec<String>>,
}

impl Cleared {
    pub fn freed(&self) -> u64 {
        self.freed.load(Ordering::Relaxed)
    }

    pub fn kept(&self) -> Vec<String> {
        self.kept.lock().unwrap().clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Folder {
    path: PathBuf,
    kind: DiskKind,
    /// Its name alone says so: git has to ignore it.
    by_name: bool,
}

/// Whether a disk is about to be full: under a twentieth of it free, or under 4 GB of a large one.
/// Its server makes one that may still grow larger well before this.
pub(crate) fn nearly_full(disk: Gauge) -> bool {
    disk.total.saturating_sub(disk.used) < (disk.total / 20).min(4 << 30)
}

/// What to clear of `items` (the largest first) for a fifth of `disk` to be free again: build
/// output and downloads nothing uses. Never installed packages: a project doesn't run without them.
pub(crate) fn enough(items: Vec<DiskItem>, disk: Gauge) -> Vec<String> {
    let mut free = disk.total.saturating_sub(disk.used);
    let mut paths = Vec::new();
    for i in items.into_iter().filter(|i| !i.in_use && i.kind != DiskKind::Packages) {
        if free >= disk.total / 5 {
            break;
        }
        free += i.bytes;
        paths.push(i.path);
    }
    paths
}

/// What can be cleared, the largest first.
pub(crate) async fn look(places: Places) -> anyhow::Result<Found> {
    look_within(places, RECENT, MIN_BYTES).await
}

async fn look_within(places: Places, recent: Duration, min: u64) -> anyhow::Result<Found> {
    let started = Instant::now();
    let (folders, mut partial) = find(&places, started + FIND_FOR).await?;
    let running = Arc::new(blocking(|| Ok(Running::now())).await?);
    let mut items = Vec::new();
    for f in folders {
        if started.elapsed() >= LOOK_FOR {
            partial = true;
            break;
        }
        if !may_go(&f).await {
            continue;
        }
        let (at, running) = (f.clone(), running.clone());
        let (size, in_use) = blocking(move || {
            let size = measure(&at.path, started + LOOK_FOR);
            let in_use = size.changed_within(recent) || running.uses(&at);
            Ok((size, in_use))
        })
        .await?;
        partial |= size.partial;
        if size.bytes < min || (size.repository && f.kind != DiskKind::Downloads) {
            continue;
        }
        items.push(DiskItem { path: f.path.to_string_lossy().into_owned(), kind: f.kind, bytes: size.bytes, in_use });
    }
    items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    partial |= items.len() > MAX_ITEMS;
    items.truncate(MAX_ITEMS);
    Ok(Found { items, partial })
}

/// Clears those of `paths` that a new look finds and nothing uses. Answers once they're gone or
/// after [`CLEAR_FOR`], whether it's done; the rest goes on by itself, and `done` is dropped once
/// it ends.
pub(crate) async fn clear<T: Send + 'static>(places: Places, paths: Vec<String>, done: T) -> anyhow::Result<(Arc<Cleared>, bool)> {
    clear_within(places, paths, RECENT, done).await
}

async fn clear_within<T: Send + 'static>(places: Places, paths: Vec<String>, recent: Duration, done: T) -> anyhow::Result<(Arc<Cleared>, bool)> {
    let (found, _) = find(&places, Instant::now() + FIND_FOR).await?;
    let cleared = Arc::new(Cleared::default());
    let so_far = cleared.clone();
    let work = tokio::spawn(async move {
        let _done = done;
        for path in paths {
            let gone = match found.iter().find(|f| f.path.as_os_str() == path.as_str()) {
                Some(f) => clear_one(f, recent, &so_far).await,
                None => false,
            };
            if !gone {
                so_far.kept.lock().unwrap().push(path);
            }
        }
    });
    let finished = tokio::time::timeout(CLEAR_FOR, work).await;
    if let Ok(Err(e)) = &finished {
        anyhow::bail!("clearing stopped: {e}");
    }
    Ok((cleared, finished.is_ok()))
}

async fn clear_one(f: &Folder, recent: Duration, cleared: &Arc<Cleared>) -> bool {
    if !may_go(f).await {
        return false;
    }
    let (f, cleared) = (f.clone(), cleared.clone());
    let gone = blocking(move || {
        let size = measure(&f.path, Instant::now() + Duration::from_secs(600));
        if size.partial || (size.repository && f.kind != DiskKind::Downloads) || size.changed_within(recent) || Running::now().uses(&f) {
            return Ok(false);
        }
        // Out of the way in one step: a build that starts now makes its own, and never finds half
        // of one.
        let name = f.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let away = if name.starts_with(CLEARING) { f.path.clone() } else { f.path.with_file_name(format!("{CLEARING}{:08x}", rand::random::<u32>())) };
        if away != f.path {
            std::fs::rename(&f.path, &away)?;
        }
        std::fs::remove_dir_all(&away)?;
        cleared.freed.fetch_add(size.bytes, Ordering::Relaxed);
        Ok(true)
    })
    .await;
    gone.unwrap_or_else(|e| {
        tracing::warn!("a folder couldn't be cleared: {e}");
        false
    })
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> std::io::Result<T> {
    crate::user::as_agent_blocking(f).await
}

/// Whether git has nothing in it: nothing it tracks, and one that only its name speaks for is
/// ignored. Outside a repository only a tool's own mark counts.
async fn may_go(f: &Folder) -> bool {
    let (Some(parent), Some(name)) = (f.path.parent(), f.path.file_name().map(|n| n.to_string_lossy().into_owned())) else { return false };
    if git::toplevel(parent).await.is_none() {
        // Not a repository, or one git won't read: then its `.git` is there, and it stays. Packages
        // outside a repository can be an installed program's own (npm's, a `uv tool`'s).
        return f.kind != DiskKind::Packages && !f.by_name && !parent.ancestors().any(|a| a.join(".git").exists());
    }
    match git::tracks_any(parent, &name).await {
        Ok(false) => !f.by_name || git::ignores(parent, &name).await.unwrap_or(false),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------
// Finding
// ---------------------------------------------------------------------------------------------

/// The folders under `places` that can be made again, and whether time ran out.
async fn find(places: &Places, until: Instant) -> std::io::Result<(Vec<Folder>, bool)> {
    let places = places.clone();
    blocking(move || Ok(find_now(&places, until))).await
}

fn find_now(places: &Places, until: Instant) -> (Vec<Folder>, bool) {
    let roots: Vec<PathBuf> = places.roots.iter().chain([&places.home]).filter_map(|r| std::fs::canonicalize(r).ok()).collect();
    let home = std::fs::canonicalize(&places.home).unwrap_or_else(|_| places.home.clone());
    let holds_a_root = |p: &Path| roots.iter().any(|r| r.starts_with(p));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = roots.iter().cloned().map(|r| (r, 0)).collect();
    while let Some((dir, depth)) = queue.pop_front() {
        if Instant::now() >= until {
            return (out, true);
        }
        if !seen.insert(dir.clone()) {
            continue;
        }
        if let Some((kind, by_name)) = kind_of(&dir, &home)
            && !holds_a_root(&dir)
        {
            out.push(Folder { path: dir, kind, by_name });
            continue;
        }
        if depth == MAX_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            // A symlink isn't a folder here, wherever it points.
            if e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != ".git" {
                queue.push_back((e.path(), depth + 1));
            }
        }
    }
    (out, false)
}

/// What a folder is, if its tools can make it again, and whether only its name says so.
fn kind_of(dir: &Path, home: &Path) -> Option<(DiskKind, bool)> {
    let name = dir.file_name()?.to_str()?;
    if name.starts_with(CLEARING) {
        return Some((DiskKind::Build, false));
    }
    if let Ok(at) = dir.strip_prefix(home)
        && DOWNLOADS.iter().any(|d| at == Path::new(d))
    {
        return Some((DiskKind::Downloads, false));
    }
    if tagged(dir) {
        let kind = if dir.join("pyvenv.cfg").is_file() {
            DiskKind::Packages
        } else if dir.starts_with(home.join(".cargo")) || dir.starts_with(home.join(".cache")) || dir.starts_with(home.join(".gradle")) {
            DiskKind::Downloads
        } else {
            DiskKind::Build
        };
        return Some((kind, false));
    }
    let js = |kind| dir.parent().is_some_and(|p| p.join("package.json").is_file()).then_some((kind, true));
    match name {
        "node_modules" => js(DiskKind::Packages),
        n if JS_BUILDS.contains(&n) => js(DiskKind::Build),
        _ => None,
    }
}

fn tagged(dir: &Path) -> bool {
    use std::io::Read;
    let tag = dir.join("CACHEDIR.TAG");
    if !std::fs::symlink_metadata(&tag).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut said = [0; TAG.len()];
    std::fs::File::open(tag).and_then(|mut f| f.read_exact(&mut said)).is_ok() && said == TAG
}

// ---------------------------------------------------------------------------------------------
// Measuring
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Size {
    bytes: u64,
    changed: Option<SystemTime>,
    /// There's a git repository in it.
    repository: bool,
    partial: bool,
}

impl Size {
    fn changed_within(&self, recent: Duration) -> bool {
        // A clock that went back says nothing about when: it counts as now.
        self.changed.is_some_and(|c| c.elapsed().map_or(true, |ago| ago < recent))
    }
}

fn measure(dir: &Path, until: Instant) -> Size {
    let mut size = Size::default();
    let Ok(top) = std::fs::symlink_metadata(dir) else { return size };
    let mut linked = HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    size.changed = top.modified().ok();
    while let Some(d) = stack.pop() {
        if Instant::now() >= until {
            size.partial = true;
            break;
        }
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            size.repository |= e.file_name() == ".git";
            let Ok(m) = e.metadata() else { continue };
            size.changed = size.changed.max(m.modified().ok());
            // Another disk mounted in it isn't this disk's room.
            if m.is_dir() && m.dev() == top.dev() {
                stack.push(e.path());
            } else if m.is_file() && (m.nlink() < 2 || linked.insert(m.ino())) {
                size.bytes = size.bytes.saturating_add(m.blocks().saturating_mul(512));
            }
        }
    }
    size
}

// ---------------------------------------------------------------------------------------------
// In use
// ---------------------------------------------------------------------------------------------

/// What runs on the machine, as far as the agents' user may see it.
#[derive(Debug, Default)]
struct Running {
    /// Files and folders processes have open, run from or are in.
    open: Vec<PathBuf>,
    /// Their command lines: a compiler's names where it writes.
    commands: Vec<String>,
    names: HashSet<String>,
    /// Where JavaScript runs.
    js: Vec<PathBuf>,
}

impl Running {
    fn now() -> Running {
        let mut r = Running::default();
        let Ok(processes) = std::fs::read_dir("/proc") else { return r };
        for p in processes.flatten() {
            let pid = p.file_name().to_string_lossy().parse::<u32>().ok();
            if pid.is_none_or(|p| p == std::process::id()) {
                continue;
            }
            let p = p.path();
            let name = std::fs::read_to_string(p.join("comm")).unwrap_or_default();
            let name = name.split_whitespace().next().unwrap_or_default().to_string();
            let cwd = std::fs::read_link(p.join("cwd")).ok();
            if JS_RUNTIMES.contains(&name.as_str()) {
                r.js.extend(cwd.clone());
            }
            r.names.insert(name);
            r.open.extend(cwd);
            r.open.extend(std::fs::read_link(p.join("exe")).ok());
            if let Ok(fds) = std::fs::read_dir(p.join("fd")) {
                r.open.extend(fds.flatten().filter_map(|fd| std::fs::read_link(fd.path()).ok()));
            }
            if let Ok(line) = std::fs::read(p.join("cmdline")) {
                r.commands.push(String::from_utf8_lossy(&line).replace('\0', " "));
            }
        }
        r
    }

    fn uses(&self, f: &Folder) -> bool {
        let inside = format!("{}/", f.path.display());
        self.open.iter().any(|p| p.starts_with(&f.path))
            || self.commands.iter().any(|c| c.contains(&inside))
            || (f.kind == DiskKind::Downloads && INSTALLERS.iter().any(|i| self.names.contains(*i)))
            || (f.by_name && f.path.parent().is_some_and(|parent| self.js.iter().any(|cwd| cwd.starts_with(parent))))
            || cargo_holds(&f.path)
    }
}

/// Whether a running Cargo holds the target folder: it keeps `<profile>/.cargo-lock` (or
/// `<target>/<profile>/…`) locked for as long as it builds.
fn cargo_holds(dir: &Path) -> bool {
    let folders = |d: &Path| -> Vec<PathBuf> { std::fs::read_dir(d).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect() };
    let mut profiles = folders(dir);
    profiles.extend(profiles.clone().iter().flat_map(|p| folders(p)).filter(|p| p.join(".cargo-lock").exists()));
    profiles.iter().any(|p| {
        [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"].iter().any(|lock| {
            let lock = p.join(lock);
            std::fs::symlink_metadata(&lock).is_ok_and(|m| m.is_file())
                && std::fs::File::open(&lock).is_ok_and(|f| matches!(f.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const TAGGED: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# made by a test\n";

    fn write(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7; bytes]).unwrap();
    }

    fn sh(dir: &Path, args: &[&str]) {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A home with a repository in it: `work/app`.
    struct Home {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
    }

    impl Home {
        fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let home = std::fs::canonicalize(dir.path()).unwrap();
            let repo = home.join("work/app");
            std::fs::create_dir_all(&repo).unwrap();
            sh(&repo, &["init", "-q"]);
            std::fs::write(repo.join(".gitignore"), "target\nnode_modules\n.next\n").unwrap();
            std::fs::write(repo.join("package.json"), "{}").unwrap();
            Home { _dir: dir, home, repo }
        }

        fn tagged(&self, at: &str) -> PathBuf {
            let dir = self.home.join(at);
            write(&dir.join("debug/app"), 2 << 20);
            std::fs::write(dir.join("CACHEDIR.TAG"), TAGGED).unwrap();
            dir
        }

        fn places(&self) -> Places {
            Places { home: self.home.clone(), roots: vec![self.repo.clone()] }
        }

        /// What's offered, as paths under the home, with whether each is in use.
        async fn look(&self, recent: Duration) -> Vec<(String, DiskKind, bool)> {
            let found = look_within(self.places(), recent, MIN_BYTES).await.unwrap();
            assert!(!found.partial);
            let mut out: Vec<_> = found
                .items
                .into_iter()
                .map(|i| (Path::new(&i.path).strip_prefix(&self.home).unwrap().display().to_string(), i.kind, i.in_use))
                .collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        }

        async fn clear(&self, paths: &[&Path]) -> (u64, Vec<String>) {
            let paths = paths.iter().map(|p| p.display().to_string()).collect();
            let (c, done) = clear_within(self.places(), paths, Duration::ZERO, ()).await.unwrap();
            assert!(done);
            (c.freed(), c.kept())
        }
    }

    #[tokio::test]
    async fn only_what_tools_make_again_is_offered_and_cleared() {
        let h = Home::new();
        let target = h.tagged("work/app/target");
        write(&h.repo.join("node_modules/a/index.js"), 2 << 20);
        write(&h.home.join(".npm/_cacache/x"), 2 << 20);
        // None of these: an installed program's own packages, a tag that isn't one, output git doesn't
        // ignore or tracks, a repository in it, a project in it, and a link to elsewhere.
        write(&h.home.join(".nvm/lib/node_modules/npm/node_modules/a/index.js"), 2 << 20);
        std::fs::write(h.home.join(".nvm/lib/node_modules/npm/package.json"), "{}").unwrap();
        let tool = h.tagged("tools/ruff");
        std::fs::write(tool.join("pyvenv.cfg"), "").unwrap();
        write(&h.home.join("notes/big"), 2 << 20);
        std::fs::write(h.home.join("notes/CACHEDIR.TAG"), "mine").unwrap();
        write(&h.repo.join(".turbo/x"), 2 << 20);
        let tracked = h.tagged("work/app/tracked");
        sh(&h.repo, &["add", "-f", "tracked/debug/app"]);
        let nested = h.tagged("work/nested");
        std::fs::create_dir_all(nested.join("src/.git")).unwrap();
        std::fs::write(h.home.join("work/CACHEDIR.TAG"), TAGGED).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        write(&elsewhere.path().join("debug/app"), 2 << 20);
        std::fs::write(elsewhere.path().join("CACHEDIR.TAG"), TAGGED).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), h.home.join("link")).unwrap();

        let offered = h.look(Duration::ZERO).await;
        let names: Vec<_> = offered.iter().map(|(p, k, _)| (p.as_str(), *k)).collect();
        assert_eq!(
            names,
            [(".npm/_cacache", DiskKind::Downloads), ("work/app/node_modules", DiskKind::Packages), ("work/app/target", DiskKind::Build)]
        );

        // Clearing takes only what a look finds, whatever is asked for.
        let link = h.home.join("link");
        let (freed, kept) = h.clear(&[&target, &tracked, &nested, &h.repo, &link, Path::new("/etc")]).await;
        assert!(freed >= 2 << 20, "{freed}");
        assert_eq!(kept.len(), 5, "{kept:?}");
        assert!(!target.exists() && tracked.exists() && nested.exists() && h.repo.join(".gitignore").exists());
        assert!(elsewhere.path().join("debug/app").exists());
        assert!(std::fs::read_dir(&h.repo).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(CLEARING)));
    }

    /// A sandbox whose disk can't grow any more clears what it needs by itself, and only that.
    #[test]
    fn a_nearly_full_disk_loses_builds_nothing_uses_until_a_fifth_is_free() {
        const GB: u64 = 1 << 30;
        let disk = |used: u64, total: u64| Gauge { used: used * GB, total: total * GB };
        assert!(nearly_full(disk(39, 40)) && nearly_full(disk(97, 100)) && !nearly_full(disk(37, 40)) && !nearly_full(disk(95, 100)));
        let item = |path: &str, kind, gb: u64, in_use| DiskItem { path: path.into(), kind, bytes: gb * GB, in_use };
        let items = || {
            vec![
                item("/a/target", DiskKind::Build, 12, true),
                item("/a/node_modules", DiskKind::Packages, 9, false),
                item("/b/target", DiskKind::Build, 5, false),
                item("/h/.npm", DiskKind::Downloads, 3, false),
                item("/c/.next", DiskKind::Build, 1, false),
            ]
        };
        assert_eq!(enough(items(), disk(39, 40)), ["/b/target", "/h/.npm"]);
        assert_eq!(enough(items(), disk(99, 100)), ["/b/target", "/h/.npm", "/c/.next"]);
        assert!(enough(items(), disk(10, 40)).is_empty());
    }

    #[tokio::test]
    async fn a_build_that_runs_or_just_ran_stays() {
        let h = Home::new();
        let target = h.tagged("work/app/target");
        // Written just now.
        assert_eq!(h.look(RECENT).await, [("work/app/target".to_string(), DiskKind::Build, true)]);
        assert_eq!(h.look(Duration::ZERO).await, [("work/app/target".to_string(), DiskKind::Build, false)]);
        // Cargo builds in it.
        std::fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        let lock = std::fs::File::open(target.join("debug/.cargo-lock")).unwrap();
        lock.lock().unwrap();
        assert!(h.look(Duration::ZERO).await[0].2);
        assert_eq!(h.clear(&[&target]).await, (0, vec![target.display().to_string()]));
        assert!(target.exists());
        lock.unlock().unwrap();
        drop(lock);
        assert!(!h.look(Duration::ZERO).await[0].2);
    }

    /// Only where `/proc` says what runs.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn what_a_process_is_in_stays() {
        let h = Home::new();
        let target = h.tagged("work/app/target");
        let mut child = Command::new("sleep").arg("60").current_dir(target.join("debug")).spawn().unwrap();
        assert!(h.look(Duration::ZERO).await[0].2);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!h.look(Duration::ZERO).await[0].2);
    }
}
