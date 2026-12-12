//! A fresh clone has no negative tips. Read the already derived commit graph in pages,
//! then walk only the requested roots, one breadth of unique trees at a time. On Postgres
//! this avoids a round trip for every parent, directory and object in the pack.

use crate::{EMPTY_TREE, Kind, Mode, Oid, Store, git};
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
}

impl Store {
    fn git_rows<T: code_sql::FromValue>(&self, repo: &str, ids: &[Oid], table: &str, field: &str) -> anyhow::Result<HashMap<Oid, T>> {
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

    /// A batch in pack order. A blob's membership and size are checked in the same
    /// query, before any reads of object storage.
    pub async fn git_objects(&self, repo: &str, ids: &[Oid]) -> anyhow::Result<Vec<Option<(Kind, Bytes)>>> {
        let mut found = HashMap::new();
        for (table, kind) in [("git_commits", Kind::Commit), ("trees", Kind::Tree)] {
            let missing: Vec<_> = ids.iter().copied().filter(|o| !found.contains_key(o)).collect();
            for (id, data) in self.git_rows::<Vec<u8>>(repo, &missing, table, "data")? {
                found.insert(id, (kind, Bytes::from(data)));
            }
        }
        found.insert(EMPTY_TREE, (Kind::Tree, Bytes::new()));
        let missing: Vec<_> = ids.iter().copied().filter(|o| !found.contains_key(o)).collect();
        let sizes = self.git_rows::<i64>(repo, &missing, "blobs", "size")?;
        let reads = futures::stream::iter(ids.iter().copied().map(|id| {
            let object = found.remove(&id);
            let size = sizes.get(&id).map(|s| *s as u64);
            async move {
                if object.is_some() {
                    return Ok(object);
                }
                if let Some(size) = size {
                    return Ok(Some((Kind::Blob, self.read_blob(repo, &id, size).await?)));
                }
                self.raw_object(repo, &id)
            }
        }));
        reads.buffered(32).collect::<Vec<_>>().await.into_iter().collect()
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
        let key = (repo.to_owned(), wants.to_vec(), depth, trees, blobs);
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
                    if entry.is_tree() {
                        if seen.insert(entry.oid) {
                            roots.push(entry.oid);
                        }
                    } else if blobs && entry.file_mode() != Some(Mode::Gitlink) && seen.insert(entry.oid) {
                        use std::hash::{DefaultHasher, Hash, Hasher};
                        let mut name = DefaultHasher::new();
                        entry.name.hash(&mut name);
                        files.push((name.finish(), entry.oid));
                    }
                }
            }
            start = end;
            tokio::task::yield_now().await;
        }
        plan.objects.extend(roots);
        // Keep versions of the same file adjacent for the pack writer.
        files.sort_by_key(|x| x.0);
        plan.objects.extend(files.into_iter().map(|(_, id)| id));
        let plan = Arc::new(plan);
        let size = 256 + 20 * (2 * wants.len() + plan.objects.capacity() + plan.shallow.capacity());
        self.clone_cache.insert(key, plan.clone(), size);
        Ok(Some(plan))
    }
}
