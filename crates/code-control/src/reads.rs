//! Reading code: refs, trees (with the last change per entry), files, READMEs, history, diffs,
//! languages and contributors.

use crate::diff_room::{self, Full, ROOM};
use crate::model::RepoRow;
use crate::places::{Asker, Place, SHORTLY, WAITS};
use crate::render::{self, LinkBase};
use crate::service::short_ref;
use crate::{Code, Error, Result, cs_id};
use code_sql::OptionalExtension;
use code_store::{ChangesetId, ChangesetInfo, DirEntry, EntryKind, FileDiff, FileStatus, LogQuery, Store};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// First-parent changesets scanned to find the last change of each tree entry.
const LAST_CHANGE_SCAN: usize = 5_000;
/// So much of a history is read for anybody: a page of it that nothing is left out of is no more. What goes on from there has a place
/// ([`crate::places`]), and looks after every so many whether anybody still waits for it.
pub(crate) const LOOK_FREE: usize = 1_000;
const LOOK_STEP: usize = 1_000;
/// So long a blame goes back at most.
const BLAME_TIME: std::time::Duration = std::time::Duration::from_secs(8);
/// Entries a directory listing finds last changes for.
const LAST_CHANGE_ENTRIES: usize = 200;
/// Tree entries walked to count languages.
const LANGUAGE_WALK: usize = 200_000;
/// Changesets scanned to count contributors.
const CONTRIBUTOR_SCAN: usize = 10_000;
/// Files larger than this get no inline patch.
const MAX_PATCH_BLOB: u64 = 1 << 20;
/// Files in a diff that get patches; the rest are listed without.
const MAX_PATCH_FILES: usize = 300;

/// The most files a changeset may change for blame to look in it for where a file was moved from.
const RENAME_SCAN: usize = 1000;

/// What a compare remembers of where its two revisions meet ([`Code::compare_line`]).
pub(crate) struct CompareLine {
    merge_base: Option<ChangesetId>,
    missing: Option<&'static str>,
    behind: Option<usize>,
    /// Head's own first-parent line, newest first (250 at most).
    ids: Vec<ChangesetId>,
    truncated: bool,
}

/** A file's diff, and the deleted file it was renamed from: the same bytes, or (after
 *  [`Code::similar_renames`]) half its lines kept. */
pub(crate) type Renamed = (FileDiff, Option<FileDiff>);

/// Exact renames (git's at 100% similarity): a deleted file and an added one with the same blob
/// are one move, the added one keeping the deleted one's place. As git pairs them: only the same
/// kind (a file with a file, a symlink with a symlink; never a submodule), the same name first when
/// several deleted files hold those bytes, and never empty files (a repo holds many alike). Each
/// deleted file pairs at most once; order is kept otherwise.
pub(crate) fn renames(diffs: Vec<FileDiff>) -> Vec<Renamed> {
    let empty = code_store::Oid::hash_object("blob", b"");
    let kind = |m: Option<code_store::Mode>| match m {
        Some(code_store::Mode::Regular | code_store::Mode::Executable) => Some(0u8),
        Some(code_store::Mode::Symlink) => Some(1),
        _ => None,
    };
    let base = |d: &FileDiff| d.path.as_str().rsplit('/').next().unwrap_or("").to_string();
    let mut gone: HashMap<(code_store::Oid, u8), Vec<usize>> = HashMap::new();
    for (i, d) in diffs.iter().enumerate() {
        if let (FileStatus::Deleted, Some(o), Some(k)) = (d.status, d.old_oid, kind(d.old_mode))
            && o != empty
        {
            gone.entry((o, k)).or_default().push(i);
        }
    }
    let mut from: HashMap<usize, usize> = HashMap::new();
    let mut taken: HashSet<usize> = HashSet::new();
    for (i, d) in diffs.iter().enumerate() {
        if let (FileStatus::Added, Some(o), Some(k)) = (d.status, d.new_oid, kind(d.new_mode))
            && let Some(left) = gone.get_mut(&(o, k)).filter(|l| !l.is_empty())
        {
            let name = base(d);
            let at = left.iter().position(|&j| base(&diffs[j]) == name).unwrap_or(0);
            let j = left.remove(at);
            from.insert(i, j);
            taken.insert(j);
        }
    }
    let mut slots: Vec<Option<FileDiff>> = diffs.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(slots.len() - taken.len());
    for i in 0..slots.len() {
        if taken.contains(&i) {
            continue;
        }
        let d = slots[i].take().expect("each slot is read once");
        let old = from.get(&i).map(|&j| slots[j].take().expect("a deleted file pairs once"));
        out.push((d, old));
    }
    out
}

/// A compare's changesets at most (`changesets_truncated` past it).
const MAX_COMPARE_CHANGESETS: usize = 250;
/// A compare's files at most (`files_total` counts them all, `files_truncated` says so).
const MAX_COMPARE_FILES: usize = 1000;
/// Changesets touching a file that blame diffs before it stops (and says so).
const BLAME_MAX_CHANGESETS: usize = 2_000;

pub(crate) const SCHEMA: &str = r#"
-- Each repo's last summary ([`Summaries`]), so a node that just started answers a repo's list or
-- page at once and recounts in the background. `head` is hex, `languages` a JSON object of bytes
-- per language, `contributors` a JSON list of lowercase emails.
CREATE TABLE IF NOT EXISTS repo_summaries (
    repo_id TEXT PRIMARY KEY,
    head TEXT NOT NULL,
    languages TEXT NOT NULL,
    contributors TEXT NOT NULL
);
"#;

/// Each repo's newest languages and contributors and the head they're of ([`Code::repo_summary`]).
#[derive(Default)]
pub(crate) struct Summaries {
    /// The summary, and whether a refresh of it is running.
    latest: parking_lot::Mutex<HashMap<String, (Summary, bool)>>,
}

#[derive(Clone)]
pub(crate) struct Summary {
    head: ChangesetId,
    languages: Arc<BTreeMap<String, u64>>,
    contributors: Arc<HashSet<String>>,
}

/// [`Code::last_changes`] under way.
struct LastChanges {
    names: HashSet<String>,
    prefix: String,
    found: HashMap<String, Value>,
    cur: Option<ChangesetId>,
    scanned: usize,
    ahead: code_store::Ahead,
}

impl LastChanges {
    fn done(&self) -> bool {
        self.cur.is_none() || self.found.len() >= self.names.len() || self.scanned >= LAST_CHANGE_SCAN
    }

    /// `most` changesets on.
    fn step(mut self, store: &Store, repo: &str, most: usize) -> anyhow::Result<LastChanges> {
        let end = self.scanned + most;
        while !self.done()
            && self.scanned < end
            && let Some(id) = self.cur
        {
            self.scanned += 1;
            let Some(m) = store.meta(repo, &id)? else {
                self.cur = None;
                break;
            };
            for f in m.cs.files.keys() {
                let Some(rest) = f.as_str().strip_prefix(self.prefix.as_str()) else { continue };
                let name = rest.split('/').next().unwrap_or(rest);
                if self.names.contains(name) && !self.found.contains_key(name) {
                    self.found.insert(name.to_string(), json!({ "changeset": cs_id(&id), "message": m.cs.summary(), "time": m.cs.author.time() }));
                }
            }
            self.cur = store.line_ahead(repo, &id, &mut self.ahead)?;
        }
        Ok(self)
    }
}

enum Lookup {
    Fresh(Summary),
    /// The last summary, and whether this caller starts its refresh.
    Stale(Summary, bool),
    None,
}

/// Repos a node keeps summaries of before it starts over.
const SUMMARIES: usize = 4096;

