//! Bringing a runner's slot to a changeset by what changed (docs/code/ci.md, "What is kept
//! between jobs"). Whatever the backend, the rules are the same:
//!
//! - Tracked files end up exactly as the changeset has them.
//! - What the repo's own `.gitignore` files cover (build outputs, `node_modules`, `target`)
//!   stays, so builds are incremental.
//! - Every other untracked file goes.
//!
//! After a job the backend scans its slot for what changed since the slot was synced (by
//! ctime, which no job can set back), listing the whole of each directory that changed so a
//! deleted file shows up as missing. The next sync then writes what the store says changed
//! between the slot's changeset and the wanted one, plus what the job touched, and removes
//! strays. Anything odd in a scan (a name it can't read, more output than it should) is a doubt,
//! and a doubt means a fresh copy. Ignore patterns are matched with roll's glob table
//! (`code_control::review::pattern`), never a recursive `**`.

use super::{SyncKind, Synced};
use code_control::Tree;
use code_control::review::pattern::Pattern;
use code_store::{ChangesetId, EntryKind, Mode, Oid};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use tokio::io::{AsyncWrite, AsyncWriteExt};

/// What a scan says an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

impl Kind {
    /// From `stat -c %F`.
    fn parse(word: &str) -> Kind {
        match word {
            "regular file" | "regular empty file" => Kind::File,
            "directory" => Kind::Dir,
            "symbolic link" => Kind::Symlink,
            _ => Kind::Other,
        }
    }

