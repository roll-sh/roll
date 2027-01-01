//! A fresh clone has no negative tips. Read the already derived commit graph in pages,
//! then walk only the requested roots, one breadth of unique trees at a time. On Postgres
//! this avoids a round trip for every parent, directory and object in the pack.

use crate::{ChangesetId, EMPTY_TREE, LINE_BYTES, Kind, Mode, Oid, Store, git};
use bytes::Bytes;
use code_sql::{
    ValueRef::{Blob, Int, Text},
    params,
};
use futures::StreamExt;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

pub(crate) type CloneKey = (String, Vec<Oid>, Option<u32>, bool, Files);

/// What a plan is made for hears how far it is, between lookups, and ends it by an error: `rows` more were looked at, and it holds so
/// many bytes now.
pub trait Watch: Send + Sync {
    fn step(&self, rows: usize, holds: usize) -> futures::future::BoxFuture<'_, anyhow::Result<()>>;

    /// It turned out to be one that takes long. (It may hear so again.)
    fn is_long(&self) {}
}

/// How many commits to read from one that isn't there yet: twice as many as the line had that ends before it, and one alone where no line
/// does. So a long line is read in long steps, and a short branch beside it doesn't read what the long one has.
pub struct Ahead<T = ChangesetId>(HashMap<T, usize>);

impl<T> Default for Ahead<T> {
    fn default() -> Ahead<T> {
        Ahead(HashMap::new())
    }
}

impl<T: Copy + Eq + std::hash::Hash> Ahead<T> {
    pub fn from(&mut self, id: &T) -> usize {
        self.0.remove(id).unwrap_or(1)
    }

    /// A line was read when `most` were asked for: the first `parents` of its commits, of which those before its end are `known`.
    pub fn after(&mut self, most: usize, parents: Vec<T>, known: impl Fn(&T) -> bool) {
        self.0.extend(parents.into_iter().filter(|p| !known(p)).map(|p| (p, (most * 2).min(PAGE))));
    }

    pub fn bytes(&self) -> usize {
        self.0.capacity() * 8 / 7 * (size_of::<(T, usize)>() + 1)
    }
}

/// Nobody counts.
impl Watch for () {
    fn step(&self, _: usize, _: usize) -> futures::future::BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async {
            tokio::task::yield_now().await;
            Ok(())
        })
    }
}

/// About what a list, a set and a map take.
fn list<T>(l: &Vec<T>) -> usize {
    l.capacity() * size_of::<T>()
}

pub(crate) fn set<T>(s: &HashSet<T>) -> usize {
    s.capacity() * 8 / 7 * (size_of::<T>() + 1)
}

/// Commits that were read: each its place in the map, and its parents.
fn graph_bytes(graph: &HashMap<Oid, (Oid, Vec<Oid>)>) -> usize {
    graph.capacity() * 8 / 7 * (size_of::<(Oid, (Oid, Vec<Oid>))>() + 1) + graph.len() * 32
}

/// How much of the repo a clone has.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    /// So many commits from each tip.
    pub depth: Option<u32>,
    pub trees: bool,
    pub files: Files,
    /// For packs that are made ahead: no plan at all of more objects than this, nor of the whole history of a repo with more commits than
    /// [`Part::by_pages`], of which nothing is read then.
    pub most: Option<usize>,
    /// If the repo has no more commits than this, a whole history is read by pages of all of them. A larger one is read by lines, from the
    /// tips on; if it has up to eight times as many, by pages too once a sixteenth of them was read: a small branch reads only its own.
    pub by_pages: usize,
}

/// A history of more commits than this, one after the other, takes long to plan: four to eight seconds where each question takes some four
/// milliseconds and nobody else needs the database, and more beside others. Without folders, one of four times as many does.
pub const LONG_HISTORY: u64 = 50_000;
/// So many of a clone's tips are looked at for that. (The branches come first, and a repo that has one this long has it early on.)
const TIPS: usize = 2 * PAGE;

/// [`Part::by_pages`], unless it's set.
pub const BY_PAGES: usize = 250_000;

impl Part {
    /// All of it, if it has no more than `most` objects and [`BY_PAGES`] commits.
    pub fn whole(most: usize) -> Part {
        Part { depth: None, trees: true, files: Files::All, most: Some(most), by_pages: BY_PAGES }
    }
}

/// The files a clone has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Files {
    All,
    None,
    /// Those of so many bytes at most.
    UpTo(u64),
}

const PAGE: usize = 256;
/// A folder of more bytes isn't read together with others.
const LARGE: usize = 64 << 10;

#[derive(Default)]
pub struct ClonePlan {
    pub objects: Vec<Oid>,
    pub shallow: Vec<Oid>,
    /// Commits and trees precede the blobs.
    pub blob_start: usize,
}

