//! Reads: refs, trees, files, history, diffs, git objects for serving fetches, stats.

use crate::far::{self, Far};
use crate::git::{self, Kind, TreeEntry};
use crate::ids::{ChangesetId, Oid};
use crate::model::{FileChange, Mode, Signature};
use crate::path::RepoPath;
use crate::tree::Overlay;
use crate::{Meta, Store, not_found, now_ms};
use bytes::Bytes;
use code_sql::{OptionalExtension, params};
use futures::{StreamExt, TryStreamExt};
use serde::Serialize;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;

/// The most files and folders a checkout has, and the most its files hold together.
const MAX_CHECKOUT_ENTRIES: usize = 1_000_000;
const MAX_CHECKOUT_BYTES: u64 = 8 << 30;

#[derive(Clone, Debug, Serialize)]
pub struct RefInfo {
    /// Full name (`refs/heads/main`).
    pub name: String,
    pub changeset: ChangesetId,
    /// The git commit (derived).
    pub commit: Oid,
    /// Annotated tag object, for tags that have one.
    pub tag: Option<Oid>,
    pub generation: u64,
    pub version: i64,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Submodule,
}

#[derive(Clone, Debug, Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub kind: EntryKind,
    pub mode: Option<Mode>,
    pub oid: Oid,
    /// Blob size in bytes (files and symlinks).
    pub size: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct FileContent {
    pub mode: Mode,
    pub oid: Oid,
    pub data: Bytes,
}

/// A file that may be so long at most ([`Store::read_file_within`]).
#[derive(Clone, Debug)]
pub enum Within {
    File(FileContent),
    /// It's longer: it has so many bytes, and none was read.
    Longer(u64),
    None,
}