    fn of_mode(m: Option<Mode>) -> Kind {
        match m {
            None | Some(Mode::Gitlink) => Kind::Dir,
            Some(Mode::Symlink) => Kind::Symlink,
            Some(_) => Kind::File,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanEntry {
    /// Changed since the slot's last sync (or the scan had nothing to compare with).
    pub changed: bool,
    pub kind: Kind,
    /// Relative to the slot; `""` is the slot itself.
    pub path: String,
}

/// A slot as a scan found it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// The changeset its last sync wrote: `None` when unknown (its entries are then all
    /// `changed`).
    pub cs: Option<ChangesetId>,
    /// Its last job's exit code and the runner's out-of-memory kills before and after it.
    pub status: Option<(i32, Option<u64>, Option<u64>)>,
    /// The slot's directory doesn't exist.
    pub missing: bool,
    pub entries: Vec<ScanEntry>,
}

/// The most a scan may print: past it the slot is copied fresh.
pub const SCAN_MAX: usize = 64 << 20;

/// A scan's output, or `None` when anything in it is in doubt.
pub fn parse_scan(out: &str) -> Option<Scan> {
    let mut scan = Scan::default();
    let mut ended = false;
    for line in out.split('\n') {
        if ended {
            if line.is_empty() {
                continue;
            }
            return None;
        }
        if let Some(rest) = line.strip_prefix("status") {
            let f: Vec<&str> = rest.split_whitespace().collect();
            scan.status = f.first().and_then(|c| c.parse().ok()).map(|c| (c, f.get(1).and_then(|n| n.parse().ok()), f.get(2).and_then(|n| n.parse().ok())));
        } else if let Some(rest) = line.strip_prefix("cs") {
            let rest = rest.trim();
            scan.cs = if rest.is_empty() { None } else { Some(rest.parse().ok()?) };
        } else if line == "noslot" {
            scan.missing = true;
        } else if line == "end" {
            ended = true;
        } else if let Some(rest) = line.strip_prefix("C|").map(|r| (true, r)).or_else(|| line.strip_prefix("E|").map(|r| (false, r))) {
            let (changed, rest) = rest;
            let (word, path) = rest.split_once('|')?;
            let path = clean(path)?;
            scan.entries.push(ScanEntry { changed, kind: Kind::parse(word), path });
        } else if !line.is_empty() {
            return None;
        }
    }
    ended.then_some(scan)
}

/// `./a/b` as `a/b` (`.` as `""`), refusing anything that isn't a plain relative path.
fn clean(p: &str) -> Option<String> {
    if p == "." {
        return Some(String::new());
    }
    let p = p.strip_prefix("./")?;
    let ok = !p.is_empty() && p.split('/').all(|c| !c.is_empty() && c != "." && c != "..") && !p.contains('\0');
    ok.then(|| p.to_string())
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

fn name(p: &str) -> &str {
    p.rsplit_once('/').map_or(p, |(_, n)| n)
}

fn under(p: &str, dir: &str) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

/// Directories a find doesn't descend into: untracked ones the repo ignores (their contents
/// stay whatever happens in them). `names` prune at any depth, `paths` one directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prunes {
    pub names: BTreeSet<String>,
    pub paths: BTreeSet<String>,
}

/// More would make every find slow to start; the rest are just scanned.
const PRUNES_MAX: usize = 200;

impl Prunes {
    fn covers(&self, p: &str) -> bool {
        self.paths.iter().any(|d| p == d || under(p, d)) || p.split('/').any(|c| self.names.contains(c))
    }

    /// Forget whatever would hide `p`, a tracked path: its changes must be seen.
    fn uncover(&mut self, p: &str) {
        self.paths.retain(|d| !(p == d || under(p, d)));
        self.names.retain(|n| !p.split('/').any(|c| c == n));
    }

    /// `find` arguments that skip these directories (`\( … \) -prune -o`), or none.
    pub fn find_args(&self) -> Vec<String> {
        let mut terms: Vec<Vec<String>> = Vec::new();
        for n in self.names.iter().take(PRUNES_MAX) {
            terms.push(vec!["-type".into(), "d".into(), "-name".into(), glob_escape(n)]);
        }
        for p in self.paths.iter().take(PRUNES_MAX) {
            terms.push(vec!["-path".into(), format!("./{}", glob_escape(p))]);
        }
        if terms.is_empty() {
            return Vec::new();
        }
        let mut a = vec!["(".to_string()];
        for (i, t) in terms.into_iter().enumerate() {
            if i > 0 {
                a.push("-o".into());
            }
            a.push("(".into());
            a.extend(t);
            a.push(")".into());
        }
        a.extend([")".into(), "-prune".into(), "-o".into()]);
        a
    }
}

fn glob_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// The plain directory names a root `.gitignore` ignores at any depth (`target`, `node_modules/`)
/// and the plain root paths (`/dist`), as prunes: none when the file re-includes anything (a
/// `!` could undo a prune).
fn prunes_from(gitignore: &str) -> Prunes {
    let mut p = Prunes::default();
    let lines: Vec<&str> = gitignore.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    if lines.iter().any(|l| l.starts_with('!')) {
        return p;
    }
    let plain = |s: &str| !s.is_empty() && s != "." && s != ".." && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    for l in lines {
        let body = l.trim_end_matches('/');
        match body.strip_prefix('/') {
            Some(root) if plain(root) => {
                p.paths.insert(root.to_string());
            }
            None if plain(body) => {
                p.names.insert(body.to_string());
            }
            _ => {}
        }
    }
    p
}

struct Rule {
    pat: Pattern,
    negate: bool,
}

/// The most of a `.gitignore` read, and the most rules taken from one.
const GITIGNORE_MAX: usize = 64 << 10;
const RULES_MAX: usize = 2000;

fn rules(text: &str) -> Vec<Rule> {
    let mut out = Vec::new();
    for line in text.lines().take(RULES_MAX * 4) {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (negate, body) = match line.strip_prefix('!') {
            Some(b) => (true, b),
            None => (false, line),
        };
        let body = body.strip_prefix('\\').filter(|b| b.starts_with('#') || b.starts_with('!')).unwrap_or(body);
        if let Some(pat) = Pattern::new(body) {
            out.push(Rule { pat, negate });
        }
        if out.len() >= RULES_MAX {
            break;
        }
    }
    out
}

/// gitignore's answer for untracked paths of one changeset: its `.gitignore` files, read from the
/// store as they're needed (one per directory on the way down).
struct Ignores<'a> {
    tree: &'a Tree<'a>,
    files: HashMap<String, Vec<Rule>>,
}

impl<'a> Ignores<'a> {
    fn new(tree: &'a Tree<'a>) -> Ignores<'a> {
        Ignores { tree, files: HashMap::new() }
    }

    async fn load(&mut self, dir: &str) -> anyhow::Result<()> {
        if self.files.contains_key(dir) {
            return Ok(());
        }
        let path = if dir.is_empty() { ".gitignore".to_string() } else { format!("{dir}/.gitignore") };
        let store = &self.tree.code.store;
        let text = match store.entry(self.tree.repo, &self.tree.cs, &path)?.and_then(|e| e.file_mode()) {
            Some(Mode::Regular | Mode::Executable) => {
                let data = self.tree.read(&path).await?.unwrap_or_default();
                String::from_utf8_lossy(&data[..data.len().min(GITIGNORE_MAX)]).into_owned()
            }
            _ => String::new(),
        };
        self.files.insert(dir.to_string(), rules(&text));
        Ok(())
    }