/// A changeset, `first`, and those before it by first parents: `line (n, before, id, data)`, the next to come by its `id` and what's known
/// of it (its `data`, null if it isn't there). A record begins with its version, how many parents it has (a byte: 32 at most) and the first
/// one's id ([`crate::Changeset::encode`]). Whoever asks takes from other tables by a commit's key, in a subquery of its own, as this does:
/// written as a join, a database may begin at the other end, with all of the repo's commits.
fn line_from(first: &str) -> String {
    format!(
        "WITH RECURSIVE line (n, before, id, data) AS (
           SELECT 1, 0, {first}
           UNION ALL
           SELECT line.n + 1, line.before + length(line.data), substr(line.data, 3, 32), (SELECT c.data FROM changesets c WHERE c.repo = ? AND c.id = substr(line.data, 3, 32))
           FROM line WHERE line.n < ? AND line.before + length(line.data) < ? AND substr(line.data, 2, 1) <> ?
         )"
    )
}

/// [`Store::commit_lines`]'s question, of `n` lines.
fn lines_of_commits(n: usize) -> String {
    let marks = vec!["?"; n].join(",");
    let line = line_from(&format!("k.cs, (SELECT c.data FROM changesets c WHERE c.repo = ? AND c.id = k.cs) FROM git_commits k WHERE k.repo = ? AND k.oid IN ({marks})"));
    format!(
        "{line}, named (oid) AS MATERIALIZED (
           SELECT (SELECT g.commit_oid FROM cs_git g WHERE g.repo = ? AND g.cs = line.id) FROM line WHERE line.data IS NOT NULL
         )
         SELECT oid, (SELECT k.data FROM git_commits k WHERE k.repo = ? AND k.oid = named.oid) FROM named WHERE oid IS NOT NULL"
    )
}

/// [`Store::takes_long`]'s question, of `n` commits.
fn histories(n: usize) -> String {
    let marks = vec!["?"; n].join(",");
    format!("SELECT (SELECT c.generation FROM changesets c WHERE c.repo = ? AND c.id = k.cs) FROM git_commits k WHERE k.repo = ? AND k.oid IN ({marks})")
}

/// [`Store::read_line`]'s question.
pub(crate) fn line_of_changesets() -> String {
    let line = line_from("c.id, c.data FROM changesets c WHERE c.repo = ? AND c.id = ?");
    let of = |table: &str, key: &str, column: &str| format!("(SELECT x.{column} FROM {table} x WHERE x.repo = ? AND x.{key} = line.id)");
    format!(
        "{line} SELECT line.id, {}, {}, {}, line.data, {}, {} FROM line WHERE line.data IS NOT NULL",
        of("changesets", "id", "generation"),
        of("changesets", "id", "depth"),
        of("changesets", "id", "skip"),
        of("cs_git", "cs", "commit_oid"),
        of("cs_git", "cs", "tree_oid")
    )
}

