//! The files roll writes for checks (docs/code/ci.md, "The blessed state"), whatever the
//! backend: the whole tracked tree of a changeset ([`base`]), the difference between two
//! changesets ([`delta`]), and after a landed tree's run passed, the fixup that leaves exactly the
//! new head's tracked files on top of what the run wrote ([`fixup`]). Everything here reads the
//! store, never a job's files: a run's writes are only ever listed ([`parse_listing`], strictly),
//! and a listing that doesn't parse means nothing is promoted. Ignore patterns are matched with
//! roll's glob table (`code_control::review::pattern`), never a recursive `**`.

use bytes::Bytes;
use code_control::review::pattern::Pattern;
use code_store::{ChangesetId, EntryKind, Mode, Oid, Store};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tokio::sync::mpsc;

/// A changeset of a repo in the store.
#[derive(Clone, Copy)]
pub struct Src<'a> {
    pub store: &'a Store,
    pub repo: &'a str,
    pub cs: ChangesetId,
}

impl<'a> Src<'a> {
    pub fn of(tree: &'a code_control::Tree<'a>) -> Src<'a> {
        Src { store: &tree.code.store, repo: tree.repo, cs: tree.cs }
    }
}

/// What a listing says an entry is. A character device in a run's writable layer is a
/// whiteout: jobs can't make devices (no `CAP_MKNOD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Symlink,
    Whiteout,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Relative to the listing's root (`a/b.txt`).
    pub path: String,
    pub kind: Kind,
}

/// What roll writes into a layer: files from the store, then whiteouts (an entry of the layers
/// below hidden).
#[derive(Debug, Default)]
pub struct Layer {
    /// Directories written as themselves (mode 0755, root's): a tracked directory a job's layer
    /// holds, so a mode it set doesn't survive.
    pub dirs: BTreeSet<String>,
    pub files: BTreeMap<String, (Mode, Oid)>,
    pub whiteouts: BTreeSet<String>,
}

impl Layer {
    pub fn len(&self) -> u64 {
        (self.files.len() + self.whiteouts.len()) as u64
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.whiteouts.is_empty()
    }