impl Summaries {
    fn lookup(&self, repo: &str, head: &ChangesetId) -> Lookup {
        let mut m = self.latest.lock();
        match m.get_mut(repo) {
            Some((s, _)) if s.head == *head => Lookup::Fresh(s.clone()),
            Some((s, running)) => {
                let start = !*running;
                *running = true;
                Lookup::Stale(s.clone(), start)
            }
            None => Lookup::None,
        }
    }

    fn refresh(&self, store: &Store, sql: &code_sql::Db, repo: &str, head: ChangesetId) -> anyhow::Result<Summary> {
        let before = self.latest.lock().get(repo).map(|(s, _)| s.clone());
        let done = summarize(store, repo, head, before.as_ref());
        {
            let mut m = self.latest.lock();
            match &done {
                Ok(s) => {
                    if m.len() >= SUMMARIES && !m.contains_key(repo) {
                        m.clear();
                    }
                    m.insert(repo.to_owned(), (s.clone(), false));
                }
                Err(_) => {
                    if let Some((_, running)) = m.get_mut(repo) {
                        *running = false;
                    }
                }
            }
        }
        if let Ok(s) = &done
            && let Err(e) = save(sql, repo, s)
        {
            tracing::warn!(repo, error = %e, "saving a repo's summary");
        }
        done
    }

    /// Take `repo`'s saved summary when this node has none: whether there was one.
    fn load(&self, sql: &code_sql::Db, repo: &str) -> anyhow::Result<bool> {
        let rows: Vec<(String, String, String)> =
            sql.query("SELECT head, languages, contributors FROM repo_summaries WHERE repo_id = ?", [repo], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let Some((head, languages, contributors)) = rows.into_iter().next() else { return Ok(false) };
        let s = Summary { head: head.parse()?, languages: Arc::new(serde_json::from_str(&languages)?), contributors: Arc::new(serde_json::from_str(&contributors)?) };
        let mut m = self.latest.lock();
        if m.len() >= SUMMARIES && !m.contains_key(repo) {
            m.clear();
        }
        m.entry(repo.to_owned()).or_insert((s, false));
        Ok(true)
    }

    /// Forget `repo`'s summary (another node took it over).
    pub(crate) fn forget(&self, repo: &str) {
        self.latest.lock().remove(repo);
    }
}

fn save(sql: &code_sql::Db, repo: &str, s: &Summary) -> anyhow::Result<()> {
    sql.execute(
        "INSERT INTO repo_summaries (repo_id, head, languages, contributors) VALUES (?, ?, ?, ?) \
         ON CONFLICT (repo_id) DO UPDATE SET head = excluded.head, languages = excluded.languages, contributors = excluded.contributors",
        [repo.to_owned(), s.head.hex(), serde_json::to_string(&*s.languages)?, serde_json::to_string(&*s.contributors)?],
    )?;
    Ok(())
}

/// `repo`'s languages at `head`, and its contributors: the first-parent changesets down to the
/// last summary's head joined with that summary's, or the whole first-parent history (at most
/// [`CONTRIBUTOR_SCAN`]) when the last head isn't on it.
fn summarize(store: &Store, repo: &str, head: ChangesetId, before: Option<&Summary>) -> anyhow::Result<Summary> {
    let mut languages: BTreeMap<String, u64> = BTreeMap::new();
    walk(store, repo, &head, LANGUAGE_WALK, |e| {
        let vendored = e.path.split('/').any(|c| matches!(c, "node_modules" | "vendor" | "dist" | "target" | "third_party"));
        if e.kind == EntryKind::File
            && !vendored
            && let Some(lang) = render::language(&e.path)
        {
            *languages.entry(lang.to_string()).or_default() += e.size.unwrap_or(0);
        }
    })?;
    let mut contributors = HashSet::new();
    let mut cur = Some(head);
    let mut scanned = 0;
    while let Some(id) = cur
        && scanned < CONTRIBUTOR_SCAN
    {
        if let Some(b) = before
            && b.head == id
        {
            contributors.extend(b.contributors.iter().cloned());
            break;
        }
        scanned += 1;
        let Some(m) = store.meta(repo, &id)? else { break };
        contributors.insert(m.cs.author.email().to_ascii_lowercase());
        cur = m.cs.parents.first().copied();
    }
    Ok(Summary { head, languages: Arc::new(languages), contributors: Arc::new(contributors) })
}

fn entry_kind(k: EntryKind) -> &'static str {
    match k {
        EntryKind::File => "file",
        EntryKind::Dir => "dir",
        EntryKind::Symlink => "symlink",
        EntryKind::Submodule => "submodule",
    }
}

fn mode_str(e: &DirEntry) -> String {
    match e.mode {
        Some(m) => String::from_utf8_lossy(m.git()).into_owned(),
        None => "040000".into(),
    }
}

pub(crate) fn summary(info: &ChangesetInfo) -> Value {
    with_message(info, &info.message)
}

fn with_message(info: &ChangesetInfo, message: &str) -> Value {
    json!({
        "id": cs_id(&info.id),
        "git_commit": info.git_commit.map(|g| g.hex()),
        "generation": info.generation,
        "parents": info.parents.iter().map(cs_id).collect::<Vec<_>>(),
        "author": info.author,
        "message": message,
        "files_changed": info.files,
    })
}

/// The longest message in a list of commits. A commit's own page has all of it.
const LISTED_MESSAGE: usize = 64 << 10;

/// [`summary`] for a list: a longer message is cut, and says so.
fn listed(info: &ChangesetInfo) -> Value {
    if info.message.len() <= LISTED_MESSAGE {
        return summary(info);
    }
    let mut v = with_message(info, &info.message[..info.message.floor_char_boundary(LISTED_MESSAGE)]);
    v["message_cut"] = json!(true);
    v
}

/// Breadth-first walk of every entry under the root, up to `limit` entries.
pub(crate) fn walk(store: &Store, repo: &str, cs: &ChangesetId, limit: usize, mut f: impl FnMut(&DirEntry)) -> anyhow::Result<bool> {
    let mut queue = VecDeque::from([String::new()]);
    let mut seen = 0usize;
    while let Some(dir) = queue.pop_front() {
        let Some(entries) = store.list_tree(repo, cs, &dir)? else { continue };
        for e in entries {
            seen += 1;
            if seen > limit {
                return Ok(true);
            }
            if e.kind == EntryKind::Dir {
                queue.push_back(e.path.clone());
            }
            f(&e);
        }
    }
    Ok(false)
}

/// Marks what a read answers as an outsider's (`"outside": true`, MCP's lockdown): the answer
/// itself and each item of its `lists`.
pub(crate) fn mark_outside(v: &mut Value, lists: &[&str]) {
    v["outside"] = json!(true);
    for k in lists {
        for item in v[*k].as_array_mut().into_iter().flatten().filter(|i| i.is_object()) {
            item["outside"] = json!(true);
        }
    }
}

impl Code {
    /// Whether what revision `cs` holds may be an outsider's (MCP's lockdown withholds it): someone
    /// who can't push wrote it (`outside_changesets`: what a fork's pull request brought in, an
    /// untrusted change's writes, a queue tip built on one), and it hasn't landed since (a writer
    /// let it onto the default branch). One indexed lookup; a team's own branches and changes
    /// aren't in it. A failed lookup counts as outside.
    pub(crate) async fn outside_at(&self, asker: &Asker, r: &RepoRow, cs: &ChangesetId) -> Result<bool> {
        match self.db.outside_of(&r.id, &[cs_id(cs)]) {
            Ok(set) if set.is_empty() => Ok(false),
            Ok(_) => Ok(self.apart(asker, r, cs).await?.lacks(cs)),
            Err(_) => Ok(true),
        }
    }

