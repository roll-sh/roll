//! Bringing a runner's slot to a changeset by what changed (docs/code/ci.md, "What is kept
//! between jobs"). Whatever the backend, the rules are the same:
//!
//! - Tracked files end up exactly as the changeset has them.
//! - What the repo's own `.gitignore` files cover (build outputs, `node_modules`, `target`)
//!   stays, so builds are incremental.
//! - Every other untracked file goes.
//!
//! Nothing a job can write is believed. The host keeps each slot's changeset and the time its
//! last sync ended; every sync starts by scanning the slot for what changed since that time (by
//! ctime, which no job can set back), listing the whole of each directory that changed so a
//! deleted file shows up as missing. The sync then writes what the store says changed between
//! the slot's changeset and the wanted one, plus whatever the scan found touched, and removes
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
    /// Changed since the slot's last sync (or the scan had nothing to compare with): the host
    /// decides ([`Scan::flag`]), from the entry's ctime.
    pub changed: bool,
    pub kind: Kind,
    /// Relative to the slot; `""` is the slot itself.
    pub path: String,
    /// Its ctime as the runner's `stat` prints it (`%z`, in UTC).
    pub ctime: String,
    /// Any execute bit set.
    pub exec: bool,
}

/// A slot as a scan found it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// The slot's directory doesn't exist.
    pub missing: bool,
    pub entries: Vec<ScanEntry>,
}

/// The most a scan may print: past it the slot is copied fresh.
pub const SCAN_MAX: usize = 64 << 20;

impl Scan {
    /// Mark what changed since `stamp` (a ctime as `stat -c %z` prints it; empty: everything).
    pub fn flag(&mut self, stamp: &str) {
        for e in &mut self.entries {
            e.changed = stamp.is_empty() || e.ctime.as_str() >= stamp;
        }
    }
}

/// The most entries one batch of a scan may say it has.
const BATCH_MAX: usize = 1 << 20;

/// A scan as the runner sends it, up to its end line `E<token> ok`: batches of `B <n>`, then `n`
/// lines of `<ctime>|<type>|<octal mode>` (kernel fields only), then the same `n` names, each
/// ending in a NUL (a name can't hold one). `None` when anything in it is in doubt: the scan
/// failed, a count or a line doesn't match, a name isn't a plain relative path or holds a control
/// character. Nothing in it is filtered before the host sees it.
pub fn parse_scan(buf: &[u8], token: &str) -> Option<Scan> {
    let ok = format!("E{token} ok\n");
    let mut scan = Scan::default();
    let mut at = 0;
    let line = |at: &mut usize| -> Option<&[u8]> {
        let rest = buf.get(*at..)?;
        let n = rest.iter().position(|&b| b == b'\n')?;
        *at += n + 1;
        Some(&rest[..n])
    };
    if buf.starts_with(b"noslot\n") {
        at = 7;
        scan.missing = true;
    }
    loop {
        if &buf[at..] == ok.as_bytes() {
            return Some(scan);
        }
        let head = std::str::from_utf8(line(&mut at)?).ok()?;
        let n: usize = head.strip_prefix("B ")?.parse().ok().filter(|n| (1..=BATCH_MAX).contains(n))?;
        let mut meta = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            let l = std::str::from_utf8(line(&mut at)?).ok()?;
            let mut f = l.split('|');
            let (z, word, mode) = (f.next()?, f.next()?, f.next()?);
            if f.next().is_some() || !ctime_ok(z) || !mode.bytes().all(|b| (b'0'..=b'7').contains(&b)) || mode.is_empty() || mode.len() > 4 {
                return None;
            }
            let exec = u32::from_str_radix(mode, 8).ok()? & 0o111 != 0;
            meta.push((z.to_string(), Kind::parse(word), exec));
        }
        for (ctime, kind, exec) in meta {
            let rest = buf.get(at..)?;
            let n = rest.iter().position(|&b| b == 0)?;
            let name = std::str::from_utf8(&rest[..n]).ok()?;
            at += n + 1;
            if name.chars().any(char::is_control) {
                return None;
            }
            scan.entries.push(ScanEntry { changed: false, kind, path: clean(name)?, ctime, exec });
        }
    }
}

/// `2026-12-04 14:18:20.031057420 +0000`, as busybox's `stat -c %z` prints it in UTC.
fn ctime_ok(z: &str) -> bool {
    z.len() == 35 && z.ends_with(" +0000") && z.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 => b == b'-',
        10 | 29 => b == b' ',
        13 | 16 => b == b':',
        19 => b == b'.',
        30 => b == b'+',
        _ => b.is_ascii_digit(),
    })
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
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Prunes {
    pub names: BTreeSet<String>,
    pub paths: BTreeSet<String>,
}

/// More would make every find slow to start; the rest are just scanned.
const PRUNES_MAX: usize = 200;