    /// The last rule naming `p` itself, from the root's file down to its own directory's.
    async fn decide(&mut self, p: &str, is_dir: bool) -> anyhow::Result<Option<bool>> {
        let mut dirs = vec![String::new()];
        let mut at = String::new();
        let parts: Vec<&str> = p.split('/').collect();
        for c in &parts[..parts.len() - 1] {
            at = if at.is_empty() { c.to_string() } else { format!("{at}/{c}") };
            dirs.push(at.clone());
        }
        let mut verdict = None;
        for d in dirs {
            self.load(&d).await?;
            let rel = if d.is_empty() { p } else { &p[d.len() + 1..] };
            for r in &self.files[&d] {
                if r.pat.matches_entry(rel, is_dir) {
                    verdict = Some(!r.negate);
                }
            }
        }
        Ok(verdict)
    }

    /// Whether untracked `p` is ignored: one of the directories above it is (nothing inside an
    /// ignored directory can be re-included), or it is.
    async fn ignored(&mut self, p: &str, is_dir: bool) -> anyhow::Result<bool> {
        let parts: Vec<&str> = p.split('/').collect();
        for n in 1..parts.len() {
            if self.decide(&parts[..n].join("/"), true).await? == Some(true) {
                return Ok(true);
            }
        }
        Ok(self.decide(p, is_dir).await? == Some(true))
    }
}

/// What a sync does: removals first (each path's directories checked to be real ones), then
/// the writes.
#[derive(Debug, Default)]
pub struct Plan {
    pub kind: SyncKind,
    /// Removed first, whole.
    pub remove: Vec<String>,
    /// Directories that must be real directories (never a symlink) or absent before anything
    /// is removed or written under them.
    pub check: Vec<String>,
    pub write: Writes,
    /// What the slot's scans skip from now on.
    pub prunes: Prunes,
}

#[derive(Debug, Default)]
pub enum Writes {
    #[default]
    Nothing,
    /// These paths from the store.
    Paths(BTreeMap<String, (Mode, Oid)>),
    /// The whole tree, from a work tree.
    Tree,
}

impl Plan {
    pub fn synced(&self, tree_files: u64) -> Synced {
        let written = match &self.write {
            Writes::Nothing => 0,
            Writes::Paths(p) => p.len() as u64,
            Writes::Tree => tree_files,
        };
        Synced { kind: self.kind, files: written + self.remove.len() as u64 }
    }

    pub fn is_empty(&self) -> bool {
        self.remove.is_empty() && matches!(self.write, Writes::Nothing)
    }

    /// The directories above what's removed and written, except those removed (they needn't
    /// be directories now).
    fn set_checks(&mut self, extra: impl IntoIterator<Item = String>) {
        let mut dirs: BTreeSet<String> = extra.into_iter().collect();
        let mut add = |p: &str| {
            let mut d = parent(p);
            while !d.is_empty() && dirs.insert(d.to_string()) {
                d = parent(d);
            }
        };
        for p in &self.remove {
            add(p);
        }
        if let Writes::Paths(w) = &self.write {
            for p in w.keys() {
                add(p);
            }
        }
        let removed: BTreeSet<&str> = self.remove.iter().map(String::as_str).collect();
        self.check = dirs.into_iter().filter(|d| !removed.iter().any(|r| d == r || under(d, r))).collect();
    }
}

/// Untracked entries of a scan, sorted out: removed (an untracked directory goes whole unless
/// something inside it is kept), or kept because the repo ignores them.
async fn sort_untracked(ig: &mut Ignores<'_>, untracked: Vec<&ScanEntry>, remove: &mut BTreeSet<String>, prunes: &mut Prunes) -> anyhow::Result<()> {
    let mut kept: Vec<String> = Vec::new();
    let mut stray_dirs: Vec<String> = Vec::new();
    let mut stray: Vec<String> = Vec::new();
    let mut ignored_dirs: Vec<String> = Vec::new();
    for e in untracked {
        if ignored_dirs.iter().any(|d| under(&e.path, d)) {
            continue;
        }
        let is_dir = e.kind == Kind::Dir;
        if ig.ignored(&e.path, is_dir).await? {
            kept.push(e.path.clone());
            if is_dir {
                ignored_dirs.push(e.path.clone());
            }
        } else if is_dir {
            stray_dirs.push(e.path.clone());
        } else {
            stray.push(e.path.clone());
        }
    }
    for d in &ignored_dirs {
        // Only the top-most: a find never sees the rest.
        if !ignored_dirs.iter().any(|o| under(d, o)) {
            prunes.paths.insert(d.clone());
        }
    }
    let keeps = |d: &str| kept.iter().any(|k| under(k, d));
    let whole: Vec<String> = stray_dirs.into_iter().filter(|d| !keeps(d)).collect();
    for p in whole.iter().cloned().chain(stray) {
        if !whole.iter().any(|w| under(&p, w)) {
            remove.insert(p);
        }
    }
    Ok(())
}

