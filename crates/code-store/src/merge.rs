//! 3-way merge of one file, when a change and what landed since its base touch the same path.

use crate::apart::comparable;
use crate::git::{self, TreeEntry};
use crate::ids::Oid;
use crate::lander::ConflictKind;
use crate::model::{FileChange, Mode};
use crate::ids::ChangesetId;
use crate::tree::Overlay;
use crate::{Edit, Store};
use bytes::Bytes;
use std::collections::HashMap;

pub(crate) enum Outcome {
    /// Use this change on top of the new parent.
    Take(FileChange),
    /// The new parent already has the result.
    Drop,
    Conflict(ConflictKind),
}

type Side = Option<(Mode, Oid)>;

fn side(e: Option<&TreeEntry>) -> Result<Side, ConflictKind> {
    match e {
        None => Ok(None),
        Some(e) if e.is_tree() => Err(ConflictKind::FileDirectory),
        Some(e) => Ok(e.file_mode().map(|m| (m, e.oid))),
    }
}

fn merge_mode(base: Option<Mode>, ours: Mode, theirs: Mode) -> Option<Mode> {
    if ours == theirs {
        Some(ours)
    } else if base == Some(ours) {
        Some(theirs)
    } else if base == Some(theirs) {
        Some(ours)
    } else {
        None
    }
}

impl Store {
    async fn blob_in(&self, repo: &str, oid: &Oid, pending: &HashMap<Oid, Bytes>) -> anyhow::Result<Option<Bytes>> {
        match pending.get(oid) {
            Some(b) => Ok(Some(b.clone())),
            None => self.get_blob(repo, oid).await,
        }
    }

    pub(crate) async fn merge_file(
        &self,
        repo: &str,
        base: Option<&TreeEntry>,
        ours: &FileChange,
        theirs: Option<&TreeEntry>,
        pending: &mut HashMap<Oid, Bytes>,
    ) -> anyhow::Result<Outcome> {
        let (base, theirs) = match (side(base), side(theirs)) {
            (Ok(b), Ok(t)) => (b, t),
            (Err(k), _) | (_, Err(k)) => return Ok(Outcome::Conflict(k)),
        };
        let ours_side: Side = match ours {
            FileChange::Modify { blob, mode } => Some((*mode, *blob)),
            FileChange::Delete => None,
        };
        if theirs == base {
            return Ok(Outcome::Take(*ours));
        }
        if ours_side == theirs || ours_side == base {
            return Ok(Outcome::Drop);
        }
        let (Some((om, oo)), Some((tm, to))) = (ours_side, theirs) else {
            return Ok(Outcome::Conflict(ConflictKind::DeleteModify));
        };
        let Some(mode) = merge_mode(base.map(|b| b.0), om, tm) else { return Ok(Outcome::Conflict(ConflictKind::Mode)) };
        let take = |blob: Oid| {
            if Some((mode, blob)) == theirs { Outcome::Drop } else { Outcome::Take(FileChange::Modify { blob, mode }) }
        };
        if oo == to {
            return Ok(take(oo));
        }
        let Some((bm, bo)) = base else { return Ok(Outcome::Conflict(ConflictKind::Content)) };
        if oo == bo {
            return Ok(take(to));
        }
        if to == bo {
            return Ok(take(oo));
        }
        if !mode.is_file() || !bm.is_file() {
            return Ok(Outcome::Conflict(ConflictKind::Content));
        }
        let (Some(b), Some(o), Some(t)) =
            (self.blob_in(repo, &bo, pending).await?, self.blob_in(repo, &oo, pending).await?, self.blob_in(repo, &to, pending).await?)
        else {
            anyhow::bail!("blob missing for 3-way merge");
        };
        if git::is_binary(&b) || git::is_binary(&o) || git::is_binary(&t) {
            return Ok(Outcome::Conflict(ConflictKind::Content));
        }
        // Small files merge inline; big ones off the lander's thread. A side too different from the
        // base to compare is a conflict.
        let lines = |f: &[u8]| f.iter().filter(|&&c| c == b'\n').count();
        let merge = |b: &[u8], o: &[u8], t: &[u8]| (comparable(b, o) && comparable(b, t)).then(|| diffy::merge_bytes(b, o, t).ok()).flatten();
        let merged = if b.len() + o.len() + t.len() < 256 << 10 && lines(&b) + lines(&o) + lines(&t) < 10_000 {
            merge(&b, &o, &t)
        } else {
            tokio::task::spawn_blocking(move || merge(&b, &o, &t)).await?
        };
        match merged {
            Some(m) => {
                let m = Bytes::from(m);
                let oid = Oid::hash_object("blob", &m);
                pending.insert(oid, m);
                Ok(take(oid))
            }
            None => Ok(Outcome::Conflict(ConflictKind::Content)),
        }
    }
}

/// Changesets one rebase replays at most (the lander's own limit is of the same kind).
pub const REBASE_MAX: usize = 250;