impl Prunes {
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

/// A `.gitignore` of the tree: empty when it isn't a regular file, and only read at all when it's
/// no bigger than [`GITIGNORE_MAX`] (a bigger one is cut there, read from the store in bounds).
async fn read_gitignore(tree: &Tree<'_>, path: &str) -> anyhow::Result<String> {
    let store = &tree.code.store;
    let Some(e) = store.entry(tree.repo, &tree.cs, path)? else { return Ok(String::new()) };
    if !matches!(e.file_mode(), Some(Mode::Regular | Mode::Executable)) {
        return Ok(String::new());
    }
    if store.blob_size(tree.repo, &e.oid)?.is_none_or(|n| n as usize > GITIGNORE_MAX) {
        return Ok(String::new());
    }
    let data = store.get_blob(tree.repo, &e.oid).await?.unwrap_or_default();
    Ok(String::from_utf8_lossy(&data).into_owned())
}

/// Whether going from `from` to `to` changes any `.gitignore` (what stays may then have changed
/// anywhere): the store's diff between them, O(change).
pub fn ignores_changed(tree: &Tree<'_>, from: &ChangesetId) -> anyhow::Result<bool> {
    if *from == tree.cs {
        return Ok(false);
    }
    Ok(tree.code.store.compare(tree.repo, from, &tree.cs)?.iter().any(|d| is_gitignore(d.path.as_str())))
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
        let text = read_gitignore(self.tree, &path).await?;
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
/// Files the scan says changed that the slot had tracked and `to` tracks as a file: their content
/// is compared with `to`'s (sha1 in the runner, the store's bytes here) before anything is
/// rewritten, so a file the last sync wrote, or one a job touched without changing it, keeps its
/// mtime. Each with `to`'s content's sha1 and whether it's executable there.
pub async fn hash_candidates(to: &Tree<'_>, from: &ChangesetId, scan: &Scan) -> anyhow::Result<Vec<(String, [u8; 20], bool)>> {
    use sha1::Digest;
    let store = &to.code.store;
    let mut out = Vec::new();
    for e in scan.entries.iter().filter(|e| e.changed && e.kind == Kind::File && !e.path.is_empty()) {
        if store.entry(to.repo, from, &e.path)?.and_then(|t| t.file_mode()).is_none_or(|m| Kind::of_mode(Some(m)) != Kind::File) {
            continue;
        }
        let Some(t) = store.entry(to.repo, &to.cs, &e.path)? else { continue };
        let Some(mode @ (Mode::Regular | Mode::Executable)) = t.file_mode() else { continue };
        let Some(data) = store.get_blob(to.repo, &t.oid).await? else { continue };
        out.push((e.path.clone(), sha1::Sha1::digest(&data).into(), mode == Mode::Executable));
    }
    Ok(out)
}

/// The sync of a slot that was at `from` to `to`, given a scan of it (flagged against the host's
/// stamp) and `same`: changed files the runner found byte for byte (and by execute bit) as `to`
/// has them. `None` when something calls for a full sync instead (a `.gitignore` changed, so
/// what stays may have changed anywhere).
pub async fn delta(to: &Tree<'_>, from: &ChangesetId, scan: &Scan, prunes: &Prunes, same: &std::collections::HashSet<String>) -> anyhow::Result<Option<Plan>> {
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
            // Touched, but byte for byte what `to` has.
            Some(Kind::File) if e.kind == Kind::File && same.contains(&e.path) => {}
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
    for d in diffs.iter().filter(|d| !same.contains(d.path.as_str())) {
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
/// path; none at all when any `.gitignore` in the tree re-includes something (`!build` in a
/// nested one makes git see what a name prune would skip).
async fn root_prunes(to: &Tree<'_>, tracked: &BTreeMap<String, Kind>) -> anyhow::Result<Prunes> {
    for path in tracked.keys().filter(|p| is_gitignore(p)) {
        if read_gitignore(to, path).await?.lines().any(|l| l.trim_start().starts_with('!')) {
            return Ok(Prunes::default());
        }
    }
    let text = read_gitignore(to, ".gitignore").await?;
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
        let z = "2026-12-04 14:18:20.031057420 +0000";
        let ok = |names: &[u8]| [format!("B 2\n{z}|directory|755\n{z}|regular file|755\n").as_bytes(), names, b"Etok ok\n"].concat();
        let s = parse_scan(&ok(b".\0./a/b.txt\0"), "tok").unwrap();
        assert_eq!(s.entries[1], ScanEntry { changed: false, kind: Kind::File, path: "a/b.txt".into(), ctime: z.into(), exec: true });
        // A name with a newline or another control character, a name that isn't a plain
        // relative path, a count that doesn't match, a scan that failed or was cut off.
        assert!(parse_scan(&ok(b".\0./a\nb\0"), "tok").is_none());
        assert!(parse_scan(&ok(b".\0./../x\0"), "tok").is_none());
        assert!(parse_scan(&ok(b".\0"), "tok").is_none());
        assert!(parse_scan(&[format!("B 1\n{z}|directory|755\n").as_bytes(), b".\0Etok failed\n"].concat(), "tok").is_none());
        assert!(parse_scan(&ok(b".\0./a\0")[..40], "tok").is_none());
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
