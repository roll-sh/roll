//! Deciding what a fetch sends, using only `read_object`. It's the default for
//! [`GitBackend::plan_fetch`].
//!
//! Commits: a date-ordered walk from the wants and the haves at once. Anything reachable from a
//! have is uninteresting, and the walk stops when only uninteresting commits are queued
//! (git's classic revision walk). Trees: each commit's tree is diffed against its parents'
//! trees, and only subtrees and blobs that differ from every parent are descended into or sent.
//! So an incremental fetch reads O(changed paths), not the whole tree.

use crate::backend::{FetchPlan, FetchRequest, Filter, GitBackend, GitError, GitResult};
use crate::cost::{Cost, Holds, set_bytes};
use crate::history::parents_first;
use crate::object::{CommitInfo, Kind, ObjectId, parse_commit, parse_tag, tree_entries};
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

const UNINTERESTING: u8 = 1;
/// Extra commits walked after only uninteresting ones remain, for clock skew.
const SLOP: usize = 5;

struct Walker<'a, B: ?Sized> {
    b: &'a B,
    cost: &'a Cost,
    repo: &'a str,
    commits: HashMap<ObjectId, CommitInfo>,
    /// How many commits to read from one that isn't there yet: twice as many as the line had that ends before it, and one alone where no
    /// line does. So a long line is read in long steps, and a short branch beside it doesn't read what the long one has.
    ahead: HashMap<ObjectId, usize>,
}

/// Commits read at once, at most.
const LINE: usize = 256;

impl<B: GitBackend + ?Sized> Walker<'_, B> {
    /// A commit's headers, or `None` if the object is missing or not a commit.
    async fn commit(&mut self, id: ObjectId) -> GitResult<Option<&CommitInfo>> {
        if !self.commits.contains_key(&id) {
            let most = self.ahead.remove(&id).unwrap_or(1);
            let line = self.b.line_of(self.repo, &id, most).await?;
            let (read, parents) = (line.len(), line.iter().filter_map(|(_, c)| c.parents.first().copied()).collect::<Vec<_>>());
            self.commits.extend(line);
            self.ahead.extend(parents.into_iter().filter(|p| !self.commits.contains_key(p)).map(|p| (p, (most * 2).min(LINE))));
            self.cost.step(read as u64, Holds::Commits(self.commits.capacity() as u64 * COMMIT)).await?;
        }
        Ok(self.commits.get(&id))
    }

    async fn must_commit(&mut self, id: ObjectId) -> GitResult<CommitInfo> {
        self.commit(id).await?.cloned().ok_or_else(|| GitError::Internal(anyhow::anyhow!("missing commit {id}")))
    }
}

/// About what a commit takes while a fetch is planned: its headers, and its places in the walk.
const COMMIT: u64 = 256;