    /// Drop whiteouts a written file already hides (one at or above it), or another whiteout
    /// does: every whiteout left has only directories roll wrote, or nothing, above it.
    fn tidy(&mut self) {
        let files = &self.files;
        let all: BTreeSet<String> = self.whiteouts.clone();
        self.whiteouts.retain(|w| {
            if files.contains_key(w) {
                return false;
            }
            let mut at = 0;
            while let Some(i) = w[at..].find('/') {
                let up = &w[..at + i];
                if files.contains_key(up) || all.contains(up) {
                    return false;
                }
                at += i + 1;
            }
            // Nothing is written under a whiteout (it would remove it).
            !files.range(format!("{w}/")..).next().is_some_and(|(p, _)| under(p, w))
        });
    }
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

fn is_gitignore(p: &str) -> bool {
    name(p) == ".gitignore"
}

/// Every file of the tree: what a new blessed state starts from.
pub fn base(src: Src<'_>) -> anyhow::Result<Layer> {
    let mut l = Layer::default();
    subtree(src, "", &mut l.files)?;
    Ok(l)
}

/// What turns the tree of `from` into `src`'s, from the store's diff (O(change)): the files
/// that differ, and for each one deleted, the highest directory on its way that `src` doesn't
/// have (a file `src` has there is written, which hides it anyway).
pub fn delta(src: Src<'_>, from: &ChangesetId) -> anyhow::Result<Layer> {
    let mut l = Layer::default();
    if *from == src.cs {
        return Ok(l);
    }
    let mut is_dir: HashMap<String, Option<bool>> = HashMap::new();
    let mut kind_of = |p: &str| -> anyhow::Result<Option<bool>> {
        if let Some(k) = is_dir.get(p) {
            return Ok(*k);
        }
        let k = src.store.entry(src.repo, &src.cs, p)?.map(|e| e.is_tree());
        is_dir.insert(p.to_string(), k);
        Ok(k)
    };
    for d in src.store.compare(src.repo, from, &src.cs)? {
        let path = d.path.as_str();
        match (d.new_mode, d.new_oid) {
            (Some(m), Some(o)) => {
                l.files.insert(path.to_string(), (m, o));
            }
            _ => {
                let mut end = 0;
                loop {
                    let next = path[end..].find('/').map_or(path.len(), |i| end + i);
                    let at = &path[..next];
                    match kind_of(at)? {
                        Some(true) if next < path.len() => end = next + 1,
                        // A directory now where the file was: what's written under it hides it.
                        Some(true) => break,
                        Some(false) => break,
                        None => {
                            l.whiteouts.insert(at.to_string());
                            break;
                        }
                    }
                }
            }
        }
    }
    l.tidy();
    Ok(l)
}

/// Whether going from `from` to `to` changes any `.gitignore` (what an ignored output is may
/// then have changed anywhere): the store's diff between them, O(change).
pub fn ignores_changed(src: Src<'_>, from: &ChangesetId) -> anyhow::Result<bool> {
    if *from == src.cs {
        return Ok(false);
    }
    Ok(src.store.compare(src.repo, from, &src.cs)?.iter().any(|d| is_gitignore(d.path.as_str())))
}

/// The tracked directories a run's writable layer holds as directories: the ones whose merged
/// view a fixup must read ([`fixup`]), as a job may have removed one and made it again (an
/// opaque directory hides everything below it).
pub fn fixup_dirs(src: Src<'_>, upper: &[Listed]) -> anyhow::Result<Vec<String>> {
    let mut t = Tracked::new(src);
    let mut out = Vec::new();
    for e in upper.iter().filter(|e| e.kind == Kind::Dir) {
        if matches!(t.get(&e.path)?, Some(Entry::Dir)) {
            out.push(e.path.clone());
        }
    }
    Ok(out)
}

/// The layer that, on top of what a landed tree's run wrote (`upper`, which also holds the delta
/// roll wrote before it ran), leaves exactly `src`'s tracked files and the outputs its ignore
/// rules cover: every tracked path the run's layer holds is written again from the store, every
/// tracked path it hid (a whiteout, a directory made again: `merged` lists the children of
/// [`fixup_dirs`] as the run's view had them) comes back, and every untracked entry the rules
/// don't cover is hidden. O(what the job wrote + the change).
pub async fn fixup(src: Src<'_>, upper: &[Listed], merged: &[Listed]) -> anyhow::Result<Layer> {
    let mut t = Tracked::new(src);
    let mut ig = Ignores::new(src);
    let mut l = Layer::default();
    // Directories whose whole subtree is decided: written from the store, or ignored.
    let mut done: BTreeSet<String> = BTreeSet::new();
    let decided = |p: &str, done: &BTreeSet<String>| {
        let mut at = 0;
        while let Some(i) = p[at..].find('/') {
            if done.contains(&p[..at + i]) {
                return true;
            }
            at += i + 1;
        }
        false
    };
    for e in upper {
        let p = e.path.as_str();
        if decided(p, &done) {
            continue;
        }
        match (e.kind, t.get(p)?) {
            (Kind::Dir, Some(Entry::Dir)) => {
                l.dirs.insert(p.to_string());
            }
            (_, Some(Entry::Dir)) => {
                subtree(src, p, &mut l.files)?;
                done.insert(p.to_string());
            }
            (Kind::Dir, Some(Entry::File(m, o))) => {
                l.files.insert(p.to_string(), (m, o));
                done.insert(p.to_string());
            }
            (_, Some(Entry::File(m, o))) => {
                l.files.insert(p.to_string(), (m, o));
            }
            // A deletion of something untracked (an output) stands.
            (Kind::Whiteout, None) => {}
            (Kind::Dir, None) => {
                if ig.ignored(p, true).await? {
                    done.insert(p.to_string());
                }
            }
            (_, None) => {
                if !ig.ignored(p, false).await? {
                    l.whiteouts.insert(p.to_string());
                }
            }
        }
    }
    // Tracked directories the run's layer made again: what's missing from the run's view.
    let mut seen: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for e in merged {
        seen.entry(parent(&e.path)).or_default().insert(name(&e.path));
    }
    for d in fixup_dirs(src, upper)? {
        if decided(&d, &done) {
            continue;
        }
        let have = seen.get(d.as_str());
        for (n, entry) in t.children(&d)?.clone() {
            if have.is_some_and(|h| h.contains(n.as_str())) {
                continue;
            }
            let p = format!("{d}/{n}");
            match entry {
                Entry::Dir => subtree(src, &p, &mut l.files)?,
                Entry::File(m, o) => {
                    l.files.insert(p, (m, o));
                }
            }
        }
    }
    l.tidy();
    Ok(l)
}

#[derive(Clone, Copy, Debug)]
enum Entry {
    Dir,
    File(Mode, Oid),
}

/// The tracked entries of one changeset, read a directory at a time and kept.
struct Tracked<'a> {
    src: Src<'a>,
    dirs: HashMap<String, Option<BTreeMap<String, Entry>>>,
}