/// The paths a branch's commits touched, and their authors (name, email).
type BranchPaths = (std::collections::BTreeSet<crate::RepoPath>, Vec<(String, String)>);

/// Why a rebase stopped short of a result (nothing it made is referenced).
#[derive(Debug, PartialEq, Eq)]
pub enum RebaseStop {
    /// These paths conflict.
    Conflict(Vec<String>),
    /// A merge is in the line (its short id): it can't be replayed here.
    Merge(String),
    /// More than [`REBASE_MAX`] changesets to replay.
    TooLong,
}

impl Store {
    /// A branch squashed (GitHub's "Squash and merge"): one changeset on `base` holding, for every
    /// path the first-parent chain from `head` touched until it reaches `base`'s own first-parent
    /// line (a branch that merged main has its merge base on a merge's other side), what `head` has
    /// there (merges in the line are fine: their files are relative to their first parent too), with
    /// `author`, `committer` and `message`; the line's other authors go in as `Co-authored-by`
    /// trailers (GitHub's). Its tree is `head`'s. More than [`REBASE_MAX`] changesets, or no way
    /// down to `base`'s line, is [`RebaseStop::TooLong`]; nothing changed is `Ok(base)`.
    pub async fn squash(
        &self,
        repo: &str,
        head: &ChangesetId,
        base: &ChangesetId,
        author: crate::model::Signature,
        committer: &crate::model::Signature,
        message: String,
    ) -> anyhow::Result<Result<ChangesetId, RebaseStop>> {
        let (paths, mut others) = match self.branch_paths(repo, head, base)? {
            Ok(found) => found,
            Err(stop) => return Ok(Err(stop)),
        };
        others.retain(|(_, e)| *e != author.email());
        let edits = self.tree_edits(repo, &paths, base, head)?;
        if edits.is_empty() {
            return Ok(Ok(*base));
        }
        let mut message = message;
        if !others.is_empty() {
            // Oldest first, after a blank line: git's trailers.
            message = format!("{}\n\n{}\n", message.trim_end(), others.iter().rev().map(|(n, e)| format!("Co-authored-by: {n} <{e}>")).collect::<Vec<_>>().join("\n"));
        }
        let id = self
            .create_changeset(repo, crate::NewChangeset { base: Some(*base), other_parents: Vec::new(), author, committer: Some(committer.clone()), message, edits })
            .await?;
        Ok(Ok(id))
    }

    /// A merged branch undone (GitHub's Revert button): one changeset on `head` setting every path
    /// the first-parent chain from `head` touched (down to `base`'s line, as [`Store::squash`]
    /// reads it) back to what `base` has there. Landed, the lander merges it 3-way onto the
    /// branch's tip: what landed since on the same files is kept, or it conflicts. Nothing to undo
    /// is `Ok(head)`.
    pub async fn revert_branch(&self, repo: &str, head: &ChangesetId, base: &ChangesetId, author: crate::model::Signature, message: String) -> anyhow::Result<Result<ChangesetId, RebaseStop>> {
        let (paths, _) = match self.branch_paths(repo, head, base)? {
            Ok(found) => found,
            Err(stop) => return Ok(Err(stop)),
        };
        let edits = self.tree_edits(repo, &paths, head, base)?;
        if edits.is_empty() {
            return Ok(Ok(*head));
        }
        let id = self.create_changeset(repo, crate::NewChangeset { base: Some(*head), other_parents: Vec::new(), author, committer: None, message, edits }).await?;
        Ok(Ok(id))
    }

    /// The paths a branch's first-parent chain from `head` touched until it reaches `base`'s own
    /// first-parent line, and its commits' authors (name, email), newest first, once each. More
    /// than [`REBASE_MAX`] changesets, more paths than a comparison may have, or no way down, is
    /// [`RebaseStop::TooLong`].
    fn branch_paths(&self, repo: &str, head: &ChangesetId, base: &ChangesetId) -> anyhow::Result<Result<BranchPaths, RebaseStop>> {
        let mut paths = std::collections::BTreeSet::new();
        let mut authors: Vec<(String, String)> = Vec::new();
        let mut cur = *head;
        let (mut walked, mut held) = (0, 0);
        while cur != *base && !self.is_fp_ancestor(repo, &cur, base)? {
            let m = self.meta_or_404(repo, &cur)?;
            for path in m.cs.files.keys() {
                if paths.insert(path.clone()) {
                    held += crate::change_bytes(path);
                }
            }
            if held > crate::MAX_CHANGES_BYTES {
                return Ok(Err(RebaseStop::TooLong));
            }
            let who = (m.cs.author.name(), m.cs.author.email());
            if !authors.iter().any(|o| o.1 == who.1) {
                authors.push(who);
            }
            walked += 1;
            let Some(p) = m.cs.parents.first().copied() else { return Ok(Err(RebaseStop::TooLong)) };
            if walked > REBASE_MAX {
                return Ok(Err(RebaseStop::TooLong));
            }
            cur = p;
        }
        Ok(Ok((paths, authors)))
    }