    /// `outside_at` for a revision an answer names (`cs_…`), marking the answer and its `lists`. Whether it marked.
    pub(crate) async fn mark_at(&self, asker: &Asker, r: &RepoRow, rev: Option<&str>, v: &mut Value, lists: &[&str]) -> Result<bool> {
        let Some(cs) = rev.and_then(|rev| self.store.resolve(&r.id, rev).ok().flatten()) else { return Ok(false) };
        let outside = self.outside_at(asker, r, &cs).await?;
        if outside {
            mark_outside(v, lists);
        }
        Ok(outside)
    }

    /// Marks the items of `list` that name (`key`) a changeset of a fork's, all in the history of `rev`: only
    /// those off the default branch (a fork's chain runs into landed history).
    pub(crate) async fn mark_listed(&self, asker: &Asker, r: &RepoRow, rev: Option<&str>, v: &mut Value, (list, key): (&str, &str)) -> Result<()> {
        let ids: Vec<String> = v[list].as_array().into_iter().flatten().filter_map(|i| i[key].as_str().map(str::to_string)).collect();
        // One lookup for the list; only a fork's own changesets are checked against the default branch, all at once.
        let theirs = self.db.outside_of(&r.id, &ids).unwrap_or_else(|_| ids.iter().cloned().collect());
        if theirs.is_empty() {
            return Ok(());
        }
        let apart = match rev.and_then(|rev| self.store.resolve(&r.id, rev).ok().flatten()) {
            Some(tip) => Some(self.apart(asker, r, &tip).await?),
            None => None,
        };
        for item in v[list].as_array_mut().into_iter().flatten() {
            let Some(id) = item[key].as_str().filter(|id| theirs.contains(*id)) else { continue };
            let lacks = match (&apart, parse_cs_id(id)) {
                (Some(a), Some(cs)) => a.lacks(&cs),
                _ => true,
            };
            if lacks {
                item["outside"] = json!(true);
            }
        }
        Ok(())
    }
    pub(crate) fn resolve_rev(&self, r: &RepoRow, rev: &str) -> Result<ChangesetId> {
        self.store.resolve(&r.id, rev.trim())?.ok_or_else(|| Error::NotFound(format!("revision {rev}")))
    }

    /// `GET /blame/{rev}/{*path}`: which changeset last changed each line, following first-parent
    /// history (`git blame --first-parent`). Cached per (head, path).
    pub async fn blame_view(&self, asker: &Asker, r: &RepoRow, rev: &str, path: &str) -> Result<Value> {
        let cs = self.resolve_rev(r, rev)?;
        let path = path.trim_matches('/').to_string();
        let key = (r.id.clone(), cs, path.clone());
        if let Some(v) = self.blames.get(&key) {
            let mut v = (*v).clone();
            v["rev"] = json!(rev);
            return Ok(v);
        }
        let _place = self.slow.take(asker, WAITS).await?;
        let until = std::time::Instant::now() + BLAME_TIME;
        let b = self.store.blame(&r.id, &cs, &path, BLAME_MAX_CHANGESETS, until).await?.ok_or_else(|| Error::NotFound(format!("file {path}")))?;
        let mut infos: HashMap<ChangesetId, Value> = HashMap::new();
        let mut ranges = Vec::with_capacity(b.ranges.len());
        for x in &b.ranges {
            if let std::collections::hash_map::Entry::Vacant(e) = infos.entry(x.changeset) {
                let v = match self.store.info(&r.id, &x.changeset)? {
                    Some(i) => {
                        // Where to blame the lines before this changeset: its first parent, where the
                        // file was, or where this changeset moved it from (an exact rename); nowhere
                        // where it added the file.
                        let parent = i.parents.first().copied();
                        let (before, before_path) = match parent {
                            Some(p) if self.store.entry(&r.id, &p, &path)?.is_some_and(|e| e.file_mode().is_some()) => (Some(cs_id(&p)), None),
                            // Looked for only in a changeset of a bounded size (a vendor drop of 50,000
                            // files isn't diffed for every blame that reaches it).
                            Some(p) if self.store.meta(&r.id, &x.changeset)?.is_some_and(|m| m.cs.files.len() <= RENAME_SCAN) => {
                                match renames(self.store.diff(&r.id, &x.changeset)?).into_iter().find(|(d, from)| d.path.as_str() == path && from.is_some()) {
                                    Some((_, Some(from))) => (Some(cs_id(&p)), Some(from.path.as_str().to_string())),
                                    _ => (None, None),
                                }
                            }
                            Some(_) => (None, None),
                            None => (None, None),
                        };
                        json!({
                            "git_commit": i.git_commit.map(|g| g.hex()),
                            "author": i.author,
                            "time": i.author.time(),
                            "message": i.summary,
                            "before": before,
                            "before_path": before_path,
                        })
                    }
                    None => json!({ "git_commit": null, "author": null, "time": null, "message": null, "before": null, "before_path": null }),
                };
                e.insert(v);
            }
            let i = &infos[&x.changeset];
            ranges.push(json!({
                "start": x.start,
                "end": x.end,
                "changeset": cs_id(&x.changeset),
                "git_commit": i["git_commit"],
                "author": i["author"],
                "time": i["time"],
                "message": i["message"],
                "before": i["before"],
                "before_path": i["before_path"],
            }));
        }
        let v = json!({
            "rev": rev,
            "changeset": cs_id(&cs),
            "path": path,
            "lines": b.lines,
            "complete": b.complete,
            "binary": b.binary,
            "ranges": ranges,
        });
        if !b.late {
            self.blames.put(key, Arc::new(v.clone()));
        }
        Ok(v)
    }

    pub fn refs_view(&self, r: &RepoRow) -> Result<Vec<Value>> {
        Ok(self.store.refs(&r.id)?.into_iter().map(|i| ref_json(&i)).collect())
    }

    /// Only the refs at `at` (`cs_…` ids; ones that aren't one match nothing) or with a name
    /// `within` a path starts with at a slash, looked up rather than read whole.
    pub fn refs_view_matching(&self, r: &RepoRow, at: &[&str], within: Option<&str>) -> Result<Vec<Value>> {
        let ids: Vec<ChangesetId> = at.iter().filter_map(|a| parse_cs_id(a)).collect();
        let named: Vec<String> = within
            .map(|w| {
                let segs: Vec<&str> = w.split('/').filter(|s| !s.is_empty()).take(256).collect();
                (1..=segs.len()).flat_map(|k| {
                    let p = segs[..k].join("/");
                    [format!("refs/heads/{p}"), format!("refs/tags/{p}")]
                }).collect()
            })
            .unwrap_or_default();
        // Both asked: the refs at those changesets that are named so (each narrows the other).
        let found = match (at.is_empty(), within.is_none()) {
            (false, false) => self.store.refs_matching(&r.id, &ids, &[])?.into_iter().filter(|i| named.contains(&i.name)).collect(),
            (false, true) => self.store.refs_matching(&r.id, &ids, &[])?,
            _ => self.store.refs_matching(&r.id, &[], &named)?,
        };
        Ok(found.iter().map(ref_json).collect())
    }