fn is_gitignore(p: &str) -> bool {
    name(p) == ".gitignore"
}

/// Every file under directory `dir` of `cs` (gitlinks as directories).
fn subtree(tree: &Tree<'_>, dir: &str, out: &mut BTreeMap<String, (Mode, Oid)>) -> anyhow::Result<()> {
    let store = &tree.code.store;
    let mut stack = vec![dir.to_string()];
    while let Some(d) = stack.pop() {
        for e in store.list_tree(tree.repo, &tree.cs, &d)?.unwrap_or_default() {
            match (e.kind, e.mode) {
                (EntryKind::Dir, _) => stack.push(e.path),
                (_, Some(m)) => {
                    out.insert(e.path, (m, e.oid));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// The sync of a slot that was at `from` (and whose last job changed what `scan` says) to
/// `to`: `None` when something calls for a full sync instead (a `.gitignore` changed, so what
/// stays may have changed anywhere).
pub async fn delta(to: &Tree<'_>, from: &ChangesetId, scan: &Scan, prunes: &Prunes) -> anyhow::Result<Option<Plan>> {
    let store = &to.code.store;
    let repo = to.repo;
    let diffs = if *from == to.cs { Vec::new() } else { store.compare(repo, from, &to.cs)? };
    if diffs.iter().any(|d| is_gitignore(d.path.as_str())) {
        return Ok(None);
    }
    let mut prunes = prunes.clone();
    let mut remove = BTreeSet::new();
    let mut restore = BTreeSet::new();
    let mut untracked = Vec::new();
    let mut changed_dirs = Vec::new();
    for e in scan.entries.iter().filter(|e| e.changed) {
        if e.path.is_empty() {
            changed_dirs.push("");
            continue;
        }
        let was = store.entry(repo, from, &e.path)?.map(|t| Kind::of_mode(t.file_mode()));
        match was {
            Some(Kind::Dir) if e.kind == Kind::Dir => changed_dirs.push(e.path.as_str()),
            Some(k) if k == e.kind => {
                restore.insert(e.path.clone());
            }
            Some(_) => {
                remove.insert(e.path.clone());
                restore.insert(e.path.clone());
            }
            None => untracked.push(e),
        }
    }
    // Tracked files the job deleted: missing from a directory it changed (each changed
    // directory's every entry is in the scan).
    let mut listed: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for e in &scan.entries {
        if !e.path.is_empty() {
            listed.entry(parent(&e.path)).or_default().insert(name(&e.path));
        }
    }
    for d in changed_dirs {
        let here = listed.get(d);
        for c in store.list_tree(repo, from, d)?.unwrap_or_default() {
            if !here.is_some_and(|h| h.contains(c.name.as_str())) {
                restore.insert(c.path);
            }
        }
    }
    let mut ig = Ignores::new(to);
    sort_untracked(&mut ig, untracked, &mut remove, &mut prunes).await?;
    let mut write = BTreeMap::new();
    for d in &diffs {
        let p = d.path.as_str();
        match (d.old_mode, d.new_mode, d.new_oid) {
            (Some(_), None, _) => {
                remove.insert(p.to_string());
            }
            (old, Some(new), Some(oid)) => {
                if old.is_some_and(|o| Kind::of_mode(Some(o)) != Kind::of_mode(Some(new))) {
                    remove.insert(p.to_string());
                }
                write.insert(p.to_string(), (new, oid));
            }
            _ => {}
        }
    }
    for p in restore {
        match store.entry(repo, &to.cs, &p)? {
            None => {
                remove.insert(p);
            }
            Some(e) if e.is_tree() => subtree(to, &p, &mut write)?,
            Some(e) => {
                if let Some(m) = e.file_mode() {
                    write.insert(p, (m, e.oid));
                }
            }
        }
    }
    for p in write.keys() {
        prunes.uncover(p);
    }
    let remove: Vec<String> = remove.iter().filter(|p| !remove.iter().any(|r| under(p, r))).cloned().collect();
    let mut plan = Plan { kind: SyncKind::Delta, remove, check: Vec::new(), write: if write.is_empty() { Writes::Nothing } else { Writes::Paths(write) }, prunes };
    plan.set_checks([]);
    Ok(Some(plan))
}

/// Every tracked path of a work tree, with its kind.
pub fn walk(dir: &Path) -> anyhow::Result<BTreeMap<String, Kind>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((at, rel)) = stack.pop() {
        for e in std::fs::read_dir(&at)? {
            let e = e?;
            let n = e.file_name().into_string().map_err(|_| anyhow::anyhow!("a name that isn't UTF-8 under {rel:?}"))?;
            let p = if rel.is_empty() { n } else { format!("{rel}/{n}") };
            let t = e.file_type()?;
            let k = if t.is_symlink() {
                Kind::Symlink
            } else if t.is_dir() {
                stack.push((e.path(), p.clone()));
                Kind::Dir
            } else if t.is_file() {
                Kind::File
            } else {
                Kind::Other
            };
            out.insert(p, k);
        }
    }
    Ok(out)
}

/// A slot whose contents are unknown but scanned in full, to `to` (whose tracked paths are
/// `tracked`): every tracked file written again, strays removed, ignored outputs kept.
pub async fn full(to: &Tree<'_>, scan: &Scan, tracked: &BTreeMap<String, Kind>) -> anyhow::Result<Plan> {
    let mut remove = BTreeSet::new();
    let mut untracked = Vec::new();
    for e in &scan.entries {
        if e.path.is_empty() {
            continue;
        }
        match tracked.get(&e.path) {
            Some(k) if *k == e.kind => {}
            Some(_) => {
                remove.insert(e.path.clone());
            }
            None => untracked.push(e),
        }
    }
    let mut prunes = root_prunes(to, tracked).await?;
    let mut ig = Ignores::new(to);
    sort_untracked(&mut ig, untracked, &mut remove, &mut prunes).await?;
    let remove: Vec<String> = remove.iter().filter(|p| !remove.iter().any(|r| under(p, r))).cloned().collect();
    let mut plan = Plan { kind: SyncKind::Full, remove, check: Vec::new(), write: Writes::Tree, prunes };
    plan.set_checks(tracked.iter().filter(|(_, k)| **k == Kind::Dir).map(|(p, _)| p.clone()));
    Ok(plan)
}

/// An empty slot (or one emptied) to `to`.
pub async fn fresh(to: &Tree<'_>, tracked: &BTreeMap<String, Kind>) -> anyhow::Result<Plan> {
    Ok(Plan { kind: SyncKind::Fresh, remove: Vec::new(), check: Vec::new(), write: Writes::Tree, prunes: root_prunes(to, tracked).await? })
}

/// The root `.gitignore`'s plain names and paths as prunes, less any that would hide a tracked
/// path.
async fn root_prunes(to: &Tree<'_>, tracked: &BTreeMap<String, Kind>) -> anyhow::Result<Prunes> {
    let text = match to.read(".gitignore").await? {
        Some(d) => String::from_utf8_lossy(&d[..d.len().min(GITIGNORE_MAX)]).into_owned(),
        None => return Ok(Prunes::default()),
    };
    let mut p = prunes_from(&text);
    for t in tracked.keys() {
        p.uncover(t);
    }
    Ok(p)
}

/// A tar stream written as it's made (`tar::Builder` writes each entry into a buffer, flushed
/// to `w` after it): nothing holds a whole tree in memory.
pub struct TarOut<W> {
    b: tar::Builder<Vec<u8>>,
    w: W,
    pub files: u64,
}

impl<W: AsyncWrite + Unpin> TarOut<W> {
    pub fn new(w: W) -> TarOut<W> {
        TarOut { b: tar::Builder::new(Vec::new()), w, files: 0 }
    }

    fn header(kind: tar::EntryType, mode: u32, size: u64) -> tar::Header {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_mode(mode);
        h.set_size(size);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(0);
        h
    }

    async fn flush_buf(&mut self) -> anyhow::Result<()> {
        let buf = std::mem::take(self.b.get_mut());
        self.w.write_all(&buf).await?;
        Ok(())
    }

    pub async fn dir(&mut self, path: &str) -> anyhow::Result<()> {
        let mut h = Self::header(tar::EntryType::Directory, 0o755, 0);
        self.b.append_data(&mut h, path, std::io::empty())?;
        self.flush_buf().await
    }

    /// A file or symlink of `mode` (a symlink's data is its target; a gitlink is a directory).
    pub async fn entry(&mut self, path: &str, mode: Mode, data: &[u8]) -> anyhow::Result<()> {
        match mode {
            Mode::Gitlink => return self.dir(path).await,
            Mode::Symlink => {
                let mut h = Self::header(tar::EntryType::Symlink, 0o777, 0);
                self.b.append_link(&mut h, path, String::from_utf8_lossy(data).as_ref())?;
            }
            m => {
                let mut h = Self::header(tar::EntryType::Regular, if m == Mode::Executable { 0o755 } else { 0o644 }, data.len() as u64);
                self.b.append_data(&mut h, path, data)?;
            }
        }
        self.files += 1;
        self.flush_buf().await
    }

    /// Everything under work tree `dir`, read without following a symlink.
    pub async fn tree(&mut self, dir: &Path) -> anyhow::Result<()> {
        let mut stack = vec![(dir.to_path_buf(), String::new())];
        while let Some((at, rel)) = stack.pop() {
            let mut rd = tokio::fs::read_dir(&at).await?;
            while let Some(e) = rd.next_entry().await? {
                let n = e.file_name().into_string().map_err(|_| anyhow::anyhow!("a name that isn't UTF-8 under {rel:?}"))?;
                let p = if rel.is_empty() { n } else { format!("{rel}/{n}") };
                let meta = tokio::fs::symlink_metadata(e.path()).await?;
                if meta.file_type().is_symlink() {
                    let target = tokio::fs::read_link(e.path()).await?;
                    self.entry(&p, Mode::Symlink, target.as_os_str().as_encoded_bytes()).await?;
                } else if meta.is_dir() {
                    self.dir(&p).await?;
                    stack.push((e.path(), p));
                } else if meta.is_file() {
                    use std::os::unix::fs::PermissionsExt;
                    let exec = meta.permissions().mode() & 0o111 != 0;
                    let data = tokio::fs::read(e.path()).await?;
                    self.entry(&p, if exec { Mode::Executable } else { Mode::Regular }, &data).await?;
                }
            }
        }
        Ok(())
    }

    /// Paths from the store.
    pub async fn paths(&mut self, tree: &Tree<'_>, paths: &BTreeMap<String, (Mode, Oid)>) -> anyhow::Result<()> {
        for (p, (mode, oid)) in paths {
            if *mode == Mode::Gitlink {
                self.dir(p).await?;
                continue;
            }
            let data = tree.code.store.get_blob(tree.repo, oid).await?.ok_or_else(|| anyhow::anyhow!("blob {oid} missing"))?;
            self.entry(p, *mode, &data).await?;
        }
        Ok(())
    }

    pub async fn finish(mut self) -> anyhow::Result<W> {
        self.b.finish()?;
        self.flush_buf().await?;
        self.w.flush().await?;
        Ok(self.w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_parse_and_doubt_what_they_cant_read() {
        let out = "status 0 1 1\ncs \nC|directory|.\nC|regular file|./a/b.txt\nE|symbolic link|./a/l\nend\n";
        let s = parse_scan(out).unwrap();
        assert_eq!(s.status, Some((0, Some(1), Some(1))));
        assert_eq!(s.cs, None);
        assert_eq!(s.entries[1], ScanEntry { changed: true, kind: Kind::File, path: "a/b.txt".into() });
        assert_eq!(s.entries[2].kind, Kind::Symlink);
        // A name with a newline breaks a line; a cut-off scan has no end; `..` is never a path.
        assert!(parse_scan("C|regular file|./a\nb\nend\n").is_none());
        assert!(parse_scan("C|regular file|./a\n").is_none());
        assert!(parse_scan("C|regular file|./../x\nend\n").is_none());
    }

    #[test]
    fn prunes_come_only_from_plain_patterns_without_negations() {
        let p = prunes_from("# build\ntarget/\nnode_modules\n/dist\n*.log\nsrc/gen/\n");
        assert_eq!(p.names, ["node_modules", "target"].into_iter().map(String::from).collect());
        assert_eq!(p.paths, ["dist"].into_iter().map(String::from).collect());
        assert_eq!(prunes_from("target\n!target/keep\n"), Prunes::default());
        let args = p.find_args().join(" ");
        assert_eq!(args, "( ( -type d -name node_modules ) -o ( -type d -name target ) -o ( -path ./dist ) ) -prune -o");
    }
}