pub async fn plan_fetch<B: GitBackend + ?Sized>(b: &B, repo: &str, req: &FetchRequest, cost: &Cost) -> GitResult<FetchPlan> {
    cost.step((req.wants.len() + req.haves.len() + req.client_shallow.len()) as u64, Holds::Rest(0)).await?;
    let mut w = Walker { b, cost, repo, commits: HashMap::new(), ahead: HashMap::new() };
    let mut objects = Vec::new();
    let mut sent = HashSet::new();
    let mut commit_wants = Vec::new();
    let mut tree_wants = Vec::new();

    let kinds = b.kinds(repo, &req.wants).await?;
    for &want in &req.wants {
        // A file or a folder is asked for as it is: there's nothing to read in it here.
        match kinds.get(&want) {
            None => return Err(GitError::Invalid(format!("not our ref {want}"))),
            Some(Kind::Blob) => {
                if sent.insert(want) {
                    objects.push(want);
                }
                continue;
            }
            Some(Kind::Tree) => {
                tree_wants.push(want);
                continue;
            }
            Some(Kind::Commit | Kind::Tag) => {}
        }
        let mut id = want;
        for _ in 0..32 {
            let o = b.read_object(repo, &id).await?.ok_or_else(|| GitError::Invalid(format!("not our ref {id}")))?;
            match o.kind {
                Kind::Commit => {
                    let info = parse_commit(&o.data).map_err(|e| GitError::Internal(anyhow::anyhow!("{id}: {e}")))?;
                    w.commits.insert(id, info);
                    commit_wants.push(id);
                }
                Kind::Tree => tree_wants.push(id),
                Kind::Blob => {
                    if sent.insert(id) {
                        objects.push(id);
                    }
                }
                Kind::Tag => {
                    if sent.insert(id) {
                        objects.push(id);
                    }
                    id = parse_tag(&o.data).map_err(|e| GitError::Internal(anyhow::anyhow!("{id}: {e}")))?.0;
                    continue;
                }
            }
            break;
        }
    }

    // Haves the server knows, as commits.
    let mut haves = Vec::new();
    let mut known = b.kinds(repo, &req.haves).await?;
    for &h in &req.haves {
        if known.remove(&h) == Some(Kind::Commit) && w.commit(h).await?.is_some() {
            haves.push(h);
        }
    }
    let client_shallow: HashSet<ObjectId> = b.kinds(repo, &req.client_shallow).await?.into_keys().collect();

    let mut flags: HashMap<ObjectId, u8> = HashMap::new();
    let mut plan = FetchPlan::default();
    let mut send: Vec<ObjectId>;
    let mut available: HashSet<ObjectId>;

    if let Some(depth) = req.depth.filter(|d| *d > 0 && !req.deepen_relative) {
        let have_set: HashSet<ObjectId> = haves.iter().copied().collect();
        let mut queue: VecDeque<(ObjectId, u32)> = commit_wants.iter().map(|&c| (c, 1)).collect();
        let mut visited: HashSet<ObjectId> = commit_wants.iter().copied().collect();
        let mut out = Vec::new();
        while let Some((id, d)) = queue.pop_front() {
            let info = w.must_commit(id).await?;
            if !have_set.contains(&id) {
                out.push(id);
            }
            if d >= depth {
                if !info.parents.is_empty() {
                    plan.shallow.push(id);
                }
                continue;
            }
            if client_shallow.contains(&id) && !info.parents.is_empty() {
                plan.unshallow.push(id);
            }
            for p in info.parents {
                if visited.insert(p) {
                    queue.push_back((p, d + 1));
                }
            }
        }
        available = out.iter().chain(have_set.iter()).copied().collect();
        send = out;
    } else {
        let mut heap: BinaryHeap<(i64, ObjectId, bool)> = BinaryHeap::new();
        let mut interesting = 0usize;
        for &h in &haves {
            if flags.insert(h, UNINTERESTING).is_none() {
                heap.push((w.commits[&h].time, h, false));
            }
        }
        for &c in &commit_wants {
            if let std::collections::hash_map::Entry::Vacant(e) = flags.entry(c) {
                e.insert(0);
                heap.push((w.commits[&c].time, c, true));
                interesting += 1;
            }
        }
        let mut out = Vec::new();
        let mut slop = SLOP;
        while let Some((_, id, counted)) = heap.pop() {
            if counted {
                interesting -= 1;
            }
            let uninteresting = flags[&id] & UNINTERESTING != 0;
            if uninteresting {
                if !client_shallow.contains(&id) {
                    let Some(info) = w.commit(id).await? else { continue };
                    for p in info.parents.clone() {
                        match flags.get(&p).copied() {
                            None => {
                                if let Some(pi) = w.commit(p).await? {
                                    let t = pi.time;
                                    flags.insert(p, UNINTERESTING);
                                    heap.push((t, p, false));
                                }
                            }
                            Some(f) if f & UNINTERESTING == 0 => mark_down(&mut flags, &w.commits, &client_shallow, p),
                            Some(_) => {}
                        }
                    }
                }
            } else {
                out.push(id);
                let info = w.must_commit(id).await?;
                // The client's shallow boundary is a graft: its history ends there.
                let parents = if client_shallow.contains(&id) { Vec::new() } else { info.parents };
                for p in parents {
                    if flags.contains_key(&p) {
                        continue;
                    }
                    let t = w.must_commit(p).await?.time;
                    flags.insert(p, 0);
                    heap.push((t, p, true));
                    interesting += 1;
                }
            }
            if interesting == 0 {
                if slop == 0 {
                    break;
                }
                slop -= 1;
            } else {
                slop = SLOP;
            }
        }
        out.retain(|id| flags[id] & UNINTERESTING == 0);
        available = flags.keys().copied().collect();
        send = out;

        // `--deepen=<n>`: n more generations below the client's shallow boundary.
        if let Some(depth) = req.depth.filter(|d| *d > 0 && req.deepen_relative) {
            let mut queue: VecDeque<(ObjectId, u32)> = VecDeque::new();
            for &c in req.client_shallow.iter().filter(|c| client_shallow.contains(c)) {
                if w.commit(c).await?.is_some() {
                    queue.push_back((c, 0));
                }
            }
            while let Some((id, level)) = queue.pop_front() {
                let info = w.must_commit(id).await?;
                if info.parents.is_empty() {
                    continue;
                }
                if level >= depth {
                    plan.shallow.push(id);
                    continue;
                }
                if level == 0 {
                    plan.unshallow.push(id);
                }
                for p in info.parents {
                    if available.insert(p) {
                        send.push(p);
                        queue.push_back((p, level + 1));
                    }
                }
            }
        }
    }

    // Trees and blobs: per commit, what differs from every available parent. Parents first: a tree
    // already sent is skipped whole, which is only right once everything in it is sent or had. A
    // folder changed and put back has one tree in two commits, and the later one leaves out what
    // its parent has, trusting the earlier one to send it.
    for &c in &send {
        if sent.insert(c) {
            objects.push(c);
        }
    }
    if req.filter != Some(Filter::TreeNone) {
        let order = parents_first(send.iter().map(|c| (*c, w.commits[c].parents.clone())).collect());
        let mut trees = Trees { b, cost, repo, read: HashMap::new(), bytes: 0 };
        for some in order.chunks(TOGETHER) {
            let mut roots = Vec::with_capacity(some.len());
            for (c, _) in some {
                let info = w.commits[c].clone();
                let mut bases = Vec::new();
                for p in &info.parents {
                    if available.contains(p)
                        && let Some(pi) = w.commit(*p).await?
                    {
                        bases.push(pi.tree);
                    }
                }
                roots.push((info.tree, bases));
            }
            trees.read_together(&roots, &sent).await?;
            for (tree, bases) in roots {
                trees.add(tree, bases, req.filter, &mut sent, &mut objects).await?;
            }
        }
        for t in tree_wants {
            trees.add(t, Vec::new(), req.filter, &mut sent, &mut objects).await?;
        }
    }
    plan.objects = objects;
    Ok(plan)
}