    pub async fn tree_view(&self, asker: &Asker, r: &RepoRow, rev: &str, path: &str, fold: bool) -> Result<Value> {
        let cs = self.resolve_rev(r, rev)?;
        let path = path.trim_matches('/');
        let entries = self.store.list_tree(&r.id, &cs, path)?.ok_or_else(|| Error::NotFound(format!("directory {path}")))?;
        let last = if entries.len() <= LAST_CHANGE_ENTRIES { Some(self.last_changes(asker, r, cs, path).await?) } else { None };
        // Why some entries have no last change: a folder too big to look them up, entries older
        // than the history the scan reads, or no place to read so far just now.
        let limit = match &last {
            None if !entries.is_empty() => Some("entries"),
            Some((l, whole)) if entries.iter().any(|e| !l.contains_key(&e.name)) => Some(if *whole { "history" } else { "busy" }),
            _ => None,
        };
        // A folder holding only a folder folds into it (GitHub's `src/main/java`): the path past it,
        // for the first 50 folders, 8 deep, when asked (`fold`: the file table), off the async threads.
        let folds: HashMap<String, String> = if fold {
            let dirs: Vec<(String, code_store::Oid)> = entries.iter().filter(|e| e.kind == EntryKind::Dir).take(50).map(|e| (e.name.clone(), e.oid)).collect();
            let (store, repo) = (self.store.clone(), r.id.clone());
            tokio::task::spawn_blocking(move || -> anyhow::Result<HashMap<String, String>> {
                let mut out = HashMap::new();
                for (name, tree) in dirs {
                    if let Some(f) = store.fold_chain(&repo, &tree, 8)? {
                        out.insert(name, f);
                    }
                }
                Ok(out)
            })
            .await
            .map_err(|e| Error::Internal(e.into()))??
        } else {
            HashMap::new()
        };
        // A submodule's address, from the root's `.gitmodules` (read only when the folder has one).
        let modules = if entries.iter().any(|e| e.kind == EntryKind::Submodule) {
            match self.store.read_file_within(&r.id, &cs, ".gitmodules", 256 << 10).await?.file() {
                Some(f) => render::gitmodules(&String::from_utf8_lossy(&f.data)),
                None => HashMap::new(),
            }
        } else {
            HashMap::new()
        };
        let entries: Vec<Value> = entries
            .iter()
            .map(|e| {
                let mut v = json!({
                    "name": e.name,
                    "path": e.path,
                    "kind": entry_kind(e.kind),
                    "mode": mode_str(e),
                    "size": e.size,
                    "last_change": last.as_ref().and_then(|(l, _)| l.get(&e.name)).cloned(),
                });
                if let Some(f) = folds.get(&e.name) {
                    v["fold"] = json!(f);
                }
                if e.kind == EntryKind::Submodule {
                    let url = modules.get(&e.path).and_then(|u| render::web_url(u).or_else(|| render::relative_url(u, &self.config.web_url, &r.full_name())));
                    // Its page at the pinned commit, as its host writes it (none where roll can't tell).
                    let at = url.as_deref().and_then(|u| render::at_commit(u, &e.oid.hex(), &self.config.web_url));
                    v["submodule"] = json!({ "commit": e.oid.hex(), "url": url, "at": at });
                }
                v
            })
            .collect();
        Ok(json!({ "rev": rev, "changeset": cs_id(&cs), "path": path, "entries": entries, "last_change_limit": limit }))
    }

    /// The newest first-parent changeset touching each entry of `dir` at `cs`, in one pass over
    /// history (bounded; entries older than the scan get no last change). Whether it's all that the scan has: where no place comes free
    /// soon, a page has what was found so far.
    async fn last_changes(&self, asker: &Asker, r: &RepoRow, cs: ChangesetId, dir: &str) -> Result<(Arc<HashMap<String, Value>>, bool)> {
        let key = (r.id.clone(), cs, dir.to_string());
        if let Some(v) = self.last_changes.get(&key) {
            return Ok((v, true));
        }
        let (store, repo, d) = (self.store.clone(), r.id.clone(), dir.to_string());
        let mut look = tokio::task::spawn_blocking(move || -> anyhow::Result<LastChanges> {
            let names = store.list_tree(&repo, &cs, &d)?.unwrap_or_default().into_iter().map(|e| e.name).collect();
            let prefix = if d.is_empty() { String::new() } else { format!("{d}/") };
            LastChanges { names, prefix, found: HashMap::new(), cur: Some(cs), scanned: 0, ahead: Default::default() }.step(&store, &repo, LOOK_FREE)
        })
        .await
        .map_err(|e| Error::Internal(e.into()))??;
        let mut place = None;
        while !look.done() {
            if place.is_none() {
                match self.looks.take(asker, SHORTLY).await {
                    Ok(got) => place = Some(got),
                    Err(_) => return Ok((Arc::new(look.found), false)),
                }
            }
            let (store, repo, held) = (self.store.clone(), r.id.clone(), place.take());
            let (went, held) = tokio::task::spawn_blocking(move || (look.step(&store, &repo, LOOK_STEP), held)).await.map_err(|e| Error::Internal(e.into()))?;
            (look, place) = (went?, held);
        }
        let found = Arc::new(look.found);
        self.last_changes.put(key, found.clone());
        Ok((found, true))
    }

    /// A file, once there's room for it, which is known by its size before any of it is read.
    pub(crate) async fn blob(&self, r: &RepoRow, rev: &str, path: &str, caller: &crate::Caller, ip: Option<std::net::IpAddr>) -> Result<(ChangesetId, code_store::FileContent, Option<crate::files_room::Taken>)> {
        let cs = self.resolve_rev(r, rev)?;
        let missing = || Error::NotFound(format!("file {path}"));
        let e = self.store.entry(&r.id, &cs, path)?.filter(|e| e.file_mode().is_some()).ok_or_else(missing)?;
        let room = self.files.file(caller, ip, self.store.blob_size(&r.id, &e.oid)?.unwrap_or(0)).await?;
        // (Whoever asked may go while it's read: the room is held until that's over.)
        let (store, repo, at) = (self.store.clone(), r.id.clone(), path.to_string());
        let (f, room) = tokio::spawn(async move { (store.read_file(&repo, &cs, &at).await, room) }).await.map_err(|e| Error::Internal(e.into()))?;
        Ok((cs, f?.ok_or_else(missing)?, room))
    }

    /// The README to show at the root of `cs`, in GitHub's order: `.github/`'s, else the root's, else
    /// `docs/`'s.
    pub(crate) fn readme_path(&self, r: &RepoRow, cs: &ChangesetId) -> Result<Option<String>> {
        let root = self.store.list_tree(&r.id, cs, "")?.unwrap_or_default();
        let pick = |entries: &[code_store::DirEntry]| render::pick_readme(entries.iter().filter(|e| e.kind == EntryKind::File).map(|e| e.name.as_str())).map(str::to_string);
        let under = |dir: &str| -> Result<Option<String>> {
            if !root.iter().any(|e| e.kind == EntryKind::Dir && e.name == dir) {
                return Ok(None);
            }
            Ok(pick(&self.store.list_tree(&r.id, cs, dir)?.unwrap_or_default()).map(|name| format!("{dir}/{name}")))
        };
        if let Some(p) = under(".github")? {
            return Ok(Some(p));
        }
        if let Some(name) = pick(&root) {
            return Ok(Some(name));
        }
        under("docs")
    }