impl Within {
    /// The file, where one that's too long is as good as none.
    pub fn file(self) -> Option<FileContent> {
        match self {
            Within::File(f) => Some(f),
            Within::Longer(_) | Within::None => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ChangesetInfo {
    pub id: ChangesetId,
    pub short: String,
    pub parents: Vec<ChangesetId>,
    pub author: Signature,
    pub committer: Signature,
    pub message: String,
    pub summary: String,
    pub generation: u64,
    /// Derived git commit, if derived yet.
    pub git_commit: Option<Oid>,
    pub files: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileDiff {
    pub path: RepoPath,
    pub status: FileStatus,
    pub old_mode: Option<Mode>,
    pub old_oid: Option<Oid>,
    pub new_mode: Option<Mode>,
    pub new_oid: Option<Oid>,
}

#[derive(Clone, Debug, Default)]
pub struct LogQuery {
    /// Only changesets that touch this path (a file, or everything under a directory).
    pub path: Option<String>,
    /// 0 = 100; at most 1000.
    pub limit: usize,
    /// Continue after this changeset (exclusive), as returned last time.
    pub cursor: Option<ChangesetId>,
    /// Only changesets whose author's name or email holds this, in any case.
    pub author: Option<String>,
    /// With `author`: also those whose author's email is one of these (a person's addresses).
    pub author_emails: Vec<String>,
    /// Only changesets whose message holds this, in any case.
    pub text: Option<String>,
    /// Only changesets authored at or after / before this time (unix seconds).
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// `path` is a file: past the changeset that added it, follow it to the file it was renamed
    /// from there (the same bytes and kind deleted in that changeset; `git log --follow`'s exact
    /// renames).
    pub follow: bool,
    /// Read at most this many changesets (0: `LOG_SCAN`, which is also the most).
    pub scan: usize,
}

/// A page of history: the changesets that match, and where the next page starts (the last one
/// read, matching or not: a filter that matches nothing in `LOG_SCAN` changesets still moves on).
pub struct LogPage {
    pub items: Vec<ChangesetInfo>,
    /// With `follow`: the path each item had (in `items`' order).
    pub paths: Vec<String>,
    pub next: Option<ChangesetId>,
    /// With `follow`: the path where the next page goes on (another name once a rename was followed).
    pub next_path: Option<String>,
    /// The changesets this page read (matching or not).
    pub scanned: usize,
    /// With `follow`: the page stopped where the file was added with no file of the same bytes
    /// deleted beside it; these are the deleted files it may have been renamed from with edits
    /// (bytes compared by [`Store::similar_source`], which reads blobs). The page's last item is
    /// that changeset, and `next` follows it.
    pub added: Option<Added>,
}

/// A followed file added in `at` as `blob`, and the files deleted there it may have come from.
pub struct Added {
    pub at: ChangesetId,
    pub blob: Oid,
    pub candidates: Vec<(String, Oid)>,
}

/// What a followed file was in the changeset that added it.
enum Source {
    /// The same bytes, deleted under this name.
    Exact(String),
    /// Deleted files that may be it with edits.
    Similar(Oid, Vec<(String, Oid)>),
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RepoStats {
    pub changesets: u64,
    pub refs: u64,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub landed_total: u64,
    pub landed_24h: u64,
    pub landed_last_hour: u64,
}

/// Changesets scanned per log call when filtering by path.
pub const LOG_SCAN: usize = 20_000;
/// Changesets a page with a filter reads at once: most of them aren't on it.
const FILTERED_AHEAD: usize = 500;
/** Past this many deletes in one changeset, a followed file's rename is looked for among the same name only. */
const RENAME_CANDIDATES: usize = 2_000;
/// Deleted files compared by their bytes when a followed file's rename had edits (git's
/// `diff.renameLimit` is in the same spirit): those of the same name first, then extension.
const SIMILAR_CANDIDATES: usize = 8;
/// Files over this aren't compared for a rename with edits.
const SIMILAR_MAX_BYTES: u64 = 1 << 20;
/// Pairs of added and deleted files compared for renames with edits at most.
const SIMILAR_PAIRS_MAX: usize = 400;
/// Files a diff reads at a time (a changed file is two reads).
const DIFF_READS: usize = 16;

/// How long [`Store::unified_diffs`] compares for: files after that are left out, like large ones.
const DIFF_TIME: std::time::Duration = std::time::Duration::from_secs(10);

/// One file's unified diff. Two sides too different to compare have none, or with `whole` all of the
/// old side removed and all of the new one added. Without `whole` it's in bounded time ([`far`]).
fn patch(d: &FileDiff, old: &[u8], new: &[u8], whole: bool) -> Option<String> {
    if git::is_binary(old) || git::is_binary(new) {
        return Some(format!("Binary files a/{0} and b/{0} differ\n", d.path));
    }
    let (was, now) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    let (was_lines, now_lines): (Vec<&str>, Vec<&str>) = (was.split_inclusive('\n').collect(), now.split_inclusive('\n').collect());
    let far = match whole {
        false => far::compare(&was_lines, &now_lines),
        true if crate::apart::comparable(old, new) => Far::Near,
        true => Far::Over,
    };
    let mut opts = diffy::DiffOptions::new();
    opts.set_original_filename(if d.old_oid.is_some() { format!("a/{}", d.path) } else { "/dev/null".into() });
    opts.set_modified_filename(if d.new_oid.is_some() { format!("b/{}", d.path) } else { "/dev/null".into() });
    let changes = match far {
        Far::Near => return Some(opts.create_patch(&was, &now).to_string()),
        Far::Changes(changes) => changes,
        Far::Over if whole => vec![(0..was_lines.len(), 0..now_lines.len())],
        Far::Over => return None,
    };
    // The names as diffy writes them: quoted where they'd break a line.
    let names = opts.create_patch("", "\n").to_string();
    let names = names.split_once("\n@@ ").map_or("", |(n, _)| n);
    Some(format!("{names}\n{}", far::hunks(&was_lines, &now_lines, &changes)))
}

/// How often each line is in `a`.
fn line_counts(a: &[u8]) -> HashMap<&[u8], u32> {
    let mut have: HashMap<&[u8], u32> = HashMap::new();
    for l in a.split_inclusive(|&c| c == b'\n') {
        *have.entry(l).or_default() += 1;
    }
    have
}

/// The bytes of the lines `a` (its [`line_counts`]) and `b` share (each line counted as often as
/// both have it).
fn shared_bytes(a: &HashMap<&[u8], u32>, b: &[u8]) -> u64 {
    let mut have = a.clone();
    let mut shared = 0;
    for l in b.split_inclusive(|&c| c == b'\n') {
        if let Some(n) = have.get_mut(l).filter(|n| **n > 0) {
            *n -= 1;
            shared += l.len() as u64;
        }
    }
    shared
}

type RefRow = (String, Vec<u8>, Option<Vec<u8>>, i64, i64, i64, Option<Vec<u8>>);

const REF_SELECT: &str = "SELECT r.name, r.cs, r.tag, r.version, r.updated_at, c.generation, g.commit_oid
     FROM refs r JOIN changesets c ON c.repo = r.repo AND c.id = r.cs
     LEFT JOIN cs_git g ON g.repo = r.repo AND g.cs = r.cs";

fn ref_row(r: &code_sql::Row<'_>) -> code_sql::Result<RefRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
}

impl Store {
    pub fn info(&self, repo: &str, id: &ChangesetId) -> anyhow::Result<Option<ChangesetInfo>> {
        let Some(m) = self.meta(repo, id)? else { return Ok(None) };
        let cs = &m.cs;
        Ok(Some(ChangesetInfo {
            id: m.id,
            short: m.id.short(),
            parents: cs.parents.clone(),
            author: cs.author.clone(),
            committer: cs.committer.clone(),
            message: String::from_utf8_lossy(&cs.message).into_owned(),
            summary: cs.summary(),
            generation: m.generation,
            git_commit: self.git_of(repo, id)?.map(|g| g.0),
            files: cs.files.len(),
        }))
    }

    /// Every tag's name (without `refs/tags/`) and changeset: a range of the refs' key, nothing joined
    /// or derived (what a release's `previous` needs, read on every release page).
    pub fn tag_changesets(&self, repo: &str) -> anyhow::Result<Vec<(String, ChangesetId)>> {
        let rows: Vec<(String, Vec<u8>)> =
            self.db.query("SELECT name, cs FROM refs WHERE repo = ? AND name >= 'refs/tags/' AND name < 'refs/tags0'", [repo], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.into_iter().filter_map(|(n, cs)| Some((n.strip_prefix("refs/tags/")?.to_string(), ChangesetId::from_bytes(&cs)?))).collect())
    }

    pub fn refs(&self, repo: &str) -> anyhow::Result<Vec<RefInfo>> {
        let rows: Vec<RefRow> = self.db.query(&format!("{REF_SELECT} WHERE r.repo = ? ORDER BY r.name"), [repo], ref_row)?;
        self.ref_infos(repo, rows)
    }

    /// Only the refs at these changesets (`at`) or with these names (`named`, full: `refs/heads/…`,
    /// `refs/tags/…`), by name: a lookup, never a read of every ref (a repo can have tens of
    /// thousands of tags).
    pub fn refs_matching(&self, repo: &str, at: &[ChangesetId], named: &[String]) -> anyhow::Result<Vec<RefInfo>> {
        use code_sql::ValueRef;
        const CHUNK: usize = 64;
        let mut rows: Vec<RefRow> = Vec::new();
        let cs: Vec<Vec<u8>> = at.iter().map(|c| c.0.to_vec()).collect();
        for (col, values) in [("r.cs", cs.iter().map(|b| ValueRef::Blob(b)).collect::<Vec<_>>()), ("r.name", named.iter().map(|n| ValueRef::Text(n)).collect())] {
            let sql = format!("{REF_SELECT} WHERE r.repo = ? AND {col} IN ({})", vec!["?"; CHUNK].join(", "));
            for chunk in values.chunks(CHUNK) {
                // One statement shape for every chunk: a short one repeats its last value.
                let mut params = vec![ValueRef::Text(repo)];
                params.extend((0..CHUNK).map(|i| chunk[i.min(chunk.len() - 1)]));
                rows.extend(self.db.query(&sql, params.as_slice(), ref_row)?);
            }
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows.dedup_by(|a, b| a.0 == b.0);
        self.ref_infos(repo, rows)
    }

    fn ref_infos(&self, repo: &str, rows: Vec<RefRow>) -> anyhow::Result<Vec<RefInfo>> {
        let mut out = Vec::with_capacity(rows.len());
        for (name, cs, tag, version, updated_at, generation, git) in rows {
            if crate::is_internal_ref(&name) {
                continue;
            }
            let Some(cs) = ChangesetId::from_bytes(&cs) else { continue };
            let generation = generation as u64;
            let commit = match git.and_then(|id| Oid::from_bytes(&id)) {
                Some(commit) => commit,
                None => self.derive_git(repo, &cs)?.0,
            };
            out.push(RefInfo { name, changeset: cs, commit, tag: tag.and_then(|t| Oid::from_bytes(&t)), generation, version, updated_at });
        }
        Ok(out)
    }

    pub(crate) fn root_tree(&self, repo: &str, cs: &ChangesetId) -> anyhow::Result<Oid> {
        self.meta_or_404(repo, cs)?;
        Ok(self.derive_git(repo, cs)?.1)
    }

    /// Directory listing at `path` ("" = root). `None` if it doesn't exist or isn't a directory.
    pub fn list_tree(&self, repo: &str, cs: &ChangesetId, path: &str) -> anyhow::Result<Option<Vec<DirEntry>>> {
        let root = self.root_tree(repo, cs)?;
        let path = path.trim_matches('/');
        let overlay = Overlay::default();
        let tree = if path.is_empty() {
            root
        } else {
            match self.lookup_str(repo, root, path, &overlay)? {
                Some(e) if e.is_tree() => e.oid,
                _ => return Ok(None),
            }
        };
        let entries = self.load_tree(repo, &tree, &overlay)?;
        let blobs: Vec<Oid> = entries.iter().filter(|e| !e.is_tree()).map(|e| e.oid).collect();
        let sizes = self.blob_sizes(repo, &blobs)?;
        let mut out = Vec::with_capacity(entries.len());
        for e in entries.iter() {
            let mode = e.file_mode();
            let kind = match mode {
                None => EntryKind::Dir,
                Some(Mode::Symlink) => EntryKind::Symlink,
                Some(Mode::Gitlink) => EntryKind::Submodule,
                Some(_) => EntryKind::File,
            };
            let size = match kind {
                EntryKind::File | EntryKind::Symlink => sizes.get(&e.oid).copied(),
                _ => None,
            };
            let full = if path.is_empty() { e.name().to_string() } else { format!("{path}/{}", e.name()) };
            out.push(DirEntry { name: e.name().to_string(), path: full, kind, mode, oid: e.oid, size });
        }
        // Directories first, then by name.
        out.sort_by(|a, b| (a.kind != EntryKind::Dir).cmp(&(b.kind != EntryKind::Dir)).then_with(|| a.name.cmp(&b.name)));
        Ok(Some(out))
    }

    /// The names in the directory at `path` ("" = root); `None` if it isn't a directory there.
    /// Reads trees only (no sizes), so asking about many paths costs their directories.
    pub fn names(&self, repo: &str, cs: &ChangesetId, path: &str) -> anyhow::Result<Option<std::collections::BTreeSet<String>>> {
        let overlay = Overlay::default();
        let root = self.root_tree(repo, cs)?;
        let tree = match path {
            "" => root,
            p => match self.lookup_str(repo, root, p, &overlay)? {
                Some(e) if e.is_tree() => e.oid,
                _ => return Ok(None),
            },
        };
        Ok(Some(self.load_tree(repo, &tree, &overlay)?.iter().map(|e| e.name().to_string()).collect()))
    }

    /// Past the folder whose tree is `tree`: the run of folders each holding only a folder (GitHub's
    /// folded `main/java`), at most `depth` deep; none when it holds anything else. Reads trees only.
    pub fn fold_chain(&self, repo: &str, tree: &Oid, depth: usize) -> anyhow::Result<Option<String>> {
        let overlay = Overlay::default();
        let mut at = *tree;
        let mut names: Vec<String> = Vec::new();
        for _ in 0..depth {
            let entries = self.load_tree(repo, &at, &overlay)?;
            match entries.as_slice() {
                [only] if only.is_tree() => {
                    names.push(only.name().to_string());
                    at = only.oid;
                }
                _ => break,
            }
        }
        Ok((!names.is_empty()).then(|| names.join("/")))
    }

    /// How long the record of the folder at `path` is, without reading it. (Those it's in are read.)
    pub fn folder_bytes(&self, repo: &str, cs: &ChangesetId, path: &str) -> anyhow::Result<Option<usize>> {
        let root = self.root_tree(repo, cs)?;
        let path = path.trim_matches('/');
        let oid = if path.is_empty() { Some(root) } else { self.lookup_str(repo, root, path, &Overlay::default())?.filter(|e| e.is_tree()).map(|e| e.oid) };
        let Some(oid) = oid else { return Ok(None) };
        Ok(self.db.query_row("SELECT length(data) FROM trees WHERE repo = ? AND oid = ?", params![repo, &oid.0[..]], |r| r.get::<_, i64>(0)).optional()?.map(|n| n as usize))
    }

    /// The entry at `path` (a file, symlink, submodule or directory).
    pub fn entry(&self, repo: &str, cs: &ChangesetId, path: &str) -> anyhow::Result<Option<TreeEntry>> {
        let root = self.root_tree(repo, cs)?;
        self.lookup_str(repo, root, path.trim_matches('/'), &Overlay::default())
    }

    /// [`Self::read_file`] of one of `max` bytes at most: its size is asked before any of it is read.
    pub async fn read_file_within(&self, repo: &str, cs: &ChangesetId, path: &str, max: u64) -> anyhow::Result<Within> {
        let Some(e) = self.entry(repo, cs, path)? else { return Ok(Within::None) };
        if e.file_mode().is_some_and(|m| m != Mode::Gitlink)
            && let Some(size) = self.blob_size(repo, &e.oid)?.filter(|n| *n > max)
        {
            return Ok(Within::Longer(size));
        }
        Ok(self.read_file(repo, cs, path).await?.map_or(Within::None, Within::File))
    }

    pub async fn read_file(&self, repo: &str, cs: &ChangesetId, path: &str) -> anyhow::Result<Option<FileContent>> {
        let Some(e) = self.entry(repo, cs, path)? else { return Ok(None) };
        let Some(mode) = e.file_mode() else { return Ok(None) };
        if mode == Mode::Gitlink {
            return Ok(Some(FileContent { mode, oid: e.oid, data: Bytes::new() }));
        }
        let data = self.get_blob(repo, &e.oid).await?.ok_or_else(|| anyhow::anyhow!("blob {} missing", e.oid))?;
        Ok(Some(FileContent { mode, oid: e.oid, data }))
    }

    /// First-parent history from `from`, newest first.
    pub fn log(&self, repo: &str, from: &ChangesetId, q: &LogQuery) -> anyhow::Result<Vec<ChangesetInfo>> {
        Ok(self.log_page(repo, from, q)?.items)
    }

    /// First-parent history from `from`, filtered, reading at most `LOG_SCAN` changesets a page.
    pub fn log_page(&self, repo: &str, from: &ChangesetId, q: &LogQuery) -> anyhow::Result<LogPage> {
        let limit = if q.limit == 0 { 100 } else { q.limit.min(1000) };
        let mut cur = match &q.cursor {
            Some(c) => self.meta_or_404(repo, c)?.cs.parents.first().copied(),
            None => Some(*from),
        };
        let mut path = q.path.as_deref().map(|p| p.trim_matches('/').to_string()).filter(|p| !p.is_empty());
        let lower = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
        let (author, text) = (lower(&q.author), lower(&q.text));
        let mut out = Vec::new();
        let mut paths = Vec::new();
        let mut scanned = 0;
        let mut last = None;
        let mut added = None;
        while let Some(id) = cur {
            if added.is_some() {
                break;
            }
            if out.len() >= limit || scanned >= if q.scan == 0 { LOG_SCAN } else { q.scan.min(LOG_SCAN) } {
                break;
            }
            scanned += 1;
            if !self.has_meta(repo, &id) {
                // Without a filter each one read is on the page.
                let ahead = if path.is_some() || author.is_some() || text.is_some() || q.since.is_some() || q.until.is_some() { FILTERED_AHEAD } else { limit - out.len() };
                self.read_line(repo, &id, ahead)?;
            }
            let m = self.meta_or_404(repo, &id)?;
            last = Some(id);
            cur = m.cs.parents.first().copied();
            let here = path.clone();
            if let Some(p) = here.as_deref() {
                if !m.cs.files.keys().any(|f| f.starts_with_dir(p)) {
                    continue;
                }
                if q.follow {
                    match self.renamed_from(repo, &m, p)? {
                        Some(Source::Exact(from)) => path = Some(from),
                        // Its bytes are compared outside (blobs are read asynchronously): the
                        // page ends after this changeset.
                        Some(Source::Similar(blob, candidates)) => added = Some(Added { at: id, blob, candidates }),
                        None => {}
                    }
                }
            }
            let Some(info) = self.info(repo, &id)? else { continue };
            let t = info.author.time();
            let matches = author.as_ref().is_none_or(|a| {
                let email = info.author.email();
                info.author.name().to_lowercase().contains(a) || email.to_lowercase().contains(a) || q.author_emails.iter().any(|e| e.eq_ignore_ascii_case(&email))
            })
                && text.as_ref().is_none_or(|w| info.message.to_lowercase().contains(w))
                && q.since.is_none_or(|s| t >= s)
                && q.until.is_none_or(|u| t < u);
            if matches {
                out.push(info);
                paths.push(here.unwrap_or_default());
            }
        }
        // Where the next page starts: none once the history ran out.
        let next = cur.and(last);
        Ok(LogPage { items: out, paths: if q.follow { paths } else { Vec::new() }, next_path: next.and(path).filter(|_| q.follow), next, added: added.filter(|_| next.is_some()), scanned })
    }

    /// The file `path` was renamed from in changeset `m`: when `m` adds `path` (its first parent
    /// had none) and deletes a file of the same bytes and kind (a regular file, executable or not,
    /// or a symlink), preferring one of the same name. An empty file is never a rename's source.
    /// With none, the regular files it deletes that may be `path` with edits (a few, the same name
    /// first, then the same extension).
    fn renamed_from(&self, repo: &str, m: &Meta, path: &str) -> anyhow::Result<Option<Source>> {
        let Some((_, FileChange::Modify { blob, mode })) = m.cs.files.iter().find(|(f, _)| f.as_str() == path) else { return Ok(None) };
        let kind = |m: Mode| match m {
            Mode::Regular | Mode::Executable => Some(0u8),
            Mode::Symlink => Some(1),
            _ => None,
        };
        let Some(want) = kind(*mode) else { return Ok(None) };
        if *blob == Oid::hash_object("blob", b"") || !m.cs.files.values().any(|c| matches!(c, FileChange::Delete)) {
            return Ok(None);
        }
        let Some(parent) = m.cs.parents.first() else { return Ok(None) };
        let tree = self.root_tree(repo, parent)?;
        let overlay = Overlay::default();
        if self.lookup_str(repo, tree, path, &overlay)?.is_some() {
            return Ok(None);
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        // Each candidate is a tree lookup: in a changeset deleting thousands of files (a vendored
        // tree dropped), only those of the same name are.
        let deletes = m.cs.files.values().filter(|c| matches!(c, FileChange::Delete)).count();
        let ext = |n: &str| n.rsplit_once('.').map(|(_, e)| e.to_string());
        let mut found: Option<String> = None;
        // (rank: 0 the same name, 1 the same extension, 2 any; path; blob)
        let mut similar: Vec<(u8, String, Oid)> = Vec::new();
        for (f, c) in &m.cs.files {
            if !matches!(c, FileChange::Delete) || (deletes > RENAME_CANDIDATES && f.as_str().rsplit('/').next() != Some(name)) {
                continue;
            }
            let Some(old) = self.lookup_str(repo, tree, f.as_str(), &overlay)? else { continue };
            if old.is_tree() || old.file_mode().and_then(kind) != Some(want) {
                continue;
            }
            let old_name = f.as_str().rsplit('/').next().unwrap_or("");
            if old.oid != *blob {
                // A symlink's target isn't compared: only a regular file is renamed with edits.
                if want == 0 {
                    let rank = if old_name == name { 0 } else if ext(old_name).is_some() && ext(old_name) == ext(name) { 1 } else { 2 };
                    similar.push((rank, f.as_str().to_string(), old.oid));
                }
                continue;
            }
            if old_name == name {
                return Ok(Some(Source::Exact(f.as_str().to_string())));
            }
            found.get_or_insert_with(|| f.as_str().to_string());
        }
        if let Some(f) = found {
            return Ok(Some(Source::Exact(f)));
        }
        if similar.is_empty() || want != 0 {
            return Ok(None);
        }
        similar.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Ok(Some(Source::Similar(*blob, similar.into_iter().take(SIMILAR_CANDIDATES).map(|(_, p, o)| (p, o)).collect())))
    }

    /// Which of `candidates` the file `blob` was renamed from with edits ([`Store::similar_pairs`]),
    /// the earlier one on a tie.
    pub async fn similar_source(&self, repo: &str, blob: &Oid, candidates: &[(String, Oid)]) -> anyhow::Result<Option<String>> {
        let oids: Vec<Oid> = candidates.iter().map(|(_, o)| *o).collect();
        Ok(self.similar_pairs(repo, &[*blob], &oids, ()).await?.first().map(|&(_, j)| candidates[j].0.clone()))
    }

    /// Added files (`adds`) that are deleted ones (`dels`) renamed with edits, as `(add, del)`
    /// indexes: pairs sharing at least half of the larger file's lines (git's default similarity),
    /// the most similar first, each file in one pair at most (earlier ones on a tie). Files over
    /// 1 MB, empty or binary ones and ones under half the other's size aren't compared, and neither
    /// is anything past 400 pairs (`adds × dels`; git's `diff.renameLimit` in the same spirit).
    /// `keep` is dropped once the files' bytes are: the comparing goes on when the caller doesn't.
    pub async fn similar_pairs(&self, repo: &str, adds: &[Oid], dels: &[Oid], keep: impl Send + 'static) -> anyhow::Result<Vec<(usize, usize)>> {
        let reads: Vec<_> = self
            .similar_reads(repo, adds, dels)?
            .into_iter()
            .map(|(oid, size)| async move { anyhow::Ok((oid, self.read_blob(repo, &oid, size).await?)) })
            .collect();
        let read: HashMap<Oid, Bytes> = futures::stream::iter(reads).buffer_unordered(DIFF_READS * 2).try_collect().await?;
        let side = |oids: &[Oid]| oids.iter().map(|o| read.get(o).filter(|b| !b.contains(&0)).cloned()).collect::<Vec<_>>();
        let (a, d) = (side(adds), side(dels));
        tokio::task::spawn_blocking(move || {
            // Declared before the files, so dropped after them.
            let _keep = keep;
            let (a, d) = (a, d);
            // (similarity in thousandths, add, del)
            let mut scored = Vec::new();
            for (j, old) in d.iter().enumerate() {
                let Some(old) = old else { continue };
                let lines = line_counts(old);
                for (i, new) in a.iter().enumerate() {
                    let Some(new) = new else { continue };
                    let (o, n) = (old.len() as u64, new.len() as u64);
                    if o * 2 < n || n * 2 < o {
                        continue;
                    }
                    let shared = shared_bytes(&lines, new);
                    if shared * 2 >= o.max(n) {
                        scored.push((shared * 1000 / o.max(n), i, j));
                    }
                }
            }
            scored.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
            let (mut used_a, mut used_d) = (HashSet::new(), HashSet::new());
            scored.into_iter().filter(|&(_, i, j)| used_a.insert(i) && used_d.insert(j)).map(|(_, i, j)| (i, j)).collect()
        })
        .await
        .map_err(Into::into)
    }

    /// The files [`Self::similar_pairs`] reads, with their sizes: none when it compares nothing.
    fn similar_reads(&self, repo: &str, adds: &[Oid], dels: &[Oid]) -> anyhow::Result<HashMap<Oid, u64>> {
        if adds.is_empty() || dels.is_empty() || adds.len() * dels.len() > SIMILAR_PAIRS_MAX {
            return Ok(HashMap::new());
        }
        let ids: Vec<Oid> = adds.iter().chain(dels).copied().collect();
        let mut sizes = self.blob_sizes(repo, &ids)?;
        sizes.retain(|_, size| *size > 0 && *size <= SIMILAR_MAX_BYTES);
        Ok(sizes)
    }

    /// How many bytes [`Self::similar_pairs`] holds while it compares.
    pub fn similar_bytes(&self, repo: &str, adds: &[Oid], dels: &[Oid]) -> anyhow::Result<u64> {
        Ok(self.similar_reads(repo, adds, dels)?.values().sum())
    }

    /// The bytes of both sides of `files`, those over `max` left out: about the most
    /// [`Self::unified_diffs`]' patches can be.
    pub fn diff_bytes(&self, repo: &str, files: &[FileDiff], max: u64) -> anyhow::Result<u64> {
        let ids: Vec<Oid> = files.iter().flat_map(|d| [d.old_oid, d.new_oid]).flatten().collect();
        let sizes = self.blob_sizes(repo, &ids)?;
        Ok(ids.iter().filter_map(|o| sizes.get(o)).filter(|n| **n <= max).sum())
    }

    /// What a changeset changes, relative to its first parent.
    pub fn diff(&self, repo: &str, id: &ChangesetId) -> anyhow::Result<Vec<FileDiff>> {
        let m = self.meta_or_404(repo, id)?;
        let base = match m.cs.parents.first() {
            Some(p) => Some(self.root_tree(repo, p)?),
            None => None,
        };
        let overlay = Overlay::default();
        let mut out = Vec::with_capacity(m.cs.files.len());
        for (path, change) in &m.cs.files {
            let old = match base {
                Some(t) => self.lookup(repo, t, path, &overlay)?.filter(|e| !e.is_tree()),
                None => None,
            };
            let (new_mode, new_oid) = match change {
                FileChange::Modify { blob, mode } => (Some(*mode), Some(*blob)),
                FileChange::Delete => (None, None),
            };
            out.push(file_diff(path.clone(), old.as_ref(), new_mode.zip(new_oid)));
        }
        Ok(out)
    }

    /// Files that differ between two changesets' trees.
    pub fn compare(&self, repo: &str, base: &ChangesetId, head: &ChangesetId) -> anyhow::Result<Vec<FileDiff>> {
        self.compare_trees(repo, Some(self.root_tree(repo, base)?), head, None)
    }

    /// [`compare`](Self::compare), or `None` when what differs takes more than `bytes`
    /// ([`crate::change_bytes`]): it stops there.
    pub fn compare_within(&self, repo: &str, base: &ChangesetId, head: &ChangesetId, bytes: usize) -> anyhow::Result<Option<Vec<FileDiff>>> {
        match self.compare_trees(repo, Some(self.root_tree(repo, base)?), head, Some(bytes)) {
            Ok(diffs) => Ok(Some(diffs)),
            Err(e) if e.is::<crate::tree::Past>() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Every file of a changeset's tree, as added: a compare against the empty tree.
    pub fn compare_to_empty(&self, repo: &str, head: &ChangesetId) -> anyhow::Result<Vec<FileDiff>> {
        self.compare_trees(repo, None, head, None)
    }

    fn compare_trees(&self, repo: &str, base: Option<Oid>, head: &ChangesetId, within: Option<usize>) -> anyhow::Result<Vec<FileDiff>> {
        let b = self.root_tree(repo, head)?;
        Ok(self
            .diff_trees_within(repo, base, Some(b), &Overlay::default(), within)?
            .files
            .into_iter()
            .map(|c| file_diff(c.path, c.old.as_ref(), c.new.as_ref().and_then(|e| e.file_mode().map(|m| (m, e.oid)))))
            .collect())
    }

    /// A unified diff of one file (`Binary files differ` for binary content), whole when its sides
    /// are too different to compare.
    pub async fn unified_diff(&self, repo: &str, d: &FileDiff) -> anyhow::Result<String> {
        let one = self.diffs(repo, std::slice::from_ref(d), u64::MAX, true, ()).await?;
        one.into_iter().next().flatten().ok_or_else(|| anyhow::anyhow!("no diff of {}", d.path))
    }

    /// The unified diff of each of `files`, in their order; `None` for one with a side over `max`
    /// bytes, or too different to compare ([`far`], [`DIFF_TIME`] for all). The files are
    /// read [`DIFF_READS`] at a time (each read is a round trip to object storage) and diffed one by
    /// one off the async threads. Each diff holds a clone of `keep` to its end: it goes on when the
    /// caller doesn't.
    pub async fn unified_diffs(&self, repo: &str, files: &[FileDiff], max: u64, keep: impl Clone + Send + 'static) -> anyhow::Result<Vec<Option<String>>> {
        self.diffs(repo, files, max, false, keep).await
    }

    async fn diffs(&self, repo: &str, files: &[FileDiff], max: u64, whole: bool, keep: impl Clone + Send + 'static) -> anyhow::Result<Vec<Option<String>>> {
        let ids: Vec<Oid> = files.iter().flat_map(|d| [d.old_oid, d.new_oid]).flatten().collect();
        let sizes = self.blob_sizes(repo, &ids)?;
        let reads: Vec<_> = files
            .iter()
            .map(|d| {
                let size = |oid: Option<Oid>| oid.and_then(|o| sizes.get(&o).copied());
                let (old, new) = (size(d.old_oid), size(d.new_oid));
                async move {
                    if old.max(new).is_some_and(|n| n > max) {
                        return Ok(None);
                    }
                    let (old, new) = (self.diff_side(repo, d.old_oid, d.old_mode, old), self.diff_side(repo, d.new_oid, d.new_mode, new));
                    futures::future::try_join(old, new).await.map(Some)
                }
            })
            .collect();
        let mut reads = futures::stream::iter(reads).buffered(DIFF_READS);
        let mut out = Vec::with_capacity(files.len());
        let mut spent = std::time::Duration::ZERO;
        for d in files {
            if spent > DIFF_TIME {
                break;
            }
            let Some(sides) = reads.next().await else { break };
            out.push(match sides? {
                Some((old, new)) => {
                    let (d, keep) = (d.clone(), keep.clone());
                    let made = tokio::task::spawn_blocking(move || {
                        let _keep = keep;
                        let (old, new) = (old, new);
                        let started = std::time::Instant::now();
                        (patch(&d, &old, &new, whole), started.elapsed())
                    });
                    let (made, took) = made.await?;
                    spent += took;
                    made
                }
                None => None,
            });
        }
        out.resize(files.len(), None);
        Ok(out)
    }

    /// One side of a file's diff: its bytes, a submodule's commit in words, or nothing.
    async fn diff_side(&self, repo: &str, oid: Option<Oid>, mode: Option<Mode>, size: Option<u64>) -> anyhow::Result<Bytes> {
        match (oid, mode, size) {
            (Some(o), Some(Mode::Gitlink), _) => Ok(Bytes::from(format!("Subproject commit {o}\n"))),
            (Some(o), Some(_), Some(size)) => self.read_blob(repo, &o, size).await,
            _ => Ok(Bytes::new()),
        }
    }

    /// Write the tree of a changeset into `dir`, which must be new or empty (for checks and
    /// previews). Submodules become empty directories. A revision past a checkout's
    /// limits is refused.
    pub async fn materialize(&self, repo: &str, cs: &ChangesetId, dir: &Path) -> anyhow::Result<u64> {
        let root = self.root_tree(repo, cs)?;
        tokio::fs::create_dir_all(dir).await?;
        let mut stack = vec![(root, dir.to_path_buf())];
        let mut files = 0;
        let (mut written, mut bytes) = (0, 0);
        let overlay = Overlay::default();
        while let Some((tree, at)) = stack.pop() {
            let entries = self.load_tree(repo, &tree, &overlay)?;
            written += entries.len();
            if written > MAX_CHECKOUT_ENTRIES {
                return Err(crate::invalid(format!("this revision has more than {MAX_CHECKOUT_ENTRIES} files and folders: too many to check out")));
            }
            for e in entries.iter() {
                let p = at.join(e.name());
                // Every path is created once into a fresh directory. One that already exists
                // is a duplicate tree entry (pushed trees aren't fsck'ed), and following it
                // could write through a symlink to anywhere on the host.
                if tokio::fs::symlink_metadata(&p).await.is_ok() {
                    anyhow::bail!("duplicate tree entry {:?}", e.name());
                }
                match e.file_mode() {
                    None => {
                        tokio::fs::create_dir(&p).await?;
                        stack.push((e.oid, p));
                    }
                    Some(Mode::Gitlink) => tokio::fs::create_dir(&p).await?,
                    Some(mode) => {
                        let data = self.get_blob(repo, &e.oid).await?.ok_or_else(|| anyhow::anyhow!("blob {} missing", e.oid))?;
                        files += 1;
                        bytes += data.len() as u64;
                        if bytes > MAX_CHECKOUT_BYTES {
                            return Err(crate::invalid(format!("this revision's files are more than {} GiB together: too much to check out", MAX_CHECKOUT_BYTES >> 30)));
                        }
                        if mode == Mode::Symlink {
                            #[cfg(unix)]
                            {
                                let target = String::from_utf8_lossy(&data).into_owned();
                                let _ = tokio::fs::remove_file(&p).await;
                                tokio::fs::symlink(target, &p).await?;
                                continue;
                            }
                        }
                        tokio::fs::write(&p, &data).await?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let perm = if mode == Mode::Executable { 0o755 } else { 0o644 };
                            tokio::fs::set_permissions(&p, std::fs::Permissions::from_mode(perm)).await?;
                        }
                    }
                }
            }
        }
        Ok(files)
    }

    // ── git serving ──

    /// A git object by id: derived commits and trees, stored blobs, raw tags.
    pub async fn git_object(&self, repo: &str, oid: &Oid) -> anyhow::Result<Option<(Kind, Bytes)>> {
        if let Some(data) = self
            .db
            .query_row("SELECT data FROM git_commits WHERE repo = ? AND oid = ?", params![repo, &oid.0[..]], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .optional()?
        {
            return Ok(Some((Kind::Commit, Bytes::from(data))));
        }
        if *oid == crate::EMPTY_TREE {
            return Ok(Some((Kind::Tree, Bytes::new())));
        }
        if let Some(data) = self
            .db
            .query_row("SELECT data FROM trees WHERE repo = ? AND oid = ?", params![repo, &oid.0[..]], |r| r.get::<_, Vec<u8>>(0))
            .optional()?
        {
            return Ok(Some((Kind::Tree, Bytes::from(data))));
        }
        if let Some(b) = self.get_blob(repo, oid).await? {
            return Ok(Some((Kind::Blob, b)));
        }
        self.raw_object(repo, oid)
    }

    /// Does the repo have this git object?
    pub fn has_git_object(&self, repo: &str, oid: &Oid) -> anyhow::Result<bool> {
        Ok(self.changeset_of_git(repo, oid)?.is_some()
            || self.has_tree(repo, oid)?
            || self.has_blob(repo, oid)?
            || self.raw_object(repo, oid)?.is_some())
    }

    /// The objects a client that has `haves` needs to get `wants` (commits or tags): commits
    /// not reachable from any have (a generation-ordered walk), plus, for each, the trees and
    /// blobs its tree adds over its first parent's. Unknown haves are ignored. Commits come
    /// first, newest first.
    pub async fn objects_for_fetch(&self, repo: &str, wants: &[Oid], haves: &[Oid]) -> anyhow::Result<Vec<(Oid, Kind)>> {
        let mut out = Vec::new();
        let mut want_cs = Vec::new();
        for w in wants {
            if let Some(cs) = self.changeset_of_git(repo, w)? {
                want_cs.push(cs);
            } else if let Some((Kind::Tag, _)) = self.raw_object(repo, w)? {
                // Include the tag chain, then its commit.
                let mut cur = *w;
                for _ in 0..16 {
                    match self.raw_object(repo, &cur)? {
                        Some((Kind::Tag, data)) => {
                            out.push((cur, Kind::Tag));
                            let target = data.split(|&b| b == b'\n').find_map(|l| l.strip_prefix(b"object "));
                            let Some(t) = target else { break };
                            cur = std::str::from_utf8(t)?.trim().parse()?;
                        }
                        _ => break,
                    }
                }
                want_cs.push(self.peel_tag(repo, w)?);
            } else {
                return Err(not_found(format!("object {w}")));
            }
        }
        let have_cs: Vec<ChangesetId> = self.changesets_of_git(repo, haves)?.into_values().collect();
        // Paint down in generation order. A node's color is final when it's popped (all its
        // descendants were popped before it). WANT-only nodes are sent; the walk stops once no
        // WANT-only node is queued.
        const WANT: u8 = 1;
        const HAVE: u8 = 2;
        let mut color: HashMap<ChangesetId, u8> = HashMap::new();
        let mut heap: BinaryHeap<(u64, ChangesetId)> = BinaryHeap::new();
        let mut want_only = 0usize;
        // Read at once: more the longer it walks, for as long as they're new to it. (0: one for each that's named.)
        let ahead = std::sync::atomic::AtomicUsize::new(0);
        let paint = |id: ChangesetId, c: u8, heap: &mut BinaryHeap<(u64, ChangesetId)>, color: &mut HashMap<ChangesetId, u8>, want_only: &mut usize| -> anyhow::Result<()> {
            match color.get(&id).copied() {
                None => {
                    color.insert(id, c);
                    let most = ahead.load(Relaxed);
                    if most > 0 && !self.has_meta(repo, &id) {
                        let (read, new) = self.read_line(repo, &id, most)?;
                        ahead.store(if new * 2 > read { (most * 2).min(256) } else { (most / 2).max(1) }, Relaxed);
                    }
                    heap.push((self.meta_or_404(repo, &id)?.generation, id));
                    if c == WANT {
                        *want_only += 1;
                    }
                }
                Some(old) if old | c != old => {
                    color.insert(id, old | c);
                    if old == WANT {
                        *want_only -= 1;
                    }
                }
                Some(_) => {}
            }
            Ok(())
        };
        for id in &have_cs {
            paint(*id, HAVE, &mut heap, &mut color, &mut want_only)?;
        }
        for id in &want_cs {
            paint(*id, WANT, &mut heap, &mut color, &mut want_only)?;
        }
        let mut send: Vec<ChangesetId> = Vec::new();
        ahead.store(8, Relaxed);
        for looked in 1u64.. {
            if want_only == 0 {
                break;
            }
            let Some((_, id)) = heap.pop() else { break };
            if looked % 64 == 0 {
                // Whoever waits for it may have gone: then it ends here.
                tokio::task::yield_now().await;
            }
            let c = color[&id];
            if c == WANT {
                want_only -= 1;
                send.push(id);
            }
            let m = self.meta_or_404(repo, &id)?;
            for p in &m.cs.parents {
                paint(*p, c, &mut heap, &mut color, &mut want_only)?;
            }
        }
        let mut seen = HashSet::new();
        let mut objects = Vec::new();
        let mut trees = Vec::with_capacity(send.len());
        for id in &send {
            let (commit, tree) = self.derive_git(repo, id)?;
            out.push((commit, Kind::Commit));
            trees.push(tree);
        }
        // Trees parents first: `new_objects` skips a tree already seen whole, which is only right
        // once everything in it is sent or had. A folder changed and put back has one tree in two
        // commits, and the later one leaves out what its parent has, trusting the earlier one.
        for (id, tree) in send.iter().zip(trees).rev() {
            let m = self.meta_or_404(repo, id)?;
            let parent_tree = match m.cs.parents.first() {
                Some(p) => Some(self.derive_git(repo, p)?.1),
                None => None,
            };
            self.new_objects(repo, parent_tree, tree, &mut seen, &mut objects)?;
            tokio::task::yield_now().await;
        }
        out.extend(objects);
        Ok(out)
    }

    pub fn stats(&self, repo: &str) -> anyhow::Result<RepoStats> {
        let db = &self.db;
        let count = |sql: &str| -> anyhow::Result<i64> { Ok(db.query_row(sql, [repo], |r| r.get::<_, Option<i64>>(0))?.unwrap_or(0)) };
        let minute = now_ms() / 60_000;
        let since = |m: i64| -> anyhow::Result<i64> {
            Ok(db
                .query_row("SELECT SUM(count) FROM land_stats WHERE repo = ? AND minute >= ?", params![repo, m], |r| {
                    r.get::<_, Option<i64>>(0)
                })?
                .unwrap_or(0))
        };
        Ok(RepoStats {
            changesets: count("SELECT COUNT(*) FROM changesets WHERE repo = ?")? as u64,
            refs: count("SELECT COUNT(*) FROM refs WHERE repo = ?")? as u64,
            blobs: count("SELECT COUNT(*) FROM blobs WHERE repo = ?")? as u64,
            blob_bytes: count("SELECT SUM(size) FROM blobs WHERE repo = ?")? as u64,
            landed_total: count("SELECT SUM(count) FROM land_stats WHERE repo = ?")? as u64,
            landed_24h: since(minute - 24 * 60 + 1)? as u64,
            landed_last_hour: since(minute - 59)? as u64,
        })
    }

    /// Landings per UTC day for the last `days` days, oldest first: `(unix day, count)`.
    pub fn land_daily(&self, repo: &str, days: i64) -> anyhow::Result<Vec<(i64, u64)>> {
        let days = days.clamp(1, 366);
        let today = now_ms() / 86_400_000;
        let rows: HashMap<i64, i64> = self
            .db
            .query(
                "SELECT minute / 1440, SUM(count) FROM land_stats WHERE repo = ? AND minute >= ? GROUP BY minute / 1440",
                params![repo, (today - days + 1) * 1440],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .into_iter()
            .collect();
        Ok(((today - days + 1)..=today).map(|d| (d, rows.get(&d).copied().unwrap_or(0) as u64)).collect())
    }

    /// The land log after `after` (a sequence number), oldest first: every published landing
    /// in every repo, durably, for consumers that must not miss one. Entries older than
    /// [`crate::LAND_LOG_RETENTION_MS`] are pruned.
    pub fn land_log(&self, after: i64, limit: usize) -> anyhow::Result<Vec<(i64, crate::Landed)>> {
        let rows: Vec<(i64, String)> = self.db.query(
            "SELECT seq, record FROM land_log WHERE seq > ? ORDER BY seq LIMIT ?",
            params![after, limit.clamp(1, 10_000) as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        rows.into_iter().map(|(seq, rec)| Ok((seq, serde_json::from_str(&rec)?))).collect()
    }

    /// The newest land log sequence number (0 when empty).
    pub fn land_log_head(&self) -> anyhow::Result<i64> {
        Ok(self.db.query_row("SELECT COALESCE(MAX(seq), 0) FROM land_log", (), |r| r.get(0))?)
    }

    /// Landings per minute for the last `minutes` minutes, oldest first: `(unix minute, count)`.
    pub fn land_rate(&self, repo: &str, minutes: i64) -> anyhow::Result<Vec<(i64, u64)>> {
        let minutes = minutes.clamp(1, 7 * 24 * 60);
        let now = now_ms() / 60_000;
        let rows: HashMap<i64, i64> = self
            .db
            .query("SELECT minute, count FROM land_stats WHERE repo = ? AND minute > ? ORDER BY minute", params![repo, now - minutes], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .into_iter()
            .collect();
        Ok(((now - minutes + 1)..=now).map(|m| (m, rows.get(&m).copied().unwrap_or(0) as u64)).collect())
    }
}

fn file_diff(path: RepoPath, old: Option<&TreeEntry>, new: Option<(Mode, Oid)>) -> FileDiff {
    let old = old.and_then(|e| e.file_mode().map(|m| (m, e.oid)));
    let status = match (&old, &new) {
        (None, _) => FileStatus::Added,
        (_, None) => FileStatus::Deleted,
        _ => FileStatus::Modified,
    };
    FileDiff {
        path,
        status,
        old_mode: old.map(|o| o.0),
        old_oid: old.map(|o| o.1),
        new_mode: new.map(|n| n.0),
        new_oid: new.map(|n| n.1),
    }
}