    /// The edits that make `paths` in `from`'s tree what they are in `to`'s.
    fn tree_edits(&self, repo: &str, paths: &std::collections::BTreeSet<crate::RepoPath>, from: &ChangesetId, to: &ChangesetId) -> anyhow::Result<Vec<(crate::RepoPath, Edit)>> {
        let overlay = Overlay::default();
        let (was_root, now_root) = (self.root_tree(repo, from)?, self.root_tree(repo, to)?);
        let file = |e: Option<TreeEntry>| e.filter(|e| !e.is_tree());
        let mut edits = Vec::new();
        for path in paths {
            let was = file(self.lookup(repo, was_root, path, &overlay)?);
            let now = file(self.lookup(repo, now_root, path, &overlay)?);
            match now {
                Some(e) if was.as_ref().is_none_or(|w| w.oid != e.oid || w.mode != e.mode) => {
                    let mode = Mode::from_git(&e.mode).ok_or_else(|| anyhow::anyhow!("{path}: a mode git doesn't have"))?;
                    edits.push((path.clone(), Edit::Blob { oid: e.oid, mode }));
                }
                None if was.is_some() => edits.push((path.clone(), Edit::Delete)),
                _ => {}
            }
        }
        Ok(edits)
    }

    /// The first-parent chain from `head` down to `base` (an ancestor of `onto`, their merge base)
    /// replayed onto `onto`, as the lander replays a change it lands: each changeset's files
    /// merged 3-way onto the new parent (taken, dropped when it already has them, merged), its
    /// author and message kept, `committer` its committer. `Err` names the paths that conflict
    /// (nothing is kept but what was made before them, unreferenced). A merge in the chain, or
    /// more than [`REBASE_MAX`] changesets, is an error.
    /// A changeset whose files the new parent has already (one main took) is skipped, as git
    /// skips a commit already upstream.
    pub async fn rebase_onto(&self, repo: &str, head: &ChangesetId, base: &ChangesetId, onto: &ChangesetId, committer: &crate::model::Signature) -> anyhow::Result<Result<ChangesetId, RebaseStop>> {
        let mut chain = Vec::new();
        let mut cur = *head;
        while cur != *base {
            let m = self.meta_or_404(repo, &cur)?;
            if m.cs.parents.len() > 1 {
                return Ok(Err(RebaseStop::Merge(cur.short())));
            }
            let Some(p) = m.cs.parents.first().copied() else { anyhow::bail!("{} has no parent on the way to the merge base", cur.short()) };
            chain.push(m);
            if chain.len() > REBASE_MAX {
                return Ok(Err(RebaseStop::TooLong));
            }
            cur = p;
        }
        chain.reverse();
        let overlay = Overlay::default();
        let file = |e: Option<TreeEntry>| e.filter(|e| !e.is_tree());
        let (mut orig_parent, mut new_parent) = (*base, *onto);
        for m in chain {
            let (was_root, now_root) = (self.root_tree(repo, &orig_parent)?, self.root_tree(repo, &new_parent)?);
            let mut pending = HashMap::new();
            let (mut edits, mut conflicts) = (Vec::new(), Vec::new());
            for (path, change) in &m.cs.files {
                let was = file(self.lookup(repo, was_root, path, &overlay)?);
                let now = file(self.lookup(repo, now_root, path, &overlay)?);
                match self.merge_file(repo, was.as_ref(), change, now.as_ref(), &mut pending).await? {
                    Outcome::Take(FileChange::Modify { blob, mode }) => edits.push((
                        path.clone(),
                        match pending.remove(&blob) {
                            Some(content) => Edit::Write { content, mode },
                            None => Edit::Blob { oid: blob, mode },
                        },
                    )),
                    Outcome::Take(FileChange::Delete) => edits.push((path.clone(), Edit::Delete)),
                    Outcome::Drop => {}
                    Outcome::Conflict(_) => conflicts.push(path.to_string()),
                }
            }
            if !conflicts.is_empty() {
                return Ok(Err(RebaseStop::Conflict(conflicts)));
            }
            // Nothing left of it on the new parent: skipped (the line goes on from it).
            if edits.is_empty() && !m.cs.files.is_empty() {
                orig_parent = m.id;
                continue;
            }
            let message = String::from_utf8_lossy(&m.cs.message).into_owned();
            let made = self
                .create_changeset(
                    repo,
                    crate::NewChangeset { base: Some(new_parent), other_parents: Vec::new(), author: m.cs.author.clone(), committer: Some(committer.clone()), message, edits },
                )
                .await;
            // A file where the new parent has a folder (or the other way): a conflict on those paths.
            new_parent = match made {
                Ok(id) => id,
                Err(e) if e.to_string().contains("a file and a directory have the same path") => return Ok(Err(RebaseStop::Conflict(m.cs.files.keys().map(|p| p.to_string()).collect()))),
                Err(e) => return Err(e),
            };
            orig_parent = m.id;
        }
        Ok(Ok(new_parent))
    }
}