impl<'a> Tracked<'a> {
    fn new(src: Src<'a>) -> Tracked<'a> {
        Tracked { src, dirs: HashMap::new() }
    }

    fn children(&mut self, dir: &str) -> anyhow::Result<&BTreeMap<String, Entry>> {
        static EMPTY: std::sync::OnceLock<BTreeMap<String, Entry>> = std::sync::OnceLock::new();
        if !self.dirs.contains_key(dir) {
            let list = self.src.store.list_tree(self.src.repo, &self.src.cs, dir)?;
            if let Some(l) = &list {
                once_each(l)?;
            }
            let list = list.map(|es| {
                es.into_iter()
                    .filter_map(|e| match (e.kind, e.mode) {
                        (EntryKind::Dir, _) => Some((e.name, Entry::Dir)),
                        (_, Some(m)) => Some((e.name, Entry::File(m, e.oid))),
                        _ => None,
                    })
                    .collect()
            });
            self.dirs.insert(dir.to_string(), list);
        }
        Ok(self.dirs[dir].as_ref().unwrap_or_else(|| EMPTY.get_or_init(BTreeMap::new)))
    }

    /// `p` in the changeset, if it's there. Only its directory is read (a path under an
    /// untracked directory is found untracked from the directory's own empty listing).
    fn get(&mut self, p: &str) -> anyhow::Result<Option<Entry>> {
        let d = parent(p);
        if !d.is_empty() && !matches!(self.get(d)?, Some(Entry::Dir)) {
            return Ok(None);
        }
        Ok(self.children(d)?.get(name(p)).copied())
    }
}

/// A pushed tree is hostile: a directory can name an entry twice. Refused, as
/// `Store::materialize` refuses it.
fn once_each(list: &[code_store::DirEntry]) -> anyhow::Result<()> {
    let mut names = std::collections::HashSet::new();
    for e in list {
        anyhow::ensure!(names.insert(e.name.as_str()), "the tree names {} twice", e.path);
    }
    Ok(())
}

/// The most files and folders read from one directory of a changeset.
const MAX_ENTRIES: usize = 1_000_000;

/// Every file under directory `dir` of the changeset (gitlinks as directories).
fn subtree(src: Src<'_>, dir: &str, out: &mut BTreeMap<String, (Mode, Oid)>) -> anyhow::Result<()> {
    let mut stack = vec![dir.to_string()];
    let mut read = 0;
    while let Some(d) = stack.pop() {
        let list = src.store.list_tree(src.repo, &src.cs, &d)?.unwrap_or_default();
        read += list.len();
        anyhow::ensure!(read <= MAX_ENTRIES, "more than {MAX_ENTRIES} files and folders");
        once_each(&list)?;
        for e in list {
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
/// no bigger than [`GITIGNORE_MAX`].
async fn read_gitignore(src: Src<'_>, path: &str) -> anyhow::Result<String> {
    let Some(e) = src.store.entry(src.repo, &src.cs, path)? else { return Ok(String::new()) };
    if !matches!(e.file_mode(), Some(Mode::Regular | Mode::Executable)) {
        return Ok(String::new());
    }
    if src.store.blob_size(src.repo, &e.oid)?.is_none_or(|n| n as usize > GITIGNORE_MAX) {
        return Ok(String::new());
    }
    let data = src.store.get_blob(src.repo, &e.oid).await?.unwrap_or_default();
    Ok(String::from_utf8_lossy(&data).into_owned())
}

/// gitignore's answer for untracked paths of one changeset: its `.gitignore` files, read from the
/// store as they're needed (one per directory on the way down).
struct Ignores<'a> {
    src: Src<'a>,
    files: HashMap<String, Vec<Rule>>,
}

impl<'a> Ignores<'a> {
    fn new(src: Src<'a>) -> Ignores<'a> {
        Ignores { src, files: HashMap::new() }
    }

    async fn load(&mut self, dir: &str) -> anyhow::Result<()> {
        if self.files.contains_key(dir) {
            return Ok(());
        }
        let path = if dir.is_empty() { ".gitignore".to_string() } else { format!("{dir}/.gitignore") };
        let text = read_gitignore(self.src, &path).await?;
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

/// A listing a helper printed: NUL-separated records, `@d` `@f` `@l` `@c` `@o` saying what the
/// paths after it are, each path `root/…`, ending in `@end`. Anything else (a name that isn't
/// UTF-8 or isn't a plain relative path, a path outside `root`, a listing cut short) and the
/// whole listing is refused: `None`.
pub fn parse_listing(out: &[u8], root: &str) -> Option<Vec<Listed>> {
    let mut records: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    // The output ends with a NUL: the last record is empty.
    if records.pop() != Some(&b""[..]) || records.pop() != Some(&b"@end"[..]) {
        return None;
    }
    let mut kind = None;
    let mut list = Vec::new();
    for r in records {
        let r = std::str::from_utf8(r).ok()?;
        if let Some(t) = r.strip_prefix('@') {
            kind = Some(match t {
                "d" => Kind::Dir,
                "f" => Kind::File,
                "l" => Kind::Symlink,
                "c" => Kind::Whiteout,
                "o" => Kind::Other,
                _ => return None,
            });
            continue;
        }
        let rel = r.strip_prefix(root)?.strip_prefix('/')?;
        if rel.is_empty() || rel.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
            return None;
        }
        list.push(Listed { path: rel.to_string(), kind: kind? });
    }
    list.sort_by(|a, b| a.path.cmp(&b.path));
    // One entry per path.
    if list.windows(2).any(|w| w[0].path == w[1].path) {
        return None;
    }
    Some(list)
}

/// A tar stream sent as it's made (each entry a chunk): nothing holds a whole tree in memory.
/// Paths are relative to where it's extracted. Dropped before [`TarOut::finish`], or ended with
/// [`TarOut::fail`], the stream ends in an error, never in a shorter tree.
pub struct TarOut {
    b: tar::Builder<Vec<u8>>,
    tx: mpsc::Sender<std::io::Result<Bytes>>,
    pub files: u64,
    /// Every path written, and whether it's a directory others may go under.
    written: std::collections::HashMap<String, bool>,
}

/// The reading end of a [`TarOut`].
pub type TarIn = mpsc::Receiver<std::io::Result<Bytes>>;

pub fn tar_pipe() -> (TarOut, TarIn) {
    let (tx, rx) = mpsc::channel(16);
    (TarOut { b: tar::Builder::new(Vec::new()), tx, files: 0, written: std::collections::HashMap::new() }, rx)
}

impl TarOut {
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

    async fn send(&mut self) -> anyhow::Result<()> {
        let buf = std::mem::take(self.b.get_mut());
        self.tx.send(Ok(Bytes::from(buf))).await.map_err(|_| anyhow::anyhow!("the tar's reader went away"))
    }

    /// Refuse what `Store::materialize` refuses, whatever the extraction would do with it: a path
    /// written twice, or one under a path written as anything but a directory.
    fn claim(&mut self, path: &str, dir: bool) -> anyhow::Result<()> {
        let mut at = 0;
        while let Some(i) = path[at..].find('/') {
            anyhow::ensure!(self.written.get(&path[..at + i]) != Some(&false), "the tree has {path} under a file");
            at += i + 1;
        }
        anyhow::ensure!(self.written.insert(path.to_string(), dir).is_none(), "the tree names {path} twice");
        Ok(())
    }

    pub async fn dir(&mut self, path: &str, mode: u32) -> anyhow::Result<()> {
        self.claim(path, true)?;
        self.dir_entry(path, mode).await
    }

    async fn dir_entry(&mut self, path: &str, mode: u32) -> anyhow::Result<()> {
        let mut h = Self::header(tar::EntryType::Directory, mode, 0);
        self.b.append_data(&mut h, path, std::io::empty())?;
        self.send().await
    }

    /// A file or symlink of `mode` (a symlink's data is its target; a gitlink is a directory).
    pub async fn entry(&mut self, path: &str, mode: Mode, data: &[u8]) -> anyhow::Result<()> {
        // A gitlink is an empty directory: nothing goes under it either.
        self.claim(path, false)?;
        match mode {
            Mode::Gitlink => return self.dir_entry(path, 0o755).await,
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
        self.send().await
    }

    /// A layer's directories, then its files, from the store.
    pub async fn layer(&mut self, src: Src<'_>, layer: &Layer) -> anyhow::Result<()> {
        for d in &layer.dirs {
            self.dir(d, 0o755).await?;
        }
        for (p, (mode, oid)) in &layer.files {
            if *mode == Mode::Gitlink {
                self.entry(p, *mode, &[]).await?;
                continue;
            }
            let data = src.store.get_blob(src.repo, oid).await?.ok_or_else(|| anyhow::anyhow!("blob {oid} missing"))?;
            self.entry(p, *mode, &data).await?;
        }
        Ok(())
    }

    pub async fn finish(mut self) -> anyhow::Result<u64> {
        self.b.finish()?;
        self.send().await?;
        Ok(self.files)
    }

    /// End the stream in an error: whoever reads it fails rather than taking a partial tree.
    pub async fn fail(self, e: &anyhow::Error) {
        let _ = self.tx.send(Err(std::io::Error::other(format!("{e:#}")))).await;
    }
}

/// Send `layer`'s directories and files from `src` down `out` and end it, in an error when the
/// store fails or the tree is one `Store::materialize` refuses.
pub async fn send_files(src: Src<'_>, layer: &Layer, mut out: TarOut) -> anyhow::Result<u64> {
    match out.layer(src, layer).await {
        Ok(()) => out.finish().await,
        Err(e) => {
            out.fail(&e).await;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_parse_strictly() {
        let ok = |names: &[u8]| [b"@d\0/r/a\0@f\0".as_slice(), names, b"@l\0@c\0/r/a/gone\0@o\0@end\0"].concat();
        let l = parse_listing(&ok(b"/r/a/b.txt\0/r/a/new\nline\0"), "/r").unwrap();
        assert_eq!(l.iter().map(|e| (e.path.as_str(), e.kind)).collect::<Vec<_>>(), [("a", Kind::Dir), ("a/b.txt", Kind::File), ("a/gone", Kind::Whiteout), ("a/new\nline", Kind::File)]);
        // Outside the root, not a plain relative path, not UTF-8, cut short, a path twice.
        assert!(parse_listing(&ok(b"/x/a\0"), "/r").is_none());
        assert!(parse_listing(&ok(b"/r/a/../b\0"), "/r").is_none());
        assert!(parse_listing(&ok(b"/r/a/\xff\0"), "/r").is_none());
        assert!(parse_listing(&ok(b"/r/a/b\0")[..20], "/r").is_none());
        assert!(parse_listing(&ok(b"/r/a\0"), "/r").is_none());
    }

    #[tokio::test]
    async fn a_tree_that_names_a_path_twice_or_under_a_file_is_refused() {
        let (mut out, _rx) = tar_pipe();
        out.entry("a", Mode::Regular, b"1").await.unwrap();
        assert!(out.entry("a", Mode::Regular, b"2").await.is_err());
        assert!(out.entry("a/b", Mode::Regular, b"3").await.is_err());
        assert!(out.dir("a", 0o755).await.is_err());
        out.entry("g", Mode::Gitlink, b"").await.unwrap();
        assert!(out.entry("g/x", Mode::Regular, b"4").await.is_err());
        out.dir("d", 0o755).await.unwrap();
        out.entry("d/e", Mode::Regular, b"5").await.unwrap();
    }

    #[test]
    fn whiteouts_never_sit_under_what_the_layer_writes() {
        let oid = Oid::from_bytes(&[0; 20]).unwrap();
        let mut l = Layer::default();
        l.files.insert("a".into(), (Mode::Regular, oid));
        l.files.insert("d/x".into(), (Mode::Regular, oid));
        for w in ["a/b", "c", "c/d", "d", "e"] {
            l.whiteouts.insert(w.into());
        }
        l.tidy();
        assert_eq!(l.whiteouts.iter().map(String::as_str).collect::<Vec<_>>(), ["c", "e"]);
    }
}