    pub async fn readme(&self, r: &RepoRow, rev: &str, path: Option<&str>) -> Result<Value> {
        let rev = rev.trim();
        let cs = self.resolve_rev(r, rev)?;
        let path = match path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
            Some(p) => p.to_string(),
            None => self.readme_path(r, &cs)?.ok_or_else(|| Error::NotFound("README".into()))?,
        };
        let key = (r.id.clone(), cs, format!("{rev}\0{path}"));
        let cached = match self.readmes.get(&key) {
            Some(v) => v,
            None => {
                let mut plain = false;
                let file = match self.file_within(r, &cs, &path, 2 << 20)? {
                    true => self.store.read_file(&r.id, &cs, &path).await?,
                    false => None,
                };
                let v = match file {
                    Some(f) if f.data.len() <= 2 << 20 => {
                        let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("").to_string();
                        let web = format!("{}/{}", self.config.web_url.trim_end_matches('/'), r.full_name());
                        let raw = format!("{}/v1/code/repos/{}", self.config.api_url.trim_end_matches('/'), r.full_name());
                        let (rev, name) = (rev.to_string(), path.clone());
                        let turn = if render::is_markdown(&path) {
                            let turn = ROOM.draw(f.data.len() > diff_room::LONG_README, diff_room::PLAIN).await?;
                            // None came free: its source, this once.
                            plain = turn.is_none();
                            turn
                        } else {
                            None
                        };
                        let html = tokio::task::spawn_blocking(move || {
                            let _turn = turn;
                            let text = String::from_utf8_lossy(&f.data);
                            let base = LinkBase { web: &web, raw: &raw, rev: &rev, dir: &dir };
                            if render::is_markdown(&name) && !plain { render::markdown(&text, &base) } else { render::source(&text) }
                        })
                        .await
                        .map_err(|e| Error::Internal(e.into()))?;
                        Some((path.clone(), html))
                    }
                    _ => None,
                };
                if !plain && v.as_ref().is_none_or(|(_, h)| h.len() <= CACHED_RENDER_MAX) {
                    self.readmes.put(key, v.clone());
                }
                v
            }
        };
        let (path, html) = cached.ok_or_else(|| Error::NotFound(format!("README {path}")))?;
        Ok(json!({ "path": path, "html": html }))
    }

    /// Whether `path` at `cs` is a file of `max` bytes at most, asked before it's read (its size
    /// is the store's record of its blob: nothing is downloaded to say no).
    fn file_within(&self, r: &RepoRow, cs: &ChangesetId, path: &str, max: u64) -> Result<bool> {
        let Some(e) = self.store.entry(&r.id, cs, path)? else { return Ok(false) };
        if e.is_tree() {
            return Ok(false);
        }
        Ok(self.store.blob_size(&r.id, &e.oid)?.is_some_and(|s| s <= max))
    }

    /// A Jupyter notebook's markdown cells rendered as a README's are (its pictures, attached or
    /// beside it, and its math): one entry per cell the dashboard shows, `null` for the others.
    pub async fn notebook(&self, r: &RepoRow, rev: &str, path: &str) -> Result<Value> {
        // The revision as it resolves (` main` is `main`): one cache entry for one notebook.
        let rev = rev.trim();
        let cs = self.resolve_rev(r, rev)?;
        let path = path.trim_matches('/').to_string();
        let key = (r.id.clone(), cs, format!("{rev}\0{path}"));
        let cached = match self.notebooks.get(&key) {
            Some(v) => v,
            None => {
                let file = match self.file_within(r, &cs, &path, NOTEBOOK_MAX_BYTES as u64)? {
                    true => self.store.read_file(&r.id, &cs, &path).await?,
                    false => None,
                };
                let v = match file {
                    Some(f) if f.data.len() <= NOTEBOOK_MAX_BYTES => {
                        let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("").to_string();
                        let web = format!("{}/{}", self.config.web_url.trim_end_matches('/'), r.full_name());
                        let raw = format!("{}/v1/code/repos/{}", self.config.api_url.trim_end_matches('/'), r.full_name());
                        let rev = rev.to_string();
                        let turn = ROOM.draw(f.data.len() > diff_room::LONG_NOTEBOOK, diff_room::READ).await?;
                        let cells = tokio::task::spawn_blocking(move || {
                            let _turn = turn;
                            let base = LinkBase { web: &web, raw: &raw, rev: &rev, dir: &dir };
                            notebook_cells(&f.data, &base)
                        })
                        .await
                        .map_err(|e| Error::Internal(e.into()))?;
                        cells.map(|c| (path.clone(), c.to_string()))
                    }
                    _ => None,
                };
                // A big answer is made again when asked (held, a few would be most of the memory).
                if v.as_ref().is_none_or(|(_, c)| c.len() <= CACHED_RENDER_MAX) {
                    self.notebooks.put(key, v.clone());
                }
                v
            }
        };
        let (path, cells) = cached.ok_or_else(|| Error::NotFound(format!("notebook {path}")))?;
        let cells: Value = serde_json::from_str(&cells).map_err(|e| Error::Internal(e.into()))?;
        Ok(json!({ "path": path, "cells": cells }))
    }

    pub(crate) async fn paths(&self, asker: &Asker, waits: std::time::Duration, r: &RepoRow, rev: &str) -> Result<Value> {
        let cs = self.resolve_rev(r, rev)?;
        let (store, repo, max) = (self.store.clone(), r.id.clone(), self.config.max_paths);
        let place = self.looks.take(asker, waits).await?;
        let (paths, truncated) = tokio::task::spawn_blocking(move || -> anyhow::Result<(Vec<String>, bool)> {
            let _place = place;
            let mut paths = Vec::new();
            let mut more = false;
            let truncated = walk(&store, &repo, &cs, max.saturating_mul(2), |e| {
                if e.kind != EntryKind::Dir {
                    if paths.len() < max {
                        paths.push(e.path.clone());
                    } else {
                        more = true;
                    }
                }
            })?;
            let truncated = truncated || more;
            paths.sort();
            Ok((paths, truncated))
        })
        .await
        .map_err(|e| Error::Internal(e.into()))??;
        Ok(json!({ "changeset": cs_id(&cs), "paths": paths, "truncated": truncated }))
    }

    /// `r`'s languages and contributor count at `head`. Once a repo has a summary, a list or page
    /// never waits on a walk: a newer head answers with the last summary while one computation per
    /// repo works out the new one. A repo that lands often moved its head before most loads, and
    /// each load walked the whole tree and up to [`CONTRIBUTOR_SCAN`] changesets. A node that just
    /// started (every deploy) begins from the summary the last one saved.
    pub(crate) async fn repo_summary(&self, r: &RepoRow, head: &ChangesetId) -> Result<(Arc<BTreeMap<String, u64>>, u64)> {
        let mut lookup = self.summaries.lookup(&r.id, head);
        if let Lookup::None = lookup {
            let (sql, summaries, repo) = (self.db.sql().clone(), self.summaries.clone(), r.id.clone());
            match tokio::task::spawn_blocking(move || summaries.load(&sql, &repo)).await.map_err(|e| Error::Internal(e.into()))? {
                Ok(true) => lookup = self.summaries.lookup(&r.id, head),
                Ok(false) => {}
                Err(e) => tracing::warn!(repo = r.id, error = %e, "reading a repo's saved summary"),
            }
        }
        let s = match lookup {
            Lookup::Fresh(s) => s,
            Lookup::Stale(s, start) => {
                if start {
                    let (store, sql, summaries, repo, head) = (self.store.clone(), self.db.sql().clone(), self.summaries.clone(), r.id.clone(), *head);
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = summaries.refresh(&store, &sql, &repo, head) {
                            tracing::warn!(repo, error = %e, "summarizing a repo");
                        }
                    });
                }
                s
            }
            Lookup::None => {
                let (store, sql, summaries, repo, head) = (self.store.clone(), self.db.sql().clone(), self.summaries.clone(), r.id.clone(), *head);
                tokio::task::spawn_blocking(move || summaries.refresh(&store, &sql, &repo, head)).await.map_err(|e| Error::Internal(e.into()))??
            }
        };
        Ok((s.languages, s.contributors.len() as u64))
    }

    /// A page of history; `filter` holds the author, text and time filters (its path, limit and
    /// cursor are these arguments'). `cursor` is where the next page starts whenever history goes
    /// on: a page shorter than `limit` with a cursor stopped at the read cap (20,000 changesets).
    /// Following a file, a rename with edits is followed too: where the file was added with no
    /// file of the same bytes deleted beside it, the deleted files' bytes are compared
    /// (`Store::similar_source`) and history goes on under the one it came from.
    #[allow(clippy::too_many_arguments)]
    pub async fn log_view(&self, asker: &Asker, r: &RepoRow, rev: Option<&str>, path: Option<&str>, limit: usize, cursor: Option<&str>, filter: LogQuery) -> Result<Value> {
        let from = match rev.filter(|s| !s.is_empty()) {
            Some(rev) => self.resolve_rev(r, rev)?,
            None => match self.head(r)? {
                Some(h) => h,
                None => return Ok(json!({ "items": [], "cursor": null })),
            },
        };
        let cursor = match cursor.filter(|s| !s.is_empty()) {
            Some(c) => Some(self.resolve_rev(r, c)?),
            None => None,
        };
        let limit = if limit == 0 { 50 } else { limit.min(500) };
        let path = path.map(|p| p.trim_matches('/').to_string()).filter(|p| !p.is_empty());
        let mut items = Vec::new();
        let (mut cursor, mut at) = (cursor, path.clone());
        let (mut next, mut next_path);
        // A page reads on past a few renames with edits at most (each a store page of its own),
        // 20,000 changesets in all, a step at a time.
        let (mut scan, mut round) = (code_store::LOG_SCAN, 0);
        let mut place: Option<Place> = None;
        // (The newest of a history as it is are read at once.)
        let looks = path.is_some() || filter.author.is_some() || filter.text.is_some() || filter.since.is_some() || filter.until.is_some();
        loop {
            let free = LOOK_FREE.saturating_sub(code_store::LOG_SCAN - scan);
            let turn = if free > 0 && looks { self.turns.take(asker).await? } else { None };
            if free == 0 && place.is_none() {
                place = Some(self.looks.take(asker, WAITS).await?);
            }
            let step = scan.min(if free > 0 { free } else { LOOK_STEP });
            let q = LogQuery { path: at.clone(), limit: limit - items.len(), cursor, scan: step, ..filter.clone() };
            let (store, repo, held) = (self.store.clone(), r.id.clone(), place.take());
            // The store's reads are synchronous: off the async threads, which keep the place to the step's end.
            let page = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                (store.log_page(&repo, &from, &q), held)
            })
            .await.map_err(|e| Error::Internal(e.into()))?;
            let page = { place = page.1; page.0? };
            let mut paths = page.paths.into_iter();
            items.extend(page.items.into_iter().map(|info| (info, paths.next())));
            (next, next_path) = (page.next, page.next_path);
            scan = scan.saturating_sub(page.scanned);
            let Some(added) = page.added else {
                if items.len() >= limit || next.is_none() || scan == 0 {
                    break;
                }
                cursor = next;
                at = next_path.clone().or(at);
                continue;
            };
            if let Some(from) = self.store.similar_source(&r.id, &added.blob, &added.candidates).await? {
                next_path = Some(from.clone());
                at = Some(from);
            }
            cursor = Some(added.at);
            round += 1;
            if items.len() >= limit || round > SIMILAR_ROUNDS || scan == 0 {
                break;
            }
        }
        // Following a file: each item the file had another name in says it, and so does the cursor.
        let items = items
            .iter()
            .map(|(info, p)| {
                let mut v = listed(info);
                if let Some(p) = p.as_ref().filter(|p| Some(*p) != path.as_ref()) {
                    v["path"] = json!(p);
                }
                v
            })
            .collect::<Vec<_>>();
        let mut v = json!({ "items": items, "cursor": next.as_ref().map(cs_id) });
        if let Some(p) = next_path.filter(|p| Some(p) != path.as_ref()) {
            v["cursor_path"] = json!(p);
        }
        Ok(v)
    }

    /// Renames with edits among what [`renames`] left apart: added and deleted regular files paired
    /// by their bytes (`Store::similar_pairs`, git's 50% similarity), each added one keeping its place.
    /// `full`: when there's no room ([`diff_room`]).
    async fn similar_renames(&self, r: &RepoRow, diffs: Vec<Renamed>, full: Full) -> Result<Vec<Renamed>> {
        let regular = |m: Option<code_store::Mode>| matches!(m, Some(code_store::Mode::Regular | code_store::Mode::Executable));
        let (mut adds, mut dels) = (Vec::new(), Vec::new());
        for (i, (d, from)) in diffs.iter().enumerate() {
            match (d.status, from, d.new_oid, d.old_oid) {
                (FileStatus::Added, None, Some(o), _) if regular(d.new_mode) => adds.push((i, o)),
                (FileStatus::Deleted, None, _, Some(o)) if regular(d.old_mode) => dels.push((i, o)),
                _ => {}
            }
        }
        let a: Vec<_> = adds.iter().map(|&(_, o)| o).collect();
        let d: Vec<_> = dels.iter().map(|&(_, o)| o).collect();
        // The room goes along: the comparing holds it to its end, also when the reader went away.
        let pairs = match ROOM.take(self.store.similar_bytes(&r.id, &a, &d)?, full).await? {
            Some(room) => self.store.similar_pairs(&r.id, &a, &d, room).await?,
            None => Vec::new(),
        };
        if pairs.is_empty() {
            return Ok(diffs);
        }
        let from: HashMap<usize, usize> = pairs.iter().map(|&(i, j)| (adds[i].0, dels[j].0)).collect();
        let taken: HashSet<usize> = from.values().copied().collect();
        let mut slots: Vec<Option<Renamed>> = diffs.into_iter().map(Some).collect();
        let mut out = Vec::with_capacity(slots.len() - taken.len());
        for i in 0..slots.len() {
            if taken.contains(&i) {
                continue;
            }
            let (d, old) = slots[i].take().expect("each slot is read once");
            let old = old.or_else(|| from.get(&i).and_then(|&j| slots[j].take()).map(|(gone, _)| gone));
            out.push((d, old));
        }
        Ok(out)
    }

    /// Each file with its patch. `full`: when there's no room ([`diff_room`]), held until they're all made.
    async fn file_diffs(&self, r: &RepoRow, diffs: Vec<Renamed>, full: Full) -> Result<Vec<Value>> {
        // The same bytes under a new name: nothing to show but the move (and a mode change).
        let same = |d: &FileDiff, from: &Option<FileDiff>| from.as_ref().is_some_and(|f| f.old_oid == d.new_oid);
        let shown: Vec<FileDiff> = diffs
            .iter()
            .take(MAX_PATCH_FILES)
            .filter(|(d, from)| !same(d, from))
            .map(|(d, from)| match from {
                // A rename with edits: the old file's bytes against the new one's, under the new name.
                Some(f) => FileDiff { path: d.path.clone(), status: FileStatus::Modified, old_mode: f.old_mode, old_oid: f.old_oid, new_mode: d.new_mode, new_oid: d.new_oid },
                None => d.clone(),
            })
            .collect();
        let mut patches = match ROOM.take(self.store.diff_bytes(&r.id, &shown, MAX_PATCH_BLOB)?, full).await? {
            Some(room) => self.store.unified_diffs(&r.id, &shown, MAX_PATCH_BLOB, Arc::new(room)).await?,
            None => Vec::new(),
        }
        .into_iter();
        let mut out = Vec::with_capacity(diffs.len());
        for (i, (d, from)) in diffs.iter().enumerate() {
            let m = |m: Option<code_store::Mode>| m.map(|m| String::from_utf8_lossy(m.git()).into_owned());
            if same(d, from) {
                let old = from.as_ref();
                out.push(json!({
                    "path": d.path.as_str(),
                    "old_path": old.map(|f| f.path.as_str()),
                    "change": "renamed",
                    "mode": m(d.new_mode),
                    "old_mode": m(old.and_then(|f| f.old_mode)),
                    "binary": false,
                    "additions": 0,
                    "deletions": 0,
                    "patch": "",
                }));
                continue;
            }
            let old_mode = from.as_ref().map_or(d.old_mode, |f| f.old_mode);
            let patch = if i < MAX_PATCH_FILES { patches.next().flatten() } else { None };
            let binary = patch.as_deref().is_some_and(|p| p.starts_with("Binary files"));
            let (mut additions, mut deletions) = (0u64, 0u64);
            if let Some(p) = patch.as_deref().filter(|_| !binary) {
                // The file headers (`---`, `+++`) come before the first hunk; inside one, a line
                // starting `---` is a removed `--…`.
                for line in p.lines().skip_while(|l| !l.starts_with("@@")) {
                    if line.starts_with('+') {
                        additions += 1;
                    } else if line.starts_with('-') {
                        deletions += 1;
                    }
                }
            }
            out.push(json!({
                "path": d.path.as_str(),
                "old_path": from.as_ref().map(|f| f.path.as_str()),
                "change": if from.is_some() { "renamed" } else { match d.status { FileStatus::Added => "added", FileStatus::Modified => "modified", FileStatus::Deleted => "deleted" } },
                "mode": m(d.new_mode),
                "old_mode": m(old_mode),
                "binary": binary,
                "additions": additions,
                "deletions": deletions,
                "patch": if binary { None } else { patch },
            }));
        }
        Ok(out)
    }

    pub async fn changeset_view(&self, r: &RepoRow, id: &str) -> Result<Value> {
        let cs = self.resolve_rev(r, id)?;
        let mut v = self.changeset_json(r, &cs, diff_room::READ).await?;
        // The change it landed as, where one did (GitHub's "This commit was merged in #12"); a
        // pull request a host merged has no `landed_as`, so its head names it.
        let landed = |sql: &str| -> Result<Option<(i64, String, bool)>> {
            Ok(self.db.sql().query_row(sql, code_sql::params![r.id, cs_id(&cs)], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?)
        };
        let change = match landed("SELECT number, title, trusted FROM changes WHERE repo_id = ? AND landed_as = ? ORDER BY number DESC LIMIT 1")? {
            Some(c) => Some(c),
            None => landed("SELECT number, title, trusted FROM changes WHERE repo_id = ? AND head = ? AND state = 'landed' AND landed_as IS NULL ORDER BY number DESC LIMIT 1")?,
        };
        // An outsider's title (a fork's pull request) is theirs (MCP's lockdown).
        v["change"] = json!(change.map(|(number, title, trusted)| json!({ "number": number, "title": title, "outside": !trusted })));
        Ok(v)
    }

    /// `full`: when the node is busy with other diffs.
    pub(crate) async fn changeset_json(&self, r: &RepoRow, cs: &ChangesetId, full: Full) -> Result<Value> {
        // A commit of very many files takes a turn, held until its answer is made. A long record
        // isn't read before it.
        let (store, repo, id) = (self.store.clone(), r.id.clone(), *cs);
        let bytes = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
            let record = store.record_bytes(&repo, &id)?;
            if record > diff_room::LONG_RECORD {
                return Ok(usize::MAX);
            }
            Ok(store.meta(&repo, &id)?.map_or(0, |m| m.cs.files.keys().map(code_store::change_bytes).sum()))
        })
        .await
        .map_err(|e| Error::Internal(e.into()))??;
        let turn = if bytes > diff_room::LONG { ROOM.turn(bytes, full).await? } else { None };
        // Several reads of the database a file, in turn: off the async threads.
        let (store, repo, id) = (self.store.clone(), r.id.clone(), *cs);
        let (info, diffs, _turn) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            // Make sure the git commit exists, so `git_commit` is never null for API reads.
            store.derive_git(&repo, &id)?;
            Ok((store.info(&repo, &id)?, store.diff(&repo, &id)?, turn))
        })
        .await
        .map_err(|e| Error::Internal(e.into()))??;
        let info = info.ok_or_else(|| Error::NotFound(format!("changeset {cs:?}")))?;
        let files = self.file_diffs(r, self.similar_renames(r, renames(diffs), full).await?, full).await?;
        let mut v = summary(&info);
        v["committer"] = serde_json::to_value(&info.committer).unwrap_or_default();
        v["files"] = Value::Array(files);
        Ok(v)
    }

    /// Where `h` left `b` and head's own line down to it, remembered by the two ids (they never
    /// change): the walk can read 200,000 changesets, and a compare page is read again and again.
    async fn compare_line(&self, asker: &Asker, r: &RepoRow, b: ChangesetId, h: ChangesetId) -> Result<Arc<CompareLine>> {
        let key = (r.id.clone(), b, h);
        if let Some(line) = self.compare_lines.get(&key) {
            return Ok(line);
        }
        // Base on head's first-parent line (a branch against what it was cut from, an older tag):
        // the skip pointers say so at once, and that's where they meet.
        let meeting = if self.store.is_fp_ancestor(&r.id, &b, &h)? {
            None
        } else {
            // Not reviews' limit on head's own commits: a release branch against a main 5,000 ahead is
            // still a compare (its list stops at 250 anyway); only the total bounds the work.
            // (Most are near each other. What goes on from there has a place.)
            let meet = async |most: usize, place: Option<Place>| {
                let (store, repo) = (self.store.clone(), r.id.clone());
                tokio::task::spawn_blocking(move || {
                    let _place = place;
                    store.meet(&repo, &b, &h, most, most)
                })
                .await
                .map_err(|e| Error::Internal(e.into()))?
                .map_err(Error::from)
            };
            let mut met = meet(LOOK_FREE, None).await?;
            if met.too_far {
                met = meet(crate::review::MAX_MEET_VISITS, Some(self.looks.take(asker, WAITS).await?)).await?;
            }
            Some(met)
        };
        let (mb, missing) = match &meeting {
            None => (Some(b), None),
            Some(m) => match crate::review::MergeBase::from(m) {
                crate::review::MergeBase::At(id) => (Some(id), None),
                crate::review::MergeBase::Unrelated => (None, Some("unrelated")),
                crate::review::MergeBase::TooFar => (None, Some("too_far")),
            },
        };
        // Head's own line, newest first, down to the first changeset base has.
        let mut ids = Vec::new();
        let mut truncated = false;
        let mut cur = Some(h);
        while let Some(id) = cur {
            // With no shared history base has none of head's line; a walk that stopped early knows
            // that line only as far as it read.
            let read = meeting.as_ref().map(|m| (m.base.is_none() && !m.too_far, m.a_has(&id)));
            let unknown = missing == Some("too_far") && matches!(read, Some((_, None)));
            let base_has = id == b || Some(id) == mb || matches!(read, Some((false, Some(true))) | Some((false, None)) if !unknown);
            if base_has {
                break;
            }
            if unknown || ids.len() == MAX_COMPARE_CHANGESETS {
                truncated = true;
                break;
            }
            let Some(m) = self.store.meta(&r.id, &id)? else { break };
            cur = m.cs.parents.first().copied();
            ids.push(id);
        }
        let behind = match &meeting {
            None => Some(0),
            Some(m) if m.base.is_some() => Some(m.theirs),
            Some(_) => None,
        };
        let line = Arc::new(CompareLine { merge_base: mb, missing, behind, ids, truncated });
        self.compare_lines.put(key, line.clone());
        Ok(line)
    }

    /// `GET /compare/{base}...{head}` (`three`: what head did since it left base, GitHub's
    /// three-dot compare) or `{base}..{head}` (base's tree against head's). The changesets are
    /// head's first-parent line down to base's history either way. Where the two meet is one walk
    /// down both histories ([`crate::Code::meet`], bounded), off the async runtime.
    pub async fn compare_view(&self, asker: &Asker, r: &RepoRow, base: &str, head: &str, three: bool) -> Result<Value> {
        let (b, h) = (self.resolve_rev(r, base)?, self.resolve_rev(r, head)?);
        let line = self.compare_line(asker, r, b, h).await?;
        let (mb, missing, behind, truncated) = (line.merge_base, line.missing, line.behind, line.truncated);
        let from = if three { mb.unwrap_or(b) } else { b };
        // Up to 250 changesets and every folder that differs, a database read each: off the async threads.
        let (store, repo) = (self.store.clone(), r.id.clone());
        let (changesets, short) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let mut changesets = Vec::with_capacity(line.ids.len());
            for id in &line.ids {
                if let Some(info) = store.info(&repo, id)? {
                    changesets.push(listed(&info));
                }
            }
            Ok((changesets, store.compare_within(&repo, &from, &h, diff_room::LONG)?))
        })
        .await
        .map_err(|e| Error::Internal(e.into()))??;
        // Two trees far apart take every turn, which goes along to the end of the comparing, also when
        // the reader went away.
        let (diffs, _turn) = match short {
            Some(diffs) => (diffs, None),
            None => {
                let turn = ROOM.turn(usize::MAX, diff_room::READ).await?;
                let (store, repo) = (self.store.clone(), r.id.clone());
                tokio::task::spawn_blocking(move || anyhow::Ok((store.compare(&repo, &from, &h)?, turn))).await.map_err(|e| Error::Internal(e.into()))??
            }
        };
        let mut diffs = self.similar_renames(r, renames(diffs), diff_room::READ).await?;
        let total = diffs.len();
        diffs.truncate(MAX_COMPARE_FILES);
        let files = self.file_diffs(r, diffs, diff_room::READ).await?;
        Ok(json!({
            "base": cs_id(&b),
            "head": cs_id(&h),
            "merge_base": mb.map(|m| cs_id(&m)),
            "merge_base_missing": missing,
            // Base's changesets head lacks (all parents'): 0 when base is on head's line; null when unknown.
            "behind": behind,
            "changesets": changesets,
            "changesets_truncated": truncated,
            "files": files,
            "files_total": total,
            "files_truncated": total > MAX_COMPARE_FILES,
        }))
    }
}