/// Marks a commit and its known ancestors uninteresting, down to the client's shallow boundary:
/// it has nothing below that.
fn mark_down(flags: &mut HashMap<ObjectId, u8>, commits: &HashMap<ObjectId, CommitInfo>, client_shallow: &HashSet<ObjectId>, from: ObjectId) {
    let mut stack = vec![from];
    while let Some(id) = stack.pop() {
        match flags.get_mut(&id) {
            Some(f) if *f & UNINTERESTING == 0 => *f |= UNINTERESTING,
            _ => continue,
        }
        if !client_shallow.contains(&id)
            && let Some(info) = commits.get(&id)
        {
            stack.extend(info.parents.iter().copied());
        }
    }
}

/// So many commits have their folders read together, and at most so many bytes of them.
const TOGETHER: usize = 64;
const TOGETHER_BYTES: u64 = 16 << 20;

/// A folder, and the ones at its place in the parents.
type Tree = (ObjectId, Vec<ObjectId>);

struct Trees<'a, B: ?Sized> {
    b: &'a B,
    cost: &'a Cost,
    repo: &'a str,
    /// Read ahead for the commits that come next.
    read: HashMap<ObjectId, bytes::Bytes>,
    bytes: u64,
}

/// By name, what's there in the parents' folders.
type Bases = HashMap<Vec<u8>, Vec<(bool, ObjectId)>>;

