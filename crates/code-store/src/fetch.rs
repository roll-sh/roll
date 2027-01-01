//! A fresh clone has no negative tips. Read the already derived commit graph in pages,
//! then walk only the requested roots, one breadth of unique trees at a time. On Postgres
//! this avoids a round trip for every parent, directory and object in the pack.

use crate::{ChangesetId, EMPTY_TREE, LINE_BYTES, Kind, Mode, Oid, Store, git};
use bytes::Bytes;
use code_sql::{
    ValueRef::{Blob, Text},
    params,
};
use futures::StreamExt;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

pub(crate) type CloneKey = (String, Vec<Oid>, Option<u32>, bool, bool);

const PAGE: usize = 256;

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
           FROM line WHERE line.n < ? AND line.before + length(line.data) < {LINE_BYTES} AND substr(line.data, 2, 1) <> ?
         )"
    )
}

/// [`Store::commit_line`]'s question.
fn line_of_commits() -> String {
    let line = line_from("k.cs, (SELECT c.data FROM changesets c WHERE c.repo = ? AND c.id = k.cs) FROM git_commits k WHERE k.repo = ? AND k.oid = ?");
    format!(
        "{line}, named (oid) AS MATERIALIZED (
           SELECT (SELECT g.commit_oid FROM cs_git g WHERE g.repo = ? AND g.cs = line.id) FROM line WHERE line.data IS NOT NULL
         )
         SELECT oid, (SELECT k.data FROM git_commits k WHERE k.repo = ? AND k.oid = named.oid) FROM named WHERE oid IS NOT NULL"
    )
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
        let rows = self.db.query(&line_of_commits(), params![repo, repo, &id.0[..], repo, most as i64, &[0u8][..], repo, repo], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)))?;
        let mut line: Vec<(Oid, Bytes)> = rows.into_iter().filter_map(|(id, data)| Some((Oid::from_bytes(&id)?, Bytes::from(data?)))).collect();
        // (Two commits of git's can be one changeset: then the line has the other one.)
        if !line.iter().any(|(o, _)| o == id) {
            line.extend(self.git_rows::<Vec<u8>>(repo, &[*id], "git_commits", "data")?.into_iter().map(|(o, d)| (o, Bytes::from(d))));
        }
        Ok(line)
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

    /// Returns None for a mixed or unusual want that needs the general walk.
    pub async fn clone_plan(
        &self,
        repo: &str,
        wants: &[Oid],
        depth: Option<u32>,
        trees: bool,
        blobs: bool,
    ) -> anyhow::Result<Option<Arc<ClonePlan>>> {
        // The graph rooted at an oid is immutable. Ref-dependent include-tag decisions
        // stay outside the cache, as does authorization.
        // Git may repeat HEAD and enumerate branch tips in a different order
        // from the owner that warmed this plan. Both walks have the same closure.
        let mut tips = wants.to_vec();
        if tips.len() <= 4096 {
            tips.sort_unstable();
            tips.dedup();
        }
        let key = (repo.to_owned(), tips, depth, trees, blobs);
        if let Some(plan) = self.clone_cache.get(&key) {
            return Ok(Some(plan));
        }
        let mut plan = ClonePlan::default();
        let mut seen = HashSet::new();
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
            }
            return Ok(Some(Arc::new(plan)));
        }
        let mut tips = self.git_rows::<Vec<u8>>(repo, wants, "git_commits", "data")?;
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
        let mut graph = HashMap::new();
        if depth.is_none() && !queue.is_empty() {
            let mut after: Vec<u8> = Vec::new();
            loop {
                let rows = self.db.query(
                    "SELECT oid, data FROM git_commits WHERE repo = ? AND oid > ? ORDER BY oid LIMIT ?",
                    params![repo, &after[..], PAGE as i64],
                    |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
                )?;
                let last = rows.len() < PAGE;
                for (id, data) in rows {
                    let c = git::parse_commit(&Bytes::from(data))?;
                    graph.insert(Oid::from_bytes(&id).ok_or_else(|| anyhow::anyhow!("invalid commit oid"))?, (c.tree, c.parents));
                    after = id;
                }
                if last {
                    break;
                }
                // Bound the extra graph held for a clone of a small branch in a huge repo.
                if graph.len() >= 250_000 {
                    return Ok(None);
                }
                tokio::task::yield_now().await;
            }
        }
        let mut roots = Vec::new();
        while let Some((id, level)) = queue.pop_front() {
            let (tree, parents) = if let Some(c) = graph.remove(&id) {
                c
            } else {
                let data = match tips.remove(&id) {
                    Some(d) => d,
                    None => self
                        .git_rows::<Vec<u8>>(repo, &[id], "git_commits", "data")?
                        .remove(&id)
                        .ok_or_else(|| anyhow::anyhow!("missing commit {id}"))?,
                };
                let c = git::parse_commit(&Bytes::from(data))?;
                (c.tree, c.parents)
            };
            plan.objects.push(id);
            if trees && seen.insert(tree) {
                roots.push(tree);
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
        drop(graph);
        // Carry only a hash of the directory, so unrelated files named
        // e.g. lib.rs don't displace each other's previous version.
        let mut directories = vec![0u64; roots.len()];
        let mut files = Vec::new();
        let mut start = 0;
        while start < roots.len() {
            let end = (start + PAGE).min(roots.len());
            let mut page = self.git_rows::<Vec<u8>>(repo, &roots[start..end], "trees", "data")?;
            for i in start..end {
                let id = roots[i];
                if id == EMPTY_TREE {
                    continue;
                }
                let data = page.remove(&id).ok_or_else(|| anyhow::anyhow!("missing tree {id}"))?;
                for entry in git::parse_tree(&Bytes::from(data))? {
                    if !entry.is_tree() && (!blobs || entry.file_mode() == Some(Mode::Gitlink)) {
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
            tokio::task::yield_now().await;
        }
        plan.objects.extend(roots);
        plan.blob_start = plan.objects.len();
        // Keep versions of the same file adjacent for the pack writer.
        files.sort_by_key(|x| x.0);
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
        for (sql, looks) in [(line_of_commits(), 5), (line_of_changesets(), 7)] {
            let args = vec![Text("r"); sql.matches('?').count()];
            let steps = db.query(&format!("EXPLAIN QUERY PLAN {sql}"), args, |r| r.get::<_, String>(3)).unwrap();
            let (scans, searches): (Vec<&String>, Vec<&String>) = steps.iter().filter(|s| s.starts_with("SCAN") || s.starts_with("SEARCH")).partition(|s| s.starts_with("SCAN"));
            assert!(searches.len() == looks && searches.iter().all(|s| s.contains("PRIMARY KEY (repo=? AND ")), "{steps:#?}");
            assert!(scans.iter().all(|s| ["SCAN line", "SCAN named"].contains(&s.as_str())), "{steps:#?}");
        }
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

        assert_eq!(store.read_line("r", &ids[5], 3).unwrap(), (3, 3));
        assert_eq!(store.read_line("r", &ids[5], 256).unwrap(), (6, 3));
        assert_eq!(store.read_line("r", &ids[11], 256).unwrap(), (4, 4));
        for (n, id) in ids.iter().enumerate().filter(|(n, _)| *n < 6 || *n > 7) {
            assert!(store.has_meta("r", id));
            let m = store.meta_or_404("r", id).unwrap();
            assert_eq!((m.generation, m.depth, store.git_of("r", id).unwrap()), (n as u64, n as u64, Some((oid(n as u8), oid(100)))));
        }
        store.db.write(|c| c.execute("DELETE FROM changesets WHERE repo = 'r' AND id = ?", params![&ids[1].0[..]])).unwrap();
        assert_eq!(line("r", 5, 256), [2, 3, 4, 5]);
    }
}