fn ref_json(i: &code_store::RefInfo) -> Value {
    json!({ "name": short_ref(&i.name), "changeset": cs_id(&i.changeset), "git": i.commit.hex() })
}

/// A full `cs_…` id (64 hex) as the changeset it names; anything else is none.
pub(crate) fn parse_cs_id(id: &str) -> Option<ChangesetId> {
    let hex = id.strip_prefix("cs_")?;
    if hex.len() != 64 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..32).map(|k| u8::from_str_radix(hex.get(2 * k..2 * k + 2)?, 16).ok()).collect();
    ChangesetId::from_bytes(&bytes?)
}

/// Renames with edits a page of a file's history follows at most (it goes on from its cursor).
const SIMILAR_ROUNDS: usize = 4;

/// A rendered README or notebook bigger than this isn't kept (it's made again when asked).
const CACHED_RENDER_MAX: usize = 256 << 10;

/// A notebook read up to this (its pictures are most of it); the dashboard's limit too.
const NOTEBOOK_MAX_BYTES: usize = 10_000_000;
/// Cells past this aren't shown (the dashboard's `NOTEBOOK_MAX_CELLS`).
const NOTEBOOK_MAX_CELLS: usize = 2000;

/// Each cell the dashboard shows (an object among the first 2,000): a markdown cell's HTML, else
/// null. `None` when it isn't a notebook.
fn notebook_cells(data: &[u8], base: &LinkBase) -> Option<Value> {
    let nb: Value = serde_json::from_slice(data).ok()?;
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    };
    let cells = nb.get("cells")?.as_array()?;
    // What the cells may take, all told; their pictures as much as the notebook holds.
    let mut room = render::Room::new(NOTEBOOK_MAX_BYTES);
    let out: Vec<Value> = cells
        .iter()
        .take(NOTEBOOK_MAX_CELLS)
        .filter(|c| c.is_object())
        .map(|c| {
            if c.get("cell_type").and_then(Value::as_str) != Some("markdown") {
                return Value::Null;
            }
            // `attachments: {"plot.png": {"image/png": "<base64>"}}`: the pictures it holds.
            let mut attachments = render::Attachments::new();
            for (name, kinds) in c.get("attachments").and_then(Value::as_object).into_iter().flatten() {
                for (kind, b64) in kinds.as_object().into_iter().flatten() {
                    let src = format!("data:{kind};base64,{}", text(b64).split_whitespace().collect::<String>());
                    if render::picture(&src) {
                        attachments.insert(name.clone(), src);
                        break;
                    }
                }
            }
            Value::String(render::markdown_with(&text(c.get("source").unwrap_or(&Value::Null)), base, &attachments, &mut room))
        })
        .collect();
    Some(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use code_store::{Mode, Oid, RepoPath};

    /// A list has 64 KiB of a message, whole characters, and says when there's more; a commit's own page has all of it.
    #[test]
    fn a_list_cuts_a_long_message() {
        let who = code_store::Signature::new("Ada", "ada@example.com", 1_790_000_000, 0);
        let info = |message: String| ChangesetInfo { id: ChangesetId([0; 32]), short: String::new(), parents: Vec::new(), author: who.clone(), committer: who.clone(), message, summary: String::new(), generation: 1, git_commit: None, files: 1 };
        let long = info("é".repeat(LISTED_MESSAGE));
        let v = listed(&long);
        assert_eq!((v["message"].as_str().unwrap().len(), v["message_cut"].as_bool()), (LISTED_MESSAGE, Some(true)));
        assert_eq!(listed(&info(format!("a{}", "é".repeat(LISTED_MESSAGE))))["message"].as_str().unwrap().len(), LISTED_MESSAGE - 1);
        assert_eq!(summary(&long)["message"], long.message);
        assert_eq!(listed(&info("short".into())), summary(&info("short".into())));
    }

    fn diff(path: &str, status: FileStatus, mode: Mode, content: &[u8]) -> FileDiff {
        let (oid, m) = (Some(Oid::hash_object("blob", content)), Some(mode));
        match status {
            FileStatus::Deleted => FileDiff { path: RepoPath::new(path).unwrap(), status, old_mode: m, old_oid: oid, new_mode: None, new_oid: None },
            _ => FileDiff { path: RepoPath::new(path).unwrap(), status, old_mode: None, old_oid: None, new_mode: m, new_oid: oid },
        }
    }

    /// Pairs as git does: the same name first, the same kind only, never empty files.
    #[test]
    fn renames_pair_as_git_does() {
        use FileStatus::{Added, Deleted};
        let pairs = |ds: Vec<FileDiff>| -> Vec<(String, Option<String>)> {
            renames(ds).into_iter().map(|(d, f)| (d.path.as_str().to_string(), f.map(|f| f.path.as_str().to_string()))).collect()
        };
        let same = vec![
            diff("a/x.txt", Deleted, Mode::Regular, b"same"),
            diff("b/LICENSE", Deleted, Mode::Regular, b"same"),
            diff("c/LICENSE", Added, Mode::Regular, b"same"),
            diff("d/x.txt", Added, Mode::Executable, b"same"),
        ];
        assert_eq!(pairs(same), [("c/LICENSE".into(), Some("b/LICENSE".into())), ("d/x.txt".into(), Some("a/x.txt".into()))]);
        let kinds = vec![diff("link", Deleted, Mode::Symlink, b"target"), diff("file", Added, Mode::Regular, b"target")];
        assert_eq!(pairs(kinds), [("link".into(), None), ("file".into(), None)]);
        let empty = vec![diff("a/__init__.py", Deleted, Mode::Regular, b""), diff("b/__init__.py", Added, Mode::Regular, b"")];
        assert_eq!(pairs(empty).iter().filter(|(_, f)| f.is_some()).count(), 0);
    }
}