impl<B: GitBackend + ?Sized> Trees<'_, B> {
    /// Reads what [`Trees::add`] will want for `roots`, a depth of folders at a time. It's only a guess: what isn't there then is read by
    /// itself.
    async fn read_together(&mut self, roots: &[Tree], sent: &HashSet<ObjectId>) -> GitResult<()> {
        (self.read, self.bytes) = (HashMap::new(), 0);
        let (mut level, mut seen) = (roots.to_vec(), HashSet::new());
        while !level.is_empty() && self.bytes < TOGETHER_BYTES {
            level.retain(|(tree, bases)| !bases.contains(tree) && !sent.contains(tree) && seen.insert(*tree));
            let mut ids: Vec<ObjectId> = level.iter().flat_map(|(tree, bases)| std::iter::once(tree).chain(bases)).filter(|id| !self.read.contains_key(id)).copied().collect();
            ids.sort_unstable();
            ids.dedup();
            let trees = self.b.trees(self.repo, &ids, TOGETHER_BYTES - self.bytes).await?;
            self.bytes += trees.values().map(|t| t.len() as u64).sum::<u64>();
            self.read.extend(trees);
            self.cost.step(ids.len() as u64, Holds::Rest(set_bytes::<ObjectId>(sent.capacity()) + self.bytes)).await?;
            let mut next = Vec::new();
            for (tree, bases) in &level {
                let Some(data) = self.read.get(tree) else { continue };
                let there = bases.iter().filter_map(|b| self.read.get(b)).flat_map(|d| tree_entries(d).flatten());
                let mut at: HashMap<&[u8], Vec<ObjectId>> = HashMap::new();
                for e in there.filter(|e| e.is_tree()) {
                    at.entry(e.name).or_default().push(e.oid);
                }
                next.extend(tree_entries(data).flatten().filter(|e| e.is_tree()).map(|e| (e.oid, at.get(e.name).cloned().unwrap_or_default())));
            }
            level = next;
        }
        Ok(())
    }

    /// Whatever is in `root` and isn't at its place in one of `bases`.
    async fn add(&self, root: ObjectId, bases: Vec<ObjectId>, filter: Option<Filter>, sent: &mut HashSet<ObjectId>, objects: &mut Vec<ObjectId>) -> GitResult<()> {
        let mut stack = vec![(root, bases)];
        while let Some((tree, bases)) = stack.pop() {
            if bases.contains(&tree) || !sent.insert(tree) {
                continue;
            }
            objects.push(tree);
            let mut alone = 0;
            let data = self.tree(tree, &mut alone).await?.ok_or_else(|| GitError::Internal(anyhow::anyhow!("missing tree {tree}")))?;
            let mut base_entries = Bases::new();
            for base in &bases {
                if let Some(bd) = self.tree(*base, &mut alone).await? {
                    for e in tree_entries(&bd) {
                        let e = e.map_err(|e| GitError::Internal(anyhow::anyhow!("{base}: {e}")))?;
                        base_entries.entry(e.name.to_vec()).or_default().push((e.is_tree(), e.oid));
                    }
                }
            }
            let holds = set_bytes::<ObjectId>(sent.capacity()) + (objects.capacity() * size_of::<ObjectId>()) as u64 + self.bytes;
            self.cost.step(alone, Holds::Rest(holds)).await?;
            let mut sizes = HashMap::new();
            if let Some(Filter::BlobLimit(_)) = filter {
                let files: Vec<ObjectId> = tree_entries(&data).filter_map(Result::ok).filter(|e| !e.is_tree() && !e.is_gitlink()).map(|e| e.oid).filter(|id| !sent.contains(id)).collect();
                sizes = self.b.blob_sizes(self.repo, &files).await?;
                self.cost.step(files.len() as u64, Holds::Rest(holds)).await?;
            }
            for e in tree_entries(&data) {
                let e = e.map_err(|e| GitError::Internal(anyhow::anyhow!("{tree}: {e}")))?;
                if e.is_gitlink() {
                    continue;
                }
                let matches = base_entries.get(e.name).map(Vec::as_slice).unwrap_or(&[]);
                if matches.iter().any(|(_, id)| *id == e.oid) {
                    continue;
                }
                if e.is_tree() {
                    let sub = matches.iter().filter(|(t, _)| *t).map(|(_, id)| *id).collect();
                    stack.push((e.oid, sub));
                    continue;
                }
                match filter {
                    Some(Filter::BlobNone) => continue,
                    Some(Filter::BlobLimit(n)) if sizes.get(&e.oid).is_none_or(|s| *s > n) => continue,
                    _ => {}
                }
                if sent.insert(e.oid) {
                    objects.push(e.oid);
                }
            }
        }
        Ok(())
    }

    /// A folder, if it's one of the repo's: read ahead, or `alone`.
    async fn tree(&self, id: ObjectId, alone: &mut u64) -> GitResult<Option<bytes::Bytes>> {
        if let Some(data) = self.read.get(&id) {
            return Ok(Some(data.clone()));
        }
        *alone += 1;
        Ok(self.b.read_object(self.repo, &id).await?.filter(|o| o.kind == Kind::Tree).map(|o| o.data))
    }
}
