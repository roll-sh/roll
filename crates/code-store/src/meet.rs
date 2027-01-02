//! Where two histories meet: their best common ancestor (`git merge-base`), found by one walk down
//! both histories at once in generation order (git's `paint_down_to_common`), so its cost is the
//! commits between the two tips and where they meet, never one ancestry walk per commit.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use crate::Store;
use crate::ids::ChangesetId;

const A: u8 = 1;
const B: u8 = 2;
const BOTH: u8 = A | B;

/// What [`Store::meet`] found.
#[derive(Debug, Default)]
pub struct Meeting {
    /// The best common ancestor: the newest (highest generation; a tie, a criss-cross, the
    /// smaller id, to be stable). `None` with no common history or when the walk stopped.
    pub base: Option<ChangesetId>,
    /// The walk stopped before it knew: `b` had more than `own_limit` commits `a` lacks, or it
    /// looked at more than `visit_limit` in all, a commit's further parents too. Nothing may act as if `base` were known.
    pub too_far: bool,
    /// How many of `b`'s commits `a` lacks the walk read (all of them, when it finished).
    pub own: usize,
    /// How many of `a`'s commits `b` lacks the walk read (all of them, when it finished).
    pub theirs: usize,
    reached: HashMap<ChangesetId, u8>,
}

impl Meeting {
    /// Is `id` (a commit the walk read) one `a` has? `None` for a commit it didn't read.
    pub fn a_has(&self, id: &ChangesetId) -> Option<bool> {
        self.reached.get(id).map(|f| f & A != 0)
    }

    /// `b`'s commits that `a` lacks: all of them, unless it's `too_far`.
    pub fn of_b_alone(&self) -> impl Iterator<Item = &ChangesetId> {
        self.reached.iter().filter(|(_, f)| **f == B).map(|(id, _)| id)
    }
}

impl Store {
    /// Where `b` left `a`: their best common ancestor, walking both histories down by generation
    /// until everything left to read is history they share. Each commit is read once, many of a line
    /// in one question.
    pub fn meet(&self, repo: &str, a: &ChangesetId, b: &ChangesetId, own_limit: usize, visit_limit: usize) -> anyhow::Result<Meeting> {
        let mut reached: HashMap<ChangesetId, u8> = HashMap::new();
        let mut done: HashMap<ChangesetId, u8> = HashMap::new();
        // (generation, smaller id first, the flags it was queued with)
        let mut queue: BinaryHeap<(u64, Reverse<ChangesetId>, u8)> = BinaryHeap::new();
        // Queued entries that aren't shared history: the walk ends when none are left.
        let mut live = 0usize;
        let mut ahead = crate::Ahead::default();
        for (id, f) in [(*a, A), (*b, B)] {
            let g = self.meta_or_404(repo, &id)?.generation;
            let now = reached.entry(id).or_default();
            *now |= f;
            queue.push((g, Reverse(id), *now));
            live += usize::from(*now != BOTH);
        }
        let mut out = Meeting::default();
        let mut visits = 0usize;
        while live > 0 {
            let Some((_, Reverse(id), queued)) = queue.pop() else { break };
            live -= usize::from(queued != BOTH);
            let f = reached[&id];
            if done.get(&id) == Some(&f) {
                continue;
            }
            done.insert(id, f);
            let meta = self.meta_or_404(repo, &id)?;
            visits += meta.cs.parents.len().max(1);
            if f == BOTH {
                // The first shared commit out of the queue is the newest: everything newer came out first.
                out.base.get_or_insert(id);
            } else if f == B {
                out.own += 1;
            } else if f == A {
                out.theirs += 1;
            }
            if out.own > own_limit || visits > visit_limit {
                out.too_far = true;
                out.base = None;
                break;
            }
            for p in meta.cs.parents.iter() {
                let was = reached.get(p).copied().unwrap_or(0);
                let now = was | f;
                if now != was {
                    reached.insert(*p, now);
                    self.read_ahead(repo, p, &mut ahead)?;
                    queue.push((self.meta_or_404(repo, p)?.generation, Reverse(*p), now));
                    live += usize::from(now != BOTH);
                }
            }
        }
        out.reached = reached;
        Ok(out)
    }
}