impl Store {
    pub(crate) fn git_rows<T: code_sql::FromValue>(&self, repo: &str, ids: &[Oid], table: &str, field: &str) -> anyhow::Result<HashMap<Oid, T>> {
        let mut rows = HashMap::new();
        for page in ids.chunks(PAGE) {
            let args = std::iter::once(Text(repo)).chain(page.iter().map(|o| Blob(&o.0))).collect::<Vec<_>>();
            let marks = vec!["?"; page.len()].join(",");
            let sql = format!("SELECT oid, {field} FROM {table} WHERE repo = ? AND oid IN ({marks})");
            for (id, data) in self.db.query(&sql, args, |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, T>(1)?)))? {
                rows.insert(Oid::from_bytes(&id).ok_or_else(|| anyhow::anyhow!("invalid git oid"))?, data);
            }
        }
        Ok(rows)
    }

    /// The sizes of those of `ids` that are the repo's blobs, a page of them a round trip.
    pub fn blob_sizes(&self, repo: &str, ids: &[Oid]) -> anyhow::Result<HashMap<Oid, u64>> {
        Ok(self.git_rows::<i64>(repo, ids, "blobs", "size")?.into_iter().map(|(o, n)| (o, n as u64)).collect())
    }

    /// What those of `ids` are that the repo has, a page of them a round trip.
    pub fn object_kinds(&self, repo: &str, ids: &[Oid]) -> anyhow::Result<HashMap<Oid, Kind>> {
        let mut kinds: HashMap<Oid, Kind> = ids.iter().filter(|id| **id == EMPTY_TREE).map(|id| (*id, Kind::Tree)).collect();
        let missing = |kinds: &HashMap<Oid, Kind>| ids.iter().copied().filter(|id| !kinds.contains_key(id)).collect::<Vec<_>>();
        // (Commits first: they're what a client says it has.)
        for (table, kind) in [("git_commits", Kind::Commit), ("trees", Kind::Tree), ("blobs", Kind::Blob)] {
            kinds.extend(self.git_rows::<Vec<u8>>(repo, &missing(&kinds), table, "oid")?.into_keys().map(|id| (id, kind)));
        }
        for (id, kind) in self.git_rows::<i64>(repo, &missing(&kinds), "git_raw", "kind")? {
            kinds.insert(id, Kind::from_code(kind).ok_or_else(|| anyhow::anyhow!("invalid git kind"))?);
        }
        Ok(kinds)
    }

    /// Commit `id` as git has it, and up to `most` with those before it by first parents: one round trip, and a walk that needs them has
    /// them all. None if it's no commit of the repo's.
    pub fn commit_line(&self, repo: &str, id: &Oid, most: usize) -> anyhow::Result<Vec<(Oid, Bytes)>> {
        self.commit_lines(repo, &[*id], most)
    }

    /// The same from each of `ids`, in one question; what two lines share comes with both.
    fn commit_lines(&self, repo: &str, ids: &[Oid], most: usize) -> anyhow::Result<Vec<(Oid, Bytes)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let bytes = LINE_BYTES / ids.len();
        let mut args = vec![Text(repo), Text(repo)];
        args.extend(ids.iter().map(|id| Blob(&id.0)));
        args.extend([Text(repo), Int(most as i64), Int(bytes as i64), Blob(&[0]), Text(repo), Text(repo)]);
        let rows = self.db.query(&lines_of_commits(ids.len()), args, |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)))?;
        let mut line: Vec<(Oid, Bytes)> = rows.into_iter().filter_map(|(id, data)| Some((Oid::from_bytes(&id)?, Bytes::from(data?)))).collect();
        // (Two commits of git's can be one changeset: then the line has the other one.)
        let has: HashSet<Oid> = line.iter().map(|(o, _)| *o).collect();
        let other: Vec<Oid> = ids.iter().copied().filter(|id| !has.contains(id)).collect();
        line.extend(self.git_rows::<Vec<u8>>(repo, &other, "git_commits", "data")?.into_iter().map(|(o, d)| (o, Bytes::from(d))));
        Ok(line)
    }

    /// How many commits the repo has, counted up to `most`.
    fn commits_up_to(&self, repo: &str, most: usize) -> anyhow::Result<usize> {
        let n: i64 = self.db.query_row("SELECT count(*) FROM (SELECT 1 FROM git_commits WHERE repo = ? LIMIT ?) AS c", params![repo, most as i64], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Those of `ids` that are folders of the repo's, as git has them, as long as all of them together have no more than `most` bytes.
    pub fn trees(&self, repo: &str, ids: &[Oid], most: u64) -> anyhow::Result<HashMap<Oid, Bytes>> {
        let mut trees = HashMap::from([(EMPTY_TREE, Bytes::new())]);
        let mut left = most;
        for page in ids.chunks(PAGE) {
            let sizes = self.git_rows::<i64>(repo, page, "trees", "length(data)")?;
            let fit: Vec<Oid> = page.iter().copied().filter(|id| sizes.get(id).is_some_and(|n| left.checked_sub(*n as u64).map(|l| left = l).is_some())).collect();
            trees.extend(self.git_rows::<Vec<u8>>(repo, &fit, "trees", "data")?.into_iter().map(|(id, data)| (id, Bytes::from(data))));
        }
        Ok(trees)
    }

    /// Commits that a branch at `tip` was at before, by first parents: the last [`PAGE`] of them, and one for each distance twice as far.
    /// Whoever has the branch from a while ago has one of them that isn't much older.
    pub fn passed(&self, repo: &str, tip: &ChangesetId) -> anyhow::Result<Vec<Oid>> {
        let Some((commit, _)) = self.git_of(repo, tip)? else { return Ok(Vec::new()) };
        let mut passed: Vec<Oid> = self.commit_line(repo, &commit, PAGE)?.into_iter().map(|(id, _)| id).filter(|id| *id != commit).collect();
        let lookup = |id: &ChangesetId| self.meta_or_404(repo, id);
        let mut at = lookup(tip)?;
        let depth = at.depth;
        let mut far = PAGE as u64;
        while far <= depth {
            // (Always the same ones as the branch goes on, until it's twice as far.)
            let Some(older) = self.fp_ancestor_at(repo, at, (depth - far) / far * far, &lookup)? else { break };
            passed.extend(self.git_of(repo, &older.id)?.map(|(id, _)| id));
            at = older;
            far *= 2;
        }
        Ok(passed)
    }

    /// The changesets of those of `commits` that the repo has.
    pub(crate) fn changesets_of_git(&self, repo: &str, commits: &[Oid]) -> anyhow::Result<HashMap<Oid, ChangesetId>> {
        let rows = self.git_rows::<Vec<u8>>(repo, commits, "git_commits", "cs")?;
        Ok(rows.into_iter().filter_map(|(id, cs)| Some((id, ChangesetId::from_bytes(&cs)?))).collect())
    }

    /// Fetch membership, inline data and blob sizes in one round trip per page.
    /// No object-storage request is made for an id outside the repo.
    pub async fn git_objects(&self, repo: &str, ids: &[Oid], limit: Option<u64>) -> anyhow::Result<Vec<Option<(Kind, Bytes)>>> {
        let mut found = HashMap::new();
        for page in ids.chunks(PAGE) {
            let marks = vec!["?"; page.len()].join(",");
            let mut args = Vec::new();
            for _ in 0..4 {
                args.push(Text(repo));
                args.extend(page.iter().map(|o| Blob(&o.0)));
            }
            let sql = format!(
                "SELECT oid, 1, data, 0 FROM git_commits WHERE repo = ? AND oid IN ({marks})
                 UNION ALL SELECT oid, 2, data, 0 FROM trees WHERE repo = ? AND oid IN ({marks})
                 UNION ALL SELECT oid, 3, NULL, size FROM blobs WHERE repo = ? AND oid IN ({marks})
                 UNION ALL SELECT oid, kind, data, 0 FROM git_raw WHERE repo = ? AND oid IN ({marks})"
            );
            for (id, kind, data, size) in self.db.query(&sql, args, |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<Vec<u8>>>(2)?, r.get::<_, i64>(3)?))
            })? {
                let id = Oid::from_bytes(&id).ok_or_else(|| anyhow::anyhow!("invalid git oid"))?;
                let kind = Kind::from_code(kind).ok_or_else(|| anyhow::anyhow!("invalid git kind"))?;
                found.insert(id, (kind, data.map(Bytes::from), size as u64));
            }
        }
        found.insert(EMPTY_TREE, (Kind::Tree, Some(Bytes::new()), 0));
        // An ordinary read must make progress on a large object. Read it
        // alone, even if a run of small objects made the next batch long.
        let mut left = limit.unwrap_or(8 << 20);
        let count = ids.iter().take_while(|id| {
            let n = found.get(*id).map_or(0, |(_, data, size)| data.as_ref().map_or(*size, |b| b.len() as u64));
            if n > left { return false; }
            left -= n;
            true
        }).count();
        let count = if limit.is_none() && !ids.is_empty() { count.max(1) } else { count };
        let reads = futures::stream::iter(ids[..count].iter().copied().map(|id| {
            let row = found.get(&id).cloned();
            async move {
                match row {
                    Some((kind, Some(data), _)) => Ok(Some((kind, data))),
                    Some((Kind::Blob, None, size)) => Ok(Some((Kind::Blob, self.read_blob(repo, &id, size).await?))),
                    _ => Ok(None),
                }
            }
        }));
        reads.buffered(32).collect::<Vec<_>>().await.into_iter().collect()
    }

    /// The offline packer can read the next page while feeding Git. Size batches
    /// from stored lengths, never from an average or a peer's declaration.
    pub fn git_batches<'a>(&'a self, repo: &'a str, ids: &'a [Oid])
        -> futures::stream::BoxStream<'a, anyhow::Result<Vec<(Kind, Bytes)>>>
    {
        let groups = futures::stream::iter(ids.chunks(PAGE)).map(move |page| {
            let mut sizes = self.git_rows::<i64>(repo, page, "blobs", "size")?;
            for table in ["trees", "git_commits", "git_raw"] {
                let missing: Vec<_> = page.iter().copied().filter(|o| !sizes.contains_key(o)).collect();
                sizes.extend(self.git_rows::<i64>(repo, &missing, table, "length(data)")?);
            }
            sizes.insert(EMPTY_TREE, 0);
            let mut groups = Vec::new();
            let (mut start, mut bytes) = (0, 0);
            for (i, id) in page.iter().enumerate() {
                let size = *sizes.get(id).ok_or_else(|| anyhow::anyhow!("missing object {id}"))?;
                anyhow::ensure!((0..=100 << 20).contains(&size), "object too large for offline pack");
                if i > start && bytes + size > 8 << 20 {
                    groups.push(page[start..i].to_vec());
                    start = i;
                    bytes = 0;
                }
                bytes += size;
            }
            groups.push(page[start..].to_vec());
            anyhow::Ok(groups)
        });
        groups.flat_map(|result| futures::stream::iter(match result {
            Ok(groups) => groups.into_iter().map(Ok).collect::<Vec<_>>(),
            Err(e) => vec![Err(e)],
        })).map(move |group| async move {
            self.git_objects(repo, &group?, None).await?.into_iter()
                .map(|o| o.ok_or_else(|| anyhow::anyhow!("missing git object"))).collect()
        }).buffered(2).boxed()
    }

    /// What a plan is kept by. Git may repeat HEAD and enumerate branch tips in a different order from the owner that warmed this plan. Both
    /// walks have the same closure.
    fn clone_key(repo: &str, wants: &[Oid], part: Part) -> CloneKey {
        let mut tips = wants.to_vec();
        if tips.len() <= 4096 {
            tips.sort_unstable();
            tips.dedup();
        }
        (repo.to_owned(), tips, part.depth, part.trees, part.files)
    }

    /// Whether [`Store::clone_plan`] is known to take long, before it's made: one of the first tips has a long history behind it, all of
    /// which is asked for, and the plan isn't at hand. A question or two. (`false` doesn't say that it's quick.)
    pub fn takes_long(&self, repo: &str, wants: &[Oid], part: Part) -> anyhow::Result<bool> {
        if part.depth.is_some() {
            return Ok(false);
        }
        let most = if part.trees { LONG_HISTORY } else { 4 * LONG_HISTORY };
        for page in wants[..wants.len().min(TIPS)].chunks(PAGE) {
            let args = [Text(repo), Text(repo)].into_iter().chain(page.iter().map(|o| Blob(&o.0))).collect::<Vec<_>>();
            let found = self.db.query(&histories(page.len()), args, |r| r.get::<_, Option<i64>>(0))?;
            if found.into_iter().flatten().any(|n| n as u64 > most) {
                return Ok(self.clone_cache.get(&Self::clone_key(repo, wants, part)).is_none());
            }
        }
        Ok(false)
    }

    /// Returns None for a mixed or unusual want that needs the general walk, and as soon as it has more objects than it may ([`Part::most`]).
    pub async fn clone_plan(
        &self,
        repo: &str,
        wants: &[Oid],
        part: Part,
        watch: &dyn Watch,
    ) -> anyhow::Result<Option<Arc<ClonePlan>>> {
        let Part { depth, trees, files: blobs, most, by_pages } = part;
        let too_many = |n: usize| most.is_some_and(|most| n > most);
        // The graph rooted at an oid is immutable. Ref-dependent include-tag decisions
        // stay outside the cache, as does authorization.
        let key = Self::clone_key(repo, wants, part);
        if most.is_some() && depth.is_none() && self.commits_up_to(repo, by_pages + 1)? > by_pages {
            return Ok(None);
        }
        if let Some(plan) = self.clone_cache.get(&key) {
            return Ok(Some(plan).filter(|p| !too_many(p.objects.len())));
        }
        let mut plan = ClonePlan::default();
        let mut seen: HashSet<Oid> = HashSet::new();
        let mut queue = VecDeque::new();
        if wants.len() > 4096 {
            // Lazy checkout can name many blobs. Check membership in pages, never
            // accumulate the contents of an arbitrary list of commit wants.
            for page in wants.chunks(PAGE) {
                let sizes = self.git_rows::<i64>(repo, page, "blobs", "size")?;
                if !page.iter().all(|id| sizes.contains_key(id)) {
                    return Ok(None);
                }
                plan.objects.extend(page.iter().copied().filter(|id| seen.insert(*id)));
                watch.step(page.len(), set(&seen) + list(&plan.objects)).await?;
            }
            return Ok(Some(Arc::new(plan)));
        }
        let tips = self.git_rows::<Vec<u8>>(repo, wants, "git_commits", "data")?;
        if tips.is_empty() && !wants.is_empty() {
            let sizes = self.git_rows::<i64>(repo, wants, "blobs", "size")?;
            if wants.iter().all(|id| sizes.contains_key(id)) {
                plan.objects.extend(wants.iter().copied().filter(|id| seen.insert(*id)));
                return Ok(Some(Arc::new(plan)));
            }
        }
        for &want in wants {
            let mut id = want;
            for _ in 0..16 {
                if tips.contains_key(&id) || self.changeset_of_git(repo, &id)?.is_some() {
                    if seen.insert(id) {
                        queue.push_back((id, 1));
                    }
                    break;
                }
                let Some((Kind::Tag, tag)) = self.raw_object(repo, &id)? else { return Ok(None) };
                if seen.insert(id) {
                    plan.objects.push(id);
                }
                let Some(target) = tag.split(|&b| b == b'\n').next().and_then(|l| l.strip_prefix(b"object ")) else { return Ok(None) };
                id = std::str::from_utf8(target)?.trim().parse()?;
            }
            if !seen.contains(&id) {
                return Ok(None);
            }
        }
        // Commits read and not come to yet.
        let mut graph: HashMap<Oid, (Oid, Vec<Oid>)> = HashMap::new();
        let mut gone: HashSet<Oid> = HashSet::new();
        let mut ahead = Ahead::default();
        // Those that aren't read yet, and how many to read from there. All of them are read together once there's nothing else to go on
        // with. (With a depth each is read when its turn comes: how deep a commit is depends on who comes to it first.)
        let mut missing: Vec<(Oid, u32, usize)> = Vec::new();
        // Of each commit how far it is from the tips, and its folder, unless another has the same.
        let mut commits: Vec<(u32, Oid, Option<Oid>)> = Vec::new();
        let mut folders = 0;
        for (id, data) in tips {
            let c = git::parse_commit(&Bytes::from(data))?;
            graph.insert(id, (c.tree, c.parents));
        }
        // From how many commits on the rest is read by pages, and from how many on it's one that takes long.
        let mut pages_from: Option<usize> = None;
        let mut long_from = usize::MAX;
        loop {
            while let Some((id, level)) = queue.pop_front() {
                let Some((tree, parents)) = graph.remove(&id) else {
                    missing.push((id, level, ahead.from(&id)));
                    if depth.is_some() || missing.len() == PAGE { break } else { continue }
                };
                gone.insert(id);
                let tree = Some(tree).filter(|t| trees && seen.insert(*t));
                folders += tree.is_some() as usize;
                commits.push((level, id, tree));
                if too_many(plan.objects.len() + commits.len() + folders) {
                    return Ok(None);
                }
                if depth == Some(level) {
                    if !parents.is_empty() {
                        plan.shallow.push(id);
                    }
                } else {
                    for parent in parents {
                        if seen.insert(parent) {
                            queue.push_back((parent, level + 1));
                        }
                    }
                }
            }
            if missing.is_empty() {
                break;
            }
            let pages_at = match pages_from {
                Some(n) => n,
                None if depth.is_some() => usize::MAX,
                None => match self.commits_up_to(repo, by_pages * 8 + 1)? {
                    all if all <= by_pages => 0,
                    all if all <= by_pages * 8 => {
                        long_from = all / 16;
                        all / 16
                    }
                    _ => {
                        long_from = by_pages / 2;
                        usize::MAX
                    }
                },
            };
            if gone.len() >= long_from {
                watch.is_long();
            }
            pages_from = Some(pages_at);
            if gone.len() >= pages_at {
                pages_from = Some(usize::MAX);
                let mut after: Vec<u8> = Vec::new();
                loop {
                    let rows = self.db.query(
                        "SELECT oid, data FROM git_commits WHERE repo = ? AND oid > ? ORDER BY oid LIMIT ?",
                        params![repo, &after[..], PAGE as i64],
                        |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
                    )?;
                    let read = rows.len();
                    for (id, data) in rows {
                        let oid = Oid::from_bytes(&id).ok_or_else(|| anyhow::anyhow!("invalid commit oid"))?;
                        if !gone.contains(&oid) {
                            let c = git::parse_commit(&Bytes::from(data))?;
                            graph.insert(oid, (c.tree, c.parents));
                        }
                        after = id;
                    }
                    let waiting = graph_bytes(&graph) + queue.capacity() * size_of::<(Oid, u32)>();
                    watch.step(read, set(&seen) + set(&gone) + waiting + ahead.bytes() + list(&plan.objects) + list(&commits)).await?;
                    if read < PAGE {
                        break;
                    }
                }
                for (id, level, _) in missing.drain(..).rev() {
                    queue.push_front((id, level));
                }
                continue;
            }
            let mut from: HashMap<usize, Vec<Oid>> = HashMap::new();
            for (id, level, most) in &missing {
                from.entry(depth.map_or(*most, |d| (*most).min((d - level + 1) as usize))).or_default().push(*id);
            }
            for (most, ids) in from {
                for ids in ids.chunks((2 * PAGE / most).min(PAGE)) {
                    let lines = self.commit_lines(repo, ids, most)?;
                    let read = lines.len();
                    let mut parents = Vec::with_capacity(read);
                    for (id, data) in lines {
                        let c = git::parse_commit(&data)?;
                        parents.extend(c.parents.first());
                        if !gone.contains(&id) {
                            graph.insert(id, (c.tree, c.parents));
                        }
                    }
                    ahead.after(most, parents, |id| gone.contains(id) || graph.contains_key(id));
                    let waiting = graph_bytes(&graph) + queue.capacity() * size_of::<(Oid, u32)>();
                    watch.step(read, set(&seen) + set(&gone) + waiting + ahead.bytes() + list(&plan.objects) + list(&commits)).await?;
                }
            }
            for (id, level, _) in missing.drain(..).rev() {
                anyhow::ensure!(graph.contains_key(&id), "missing commit {id}");
                queue.push_front((id, level));
            }
        }
        drop((graph, gone, ahead));
        // Neighbours are packed together: in the order of the history, however they were read.
        commits.sort_by_key(|c| c.0);
        plan.objects.extend(commits.iter().map(|c| c.1));
        let mut roots: Vec<Oid> = commits.into_iter().filter_map(|c| c.2).collect();
        // Carry only a hash of the directory, so unrelated files named
        // e.g. lib.rs don't displace each other's previous version.
        let mut directories = vec![0u64; roots.len()];
        let mut files: Vec<(u64, Oid)> = Vec::new();
        let mut start = 0;
        while start < roots.len() {
            let end = (start + PAGE).min(roots.len());
            let read = end - start;
            // Large ones are read each by itself.
            let mut page = self.git_rows::<Option<Vec<u8>>>(repo, &roots[start..end], "trees", &format!("CASE WHEN length(data) <= {LARGE} THEN data END"))?;
            let mut bytes: usize = page.values().flatten().map(Vec::len).sum();
            for i in start..end {
                let id = roots[i];
                if id == EMPTY_TREE {
                    continue;
                }
                let missing = || anyhow::anyhow!("missing tree {id}");
                let data = match page.remove(&id).ok_or_else(missing)? {
                    Some(data) => data,
                    None => {
                        let data = self.git_rows::<Vec<u8>>(repo, &[id], "trees", "data")?.remove(&id).ok_or_else(missing)?;
                        watch.step(0, bytes + data.len() + set(&seen) + list(&plan.objects) + list(&roots) + list(&directories) + list(&files)).await?;
                        data
                    }
                };
                for entry in git::parse_tree(&Bytes::from(data))? {
                    if !entry.is_tree() && (blobs == Files::None || entry.file_mode() == Some(Mode::Gitlink)) {
                        continue;
                    }
                    if seen.insert(entry.oid) {
                        use std::hash::{DefaultHasher, Hash, Hasher};
                        let mut name = DefaultHasher::new();
                        directories[i].hash(&mut name);
                        entry.name.hash(&mut name);
                        if entry.is_tree() {
                            roots.push(entry.oid);
                            directories.push(name.finish());
                        } else {
                            files.push((name.finish(), entry.oid));
                        }
                    }
                }
            }
            start = end;
            if too_many(plan.objects.len() + roots.len() + files.len()) {
                return Ok(None);
            }
            bytes += set(&seen) + list(&plan.objects) + list(&roots) + list(&directories) + list(&files);
            watch.step(read, bytes).await?;
        }
        drop((seen, directories));
        plan.objects.extend(roots);
        plan.blob_start = plan.objects.len();
        // Keep versions of the same file adjacent for the pack writer.
        files.sort_by_key(|x| x.0);
        if let Files::UpTo(most) = blobs {
            let mut small = Vec::with_capacity(files.len());
            for page in files.chunks(PAGE) {
                let ids: Vec<Oid> = page.iter().map(|(_, id)| *id).collect();
                let sizes = self.blob_sizes(repo, &ids)?;
                small.extend(page.iter().filter(|(_, id)| sizes.get(id).is_some_and(|n| *n <= most)));
                watch.step(page.len(), list(&plan.objects) + list(&files) + list(&small)).await?;
            }
            files = small;
        }
        watch.step(0, list(&plan.objects) * 2 + list(&files) * 2).await?;
        plan.objects.extend(files.into_iter().map(|(_, id)| id));
        let plan = Arc::new(plan);
        let size = 256 + 20 * (2 * wants.len() + plan.objects.capacity() + plan.shallow.capacity());
        self.clone_cache.insert(key, plan.clone(), size);
        Ok(Some(plan))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Changeset, Signature};

    /// However many commits a repo has, a line of them costs only its own: SQLite finds each row by its whole key.
    #[test]
    fn a_line_looks_at_no_other_commits() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_sqlite(&dir.path().join("code.db"), code_sql::SqliteOptions::default()).unwrap();
        db.ensure_schema(crate::db::SCHEMA).unwrap();
        for (sql, looks) in [(lines_of_commits(1), 5), (lines_of_commits(9), 5), (line_of_changesets(), 7), (histories(9), 2)] {
            let args = vec![Text("r"); sql.matches('?').count()];
            let steps = db.query(&format!("EXPLAIN QUERY PLAN {sql}"), args, |r| r.get::<_, String>(3)).unwrap();
            let (scans, searches): (Vec<&String>, Vec<&String>) = steps.iter().filter(|s| s.starts_with("SCAN") || s.starts_with("SEARCH")).partition(|s| s.starts_with("SCAN"));
            assert!(searches.len() == looks && searches.iter().all(|s| s.contains("PRIMARY KEY (repo=? AND ")), "{steps:#?}");
            assert!(scans.iter().all(|s| ["SCAN line", "SCAN named"].contains(&s.as_str())), "{steps:#?}");
        }
    }

    /// A whole clone of a long history takes long, whichever of its tips has it, and without its files too. Not one of so many commits, one
    /// without folders, a short history's, what isn't a commit, or another repo's.
    #[tokio::test]
    async fn a_long_history_is_known_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap()).unwrap();
        let oid = |n: u16| { let mut o = [0; 20]; o[..2].copy_from_slice(&n.to_be_bytes()); Oid(o) };
        for (n, generation) in [(1, LONG_HISTORY), (2, LONG_HISTORY + 1)] {
            store
                .db
                .write(|c| {
                    c.execute("INSERT INTO changesets (repo, id, generation, depth, skip, data, created_at) VALUES ('r', ?, ?, 0, NULL, ?, 0)", params![&[n as u8; 32][..], generation as i64, &[][..]])?;
                    c.execute("INSERT INTO git_commits (repo, oid, cs, data) VALUES ('r', ?, ?, ?)", params![&oid(n).0[..], &[n as u8; 32][..], &[][..]])
                })
                .unwrap();
        }
        let whole = Part { most: None, ..Part::whole(0) };
        let long = |repo: &str, tips: &[u16], part: Part| store.takes_long(repo, &tips.iter().map(|n| oid(*n)).collect::<Vec<_>>(), part).unwrap();
        assert!(long("r", &[1, 2], whole) && long("r", &[2], Part { files: Files::None, ..whole }));
        assert!(!long("r", &[1, 99], whole) && !long("r", &[2], Part { depth: Some(1), ..whole }) && !long("r", &[2], Part { trees: false, files: Files::None, ..whole }) && !long("other", &[2], whole));
        let many = |at: usize| { let mut tips: Vec<u16> = (100..1100).collect(); tips[at] = 2; tips };
        assert!(long("r", &many(TIPS - 1), whole) && !long("r", &many(TIPS), whole), "the first of them are looked at");
        // Once its plan is at hand it's quick.
        store.clone_cache.insert(Store::clone_key("r", &[oid(2), oid(1)], whole), Arc::new(ClonePlan::default()), 1);
        assert!(!long("r", &[1, 2, 1], whole) && long("r", &[2], whole));
    }

    /// A line has the commit that was asked for, also when its changeset has another one too; it ends at the first commit, before one that
    /// isn't there, after so many, and once it's long enough; and there's none of what's no commit.
    #[test]
    fn a_line_has_what_was_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap()).unwrap();
        let oid = |n: u8| Oid([n; 20]);
        let mut ids: Vec<ChangesetId> = Vec::new();
        // (From the seventh on they're large.)
        for n in 0..12u8 {
            let who = Signature(Bytes::from(format!("A <a@x.dev> {n} +0000")));
            let message = Bytes::from("x".repeat(if n < 6 { 10 } else { 1 << 20 }));
            let cs = Changeset { parents: ids.last().copied().into_iter().collect(), author: who.clone(), committer: who, message, extra: Vec::new(), files: Default::default(), git_raw: None };
            let (id, data) = (cs.id(), cs.encode());
            store
                .db
                .write(|c| {
                    c.execute("INSERT INTO changesets (repo, id, generation, depth, skip, data, created_at) VALUES ('r', ?, ?, ?, NULL, ?, 0)", params![&id.0[..], n as i64, n as i64, &data[..]])?;
                    c.execute("INSERT INTO cs_git (repo, cs, commit_oid, tree_oid) VALUES ('r', ?, ?, ?)", params![&id.0[..], &oid(n).0[..], &oid(100).0[..]])?;
                    c.execute("INSERT INTO git_commits (repo, oid, cs, data) VALUES ('r', ?, ?, ?)", params![&oid(n).0[..], &id.0[..], &[n][..]])
                })
                .unwrap();
            ids.push(id);
        }
        // Another commit of the fourth changeset.
        store.db.write(|c| c.execute("INSERT INTO git_commits (repo, oid, cs, data) VALUES ('r', ?, ?, ?)", params![&oid(50).0[..], &ids[3].0[..], &[50u8][..]])).unwrap();
        let line = |repo: &str, n: u8, most: usize| {
            let mut l: Vec<u8> = store.commit_line(repo, &oid(n), most).unwrap().into_iter().map(|(o, d)| if o == oid(d[0]) { d[0] } else { panic!("{o} has {d:?}") }).collect();
            l.sort_unstable();
            l
        };
        assert_eq!(line("r", 5, 3), [3, 4, 5]);
        assert_eq!(line("r", 5, 256), [0, 1, 2, 3, 4, 5]);
        assert_eq!(line("r", 50, 2), [2, 3, 50]);
        assert_eq!(line("r", 11, 256), [8, 9, 10, 11], "long enough");
        assert_eq!((line("r", 99, 256), line("other", 5, 256)), (vec![], vec![]));

        assert_eq!(store.read_line("r", &ids[5], 3).unwrap(), [ids[4], ids[3], ids[2]]);
        assert_eq!(store.read_line("r", &ids[5], 256).unwrap().len(), 5, "the first has none");
        assert_eq!(store.read_line("r", &ids[11], 256).unwrap(), [ids[10], ids[9], ids[8], ids[7]]);
        for (n, id) in ids.iter().enumerate().filter(|(n, _)| *n < 6 || *n > 7) {
            assert!(store.has_meta("r", id));
            let m = store.meta_or_404("r", id).unwrap();
            assert_eq!((m.generation, m.depth, store.git_of("r", id).unwrap()), (n as u64, n as u64, Some((oid(n as u8), oid(100)))));
        }
        store.db.write(|c| c.execute("DELETE FROM changesets WHERE repo = 'r' AND id = ?", params![&ids[1].0[..]])).unwrap();
        assert_eq!(line("r", 5, 256), [2, 3, 4, 5]);
    }
}
