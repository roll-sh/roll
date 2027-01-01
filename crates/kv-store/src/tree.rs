//! What a database is made of at one moment, and how tables are written.
//!
//! ```text
//! mem                 the newest commits
//! frozen, newest first   on their way out; a large transaction's tables come with one
//! level 0, newest first  runs, one a flush; they overlap
//! levels 1..          one run each, about ten times the one before
//! ```

use crate::codec::{FORMAT, Large, Reader, Value, intact, known, newer, put_bytes, put_uvarint, seal_to, unseal};
use crate::cache::Cache;
use crate::mem::Mem;
use crate::merge::*;
use crate::table::*;
use crate::writes::{OwnDrop, dropped};
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use hashbrown::{HashMap, HashSet};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use tenant_log::Newer;

/// The first deep level gets as large as this many tables.
const LEVEL_TABLES: u64 = 8;
/// Level 0 is merged down once it has this many runs.
const LEVEL0_RUNS: usize = 4;
/// Of a branch's own runs in level 0 one is merged with those newer than it when it has at most so many times what they have together. So each
/// that is left is many times as large as all before it, and there are few; and little is written anew for little.
const NEAR: u64 = 8;
/// So many dropped ranges are remembered of which something lies in tables of the parent's.
const DROPS_KEPT: usize = 32;
/// A table of this part of the full size stays as it is when nothing that comes down a level falls into it. Smaller ones are written anew
/// with what lies beside them: so there's at most one of them between two that stay, and not one more with every merge.
const STAYS: u64 = 2;
/// Indexes kept in the manifest, all together.
const INLINE_INDEXES: usize = 128 << 10;

#[derive(Clone, Default)]
pub struct Levels {
    pub level0: Vec<Run>,
    pub deep: Vec<Run>,
    /// Every commit up to here is in the tables.
    pub covered: u64,
    pub drops: Vec<Dropped>,
    /// Counts changes, for who writes the manifest.
    pub change: u64,
}

pub struct Frozen {
    pub mem: Arc<Mem>,
    /// The last commit in it.
    pub covered: u64,
    /// Written by the commit `covered`, newer than all of `mem` they share a key with.
    pub tables: Option<Run>,
}

#[derive(Clone)]
pub struct Tree {
    pub mem: Arc<Mem>,
    pub frozen: Vec<Arc<Frozen>>,
    pub levels: Arc<Levels>,
    /// All of them, those of `levels` too.
    pub drops: Arc<Vec<Dropped>>,
    /// Tables a job works on, by their ids: they are its alone. They may be gone from `levels` by
    /// now, with a dropped table; what the job makes of them then still has its rows.
    pub claimed: Arc<HashMap<u64, Arc<Table>>>,
}

const STATE: &str = "the manifest of a database's tables";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub format: u32,
    pub level0: Vec<Vec<TableRef>>,
    pub levels: Vec<Vec<TableRef>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drops: Vec<Dropped>,
}

impl Dropped {
    /// The table holds nothing that this doesn't hide.
    fn has_all_of(&self, t: &Table) -> bool {
        t.meta.versions.1 < self.version && t.meta.first >= self.from && t.meta.last < self.to
    }
}

impl Tree {
    /// What isn't in tables yet, the newest first.
    pub fn mems(&self) -> impl Iterator<Item = &Arc<Mem>> {
        std::iter::once(&self.mem).chain(self.frozen.iter().map(|f| &f.mem))
    }

    /// About how many bytes the database is: its tables and large values as they are stored, and the rows that
    /// aren't yet. Not what a drop has taken already, though it may lie there a moment longer.
    pub fn size(&self) -> u64 {
        let written = self.levels.tables().chain(self.frozen.iter().flat_map(|f| f.tables.iter().flat_map(|r| r.iter())));
        let ours: Vec<&Arc<Table>> = written.filter(|t| !self.drops.iter().any(|d| d.has_all_of(t))).collect();
        let tables: u64 = ours.iter().map(|t| t.meta.size).sum();
        let large: u64 = large_sizes(ours.iter().copied()).values().sum();
        let rows = |m: &Mem| m.row_bytes().saturating_sub(self.drops.iter().map(|d| m.row_bytes_of(&d.from, &d.to, d.version)).sum());
        tables + large + (rows(&self.mem) + self.frozen.iter().map(|f| rows(&f.mem)).sum::<usize>()) as u64
    }

    /// `l` are the tables from now on, without what nobody sees.
    pub fn tidied(&mut self, mut l: Levels, oldest: u64) {
        l.tidy(oldest, &self.claimed);
        l.change += 1;
        let later = self.drops.iter().filter(|d| d.version > l.covered);
        self.drops = Arc::new(l.drops.iter().chain(later).cloned().collect());
        self.levels = Arc::new(l);
    }
}

impl Levels {
    pub fn runs(&self) -> impl Iterator<Item = &Run> {
        self.level0.iter().chain(&self.deep)
    }

    pub fn tables(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.runs().flat_map(|r| r.iter())
    }

    pub fn load(state: &serde_json::Value, covered: u64, cache: &Arc<Cache>) -> Result<Self> {
        if state.is_null() {
            return Ok(Self { covered, ..Self::default() });
        }
        // (First: a newer one may have anything beside it.)
        let format = state.get("format").and_then(serde_json::Value::as_u64).map(|f| f.try_into().unwrap_or(u32::MAX));
        Newer::check(STATE, format, FORMAT)?;
        let m: Manifest = known(STATE, serde_json::from_value(state.clone()))?;
        if m.format != FORMAT {
            bail!("{STATE} has format {}", m.format);
        }
        let run = |r: Vec<TableRef>| Arc::new(r.into_iter().map(|t| Table::new(cache, t, None)).collect::<Vec<_>>());
        Ok(Self { level0: m.level0.into_iter().map(run).collect(), deep: m.levels.into_iter().map(run).collect(), covered, drops: m.drops, change: 0 })
    }

    pub fn state(&self) -> Result<tenant_log::State> {
        let mut room = INLINE_INDEXES;
        let mut run = |r: &Run| -> Vec<TableRef> {
            r.iter()
                .map(|t| {
                    let mut m = t.meta.clone();
                    if t.is_inline() || m.index.len() > room {
                        m.index = Bytes::new();
                    }
                    room -= m.index.len();
                    m
                })
                .collect()
        };
        let m = Manifest { format: FORMAT, level0: self.level0.iter().map(&mut run).collect(), levels: self.deep.iter().map(&mut run).collect(), drops: self.drops.clone() };
        let mut refs: HashSet<&str> = HashSet::new();
        for t in self.tables() {
            refs.extend(t.meta.large.keys().map(String::as_str));
            if !t.is_inline() {
                refs.insert(&t.meta.object);
            }
        }
        let mut refs: Vec<String> = refs.into_iter().map(String::from).collect();
        refs.sort_unstable();
        Ok(tenant_log::State { state: serde_json::to_value(&m)?, covered: self.covered, refs })
    }

    /// Objects of large values of which less than half is used: worth moving.
    pub fn sparse(&self) -> HashSet<String> {
        let mut all: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
        for (o, l) in self.tables().flat_map(|t| &t.meta.large) {
            let a = all.entry(o).or_default();
            *a = (a.0 + l.used, l.size);
        }
        all.into_iter().filter(|(_, (used, size))| used * 2 < *size).map(|(o, _)| o.to_string()).collect()
    }

    pub fn remove(&mut self, ids: &HashSet<u64>) {
        for run in self.level0.iter_mut().chain(&mut self.deep) {
            if run.iter().any(|t| ids.contains(&t.id)) {
                *run = Arc::new(run.iter().filter(|t| !ids.contains(&t.id)).cloned().collect());
            }
        }
        self.level0.retain(|r| !r.is_empty());
    }

    /// Put `tables` into a deep level, where nothing overlaps them.
    pub fn insert(&mut self, level: usize, tables: Vec<Arc<Table>>) {
        while self.deep.len() <= level {
            self.deep.push(Run::default());
        }
        let mut run: Vec<_> = self.deep[level].iter().cloned().chain(tables).collect();
        run.sort_by(|a, b| a.meta.first.cmp(&b.meta.first));
        debug_assert!(run.windows(2).all(|t| t[0].meta.last < t[1].meta.first), "tables of level {level} overlap");
        self.deep[level] = run.into();
    }

    /// Forget dropped tables, and drops that have nothing left to hide from anyone, here or in what
    /// is being made of the `claimed`.
    pub fn tidy(&mut self, oldest: u64, claimed: &HashMap<u64, Arc<Table>>) {
        let due: Vec<Dropped> = self.drops.iter().filter(|d| d.version <= oldest).cloned().collect();
        if due.is_empty() {
            return;
        }
        for run in self.level0.iter_mut().chain(&mut self.deep) {
            let gone = |t: &Arc<Table>| due.iter().any(|d| d.has_all_of(t));
            if run.iter().any(gone) {
                *run = Arc::new(run.iter().filter(|t| !gone(t)).cloned().collect());
            }
        }
        self.level0.retain(|r| !r.is_empty());
        let mut drops = std::mem::take(&mut self.drops);
        drops.retain(|d| d.version > oldest || self.tables().chain(claimed.values()).any(|t| t.is_cut_by(&d.from, &d.to, d.version)));
        // (A later one of the same range hides all that this one does.)
        drops.retain(|d| !due.iter().any(|l| l.version > d.version && l.from <= d.from && l.to >= d.to));
        self.drops = drops;
    }

    /// Whether there is a table that [`Levels::tidy`] would forget.
    pub fn has_gone(&self, oldest: u64) -> bool {
        self.drops.iter().any(|d| d.version <= oldest && self.tables().any(|t| d.has_all_of(t)))
    }

    /// How many of the newest runs of level 0 have nothing of another database's.
    fn own_runs(&self, ours: &dyn Fn(&str) -> bool) -> usize {
        self.level0.iter().take_while(|r| r.iter().all(|t| t.is_of(ours))).count()
    }

    /// Level 0 only goes down whole.
    fn level0_down(&self) -> Option<Job> {
        let all = || self.level0.iter().flat_map(|r| r.iter());
        let from = all().map(|t| &t.meta.first).min()?.clone();
        let to = crate::after(all().map(|t| &t.meta.last).max()?);
        let under = self.deep.first().map_or_else(Vec::new, |r| r.iter().filter(|t| t.overlaps(&from, &to)).cloned().collect());
        Some(Job { above: self.level0.clone(), under, level: 0, from, to, frees: false, leaves: Default::default(), stays: false })
    }

    /// What level 0 needs once it has many runs. A whole database has it go down. Of a branch only its own count, and **what it shares with its
    /// parent stays where it is until the branch has written about as much as it would take over of that**: what is written anew is its own.
    /// Until then its runs are merged among themselves.
    fn level0_next(&self, ours: &dyn Fn(&str) -> bool) -> Option<Job> {
        let own = self.own_runs(ours);
        if own < LEVEL0_RUNS {
            return None;
        }
        let job = self.level0_down()?;
        let sizes: Vec<u64> = self.level0[..own].iter().map(|r| bytes_of(r.iter())).collect();
        if job.shared(ours) <= sizes.iter().sum() {
            return Some(job);
        }
        let last = (1..own).rev().find(|i| sizes[*i] <= NEAR * sizes[..*i].iter().sum::<u64>())?;
        Some(self.among_themselves(last + 1, job))
    }

    /// `job` is to take level 0 down: the newest `runs` of it only become one, and stay there.
    fn among_themselves(&self, runs: usize, job: Job) -> Job {
        Job { above: self.level0[..runs].to_vec(), under: Vec::new(), stays: true, ..job }
    }

    /// `ours`: which objects are this database's own, and not another's of which it is a branch.
    fn pick(&self, oldest: u64, table_bytes: usize, ours: &dyn Fn(&str) -> bool) -> Option<Job> {
        if let Some(job) = self.level0_next(ours) {
            return Some(job);
        }
        let down = |level: usize, t: &Arc<Table>| {
            let (from, to) = (t.meta.first.clone(), crate::after(&t.meta.last));
            let under = self.deep.get(level + 1).map_or_else(Vec::new, |r| r.iter().filter(|t| t.overlaps(&from, &to)).cloned().collect());
            Job { above: vec![Arc::new(vec![t.clone()])], under, level: level + 1, from, to, frees: false, leaves: Default::default(), stays: false }
        };
        let mut most = LEVEL_TABLES * table_bytes as u64;
        for (level, run) in self.deep.iter().enumerate() {
            let own = || run.iter().filter(|t| t.is_of(ours));
            let size = bytes_of(own());
            if size > most {
                // The table that costs least to move.
                let jobs = own().map(|t| down(level, t)).filter(|j| j.shared(ours) <= size);
                if let Some(job) = jobs.min_by_key(|j| bytes_of(j.under.iter()) * 16 / j.above[0][0].meta.size.max(1)) {
                    return Some(job);
                }
            }
            most = most.saturating_mul(10);
        }
        // Tables a drop has cut through keep it from being forgotten. (For its parent's a branch remembers it, unless those get many.)
        let many = self.drops.len() > DROPS_KEPT;
        self.drops.iter().filter(|d| d.version <= oldest).find_map(|d| {
            let cut = |t: &Arc<Table>| t.is_cut_by(&d.from, &d.to, d.version);
            if self.level0.iter().any(|r| r.iter().any(cut)) {
                let job = self.level0_down()?;
                let own = &self.level0[..self.own_runs(ours)];
                if many || job.shared(ours) <= bytes_of(own.iter().flat_map(|r| r.iter())) {
                    return Some(job);
                }
                if let Some(last) = own.iter().rposition(|r| r.iter().any(cut)) {
                    return Some(self.among_themselves(last + 1, job));
                }
            }
            self.deep.iter().enumerate().find_map(|(level, run)| {
                let t = run.iter().find(|t| (many || t.is_of(ours)) && cut(t))?;
                let (from, to) = (t.meta.first.clone(), crate::after(&t.meta.last));
                Some(Job { above: Vec::new(), under: vec![t.clone()], level, from, to, frees: false, leaves: Default::default(), stays: false })
            })
        })
    }
}

fn bytes_of<'a>(tables: impl Iterator<Item = &'a Arc<Table>>) -> u64 {
    tables.map(|t| t.meta.size).sum()
}

/// Merge `above` and `under` into level `level` (of the deep ones).
pub struct Job {
    pub above: Vec<Run>,
    pub under: Vec<Arc<Table>>,
    pub level: usize,
    pub from: Bytes,
    pub to: Bytes,
    /// It's done ahead of time, for what it frees ([`Tree::pick_freeing`]).
    pub frees: bool,
    pub leaves: Leaves,
    /// What it makes goes to level 0, where the last of its runs was: there is more below that it overlaps, or in older runs.
    pub stays: bool,
}

/// Objects of large values that what is still used of them is to leave.
#[derive(Default)]
pub struct Leaves {
    pub objects: HashSet<String>,
    used: u64,
    /// Of that what is used of others' objects.
    shared: u64,
}

/// What makes a full database smaller.
pub enum Frees {
    /// Its memory is to be written out first: what it deletes lies in tables. The merge that comes after that writes so many bytes.
    Flush(u64),
    Merge(Job),
}

/// About what merging so many `deletions` with tables of `bytes` and `rows` frees, if that is worth writing `cost` anew.
fn worth(deletions: u64, bytes: u64, rows: u64, cost: u64, shared: u64) -> Option<u64> {
    let frees = (u128::from(deletions) * u128::from(bytes) / u128::from(rows.max(1))).min(bytes.into()) as u64;
    is_worth(frees, cost, shared)
}

/// What is left of what it `frees` once that is its own which was `shared` before.
fn is_worth(frees: u64, cost: u64, shared: u64) -> Option<u64> {
    let frees = frees.saturating_sub(shared);
    (frees > 0 && frees.saturating_mul(crate::freeing::WORTH) >= cost).then_some(frees)
}

impl Job {
    /// About what it writes.
    pub fn bytes(&self) -> u64 {
        bytes_of(self.tables()) + self.leaves.used
    }

    /// And what of that is another database's until then, which doesn't count for this one.
    fn shared(&self, ours: &dyn Fn(&str) -> bool) -> u64 {
        bytes_of(self.tables().filter(|t| !t.is_of(ours))) + self.leaves.shared
    }

    pub fn tables(&self) -> impl Iterator<Item = &Arc<Table>> + Clone {
        self.above.iter().flat_map(|r| r.iter()).chain(&self.under)
    }

    /// Without those tables of its level that nothing from above falls into, which are returned, the first first: they stay what they are,
    /// and no new one may reach across one of them ([`Out::around`]). A key that is written with every commit and lies far from the
    /// others would have all between them written anew each time.
    pub async fn leave(&mut self, table_bytes: usize) -> Result<Vec<Arc<Table>>> {
        // (What is to go to level 0 was chosen for what is deleted in it.)
        if self.stays || self.above.is_empty() {
            return Ok(Vec::new());
        }
        let stays: Vec<Arc<Table>> = self.under.iter().filter(|t| t.meta.size * STAYS >= table_bytes as u64).cloned().collect();
        let above: Vec<Arc<Table>> = self.above.iter().flat_map(|r| r.iter()).cloned().collect();
        let mut met = HashSet::new();
        for some in above.chunks(8) {
            met.extend(futures::future::try_join_all(some.iter().map(|t| t.falls_into(&stays))).await?.into_iter().flatten());
        }
        let left: Vec<Arc<Table>> = stays.into_iter().filter(|t| !met.contains(&t.id)).collect();
        self.under.retain(|t| !left.iter().any(|l| l.id == t.id));
        Ok(left)
    }

    /// How many are read side by side.
    pub fn runs(&self) -> usize {
        self.above.len() + usize::from(!self.under.is_empty())
    }

    /// From the first to the last key of all it merges. Those of its level reach beyond `from..to`, which is where something comes down.
    fn reach(&self) -> Option<(&Bytes, Bytes)> {
        Some((self.tables().map(|t| &t.meta.first).min()?, crate::after(self.tables().map(|t| &t.meta.last).max()?)))
    }

    /// Whether anything in `levels` lies below it that may be deleted by what it merges: then its deletions stay. For a key that it doesn't
    /// come across there they'd be gone, and what they delete would be back.
    pub fn has_below(&self, levels: &Levels) -> bool {
        let Some((from, to)) = self.reach() else { return false };
        match self.stays {
            // (What it leaves out of level 0 and of its level is older too.)
            true => levels.tables().any(|t| t.overlaps(from, &to) && !self.tables().any(|mine| mine.id == t.id)),
            false => levels.deep.iter().skip(self.level + 1).flat_map(|r| r.iter()).any(|t| t.overlaps(from, &to)),
        }
    }

    /// Nothing to merge with: the table only moves.
    pub fn is_move(&self, drops: &[Dropped]) -> bool {
        self.under.is_empty() && self.above.len() == 1 && self.level > 0 && !drops.iter().any(|d| d.from < self.to && self.from < d.to)
    }
}

impl Tree {
    /// What to merge next, if anything, and if nobody else works on it.
    pub fn pick(&self, oldest: u64, table_bytes: usize, ours: &dyn Fn(&str) -> bool) -> Option<Job> {
        self.levels.pick(oldest, table_bytes, ours).filter(|j| !j.tables().any(|t| self.claimed.contains_key(&t.id)))
    }

    /// Tables whose deletions aren't known: of every level that has anything below it, the upper ones first.
    pub fn uncounted(&self) -> Vec<Arc<Table>> {
        let l = &self.levels;
        let lowest = l.deep.iter().rposition(|r| !r.is_empty()).unwrap_or(0);
        l.level0.iter().chain(&l.deep[..lowest.min(l.deep.len())]).flat_map(|r| r.iter()).filter(|t| t.deletions().is_none()).cloned().collect()
    }

    /// What frees most for what it writes, if anything is worth it: bringing deletions to the rows they delete. Only those that
    /// everybody sees who reads at `oldest`: another's rows have to stay. An object that isn't `ours` is another database's, of which this
    /// is a branch: what is written anew of it counts for this one from then on.
    pub fn pick_freeing(&self, oldest: u64, ours: &dyn Fn(&str) -> bool) -> Option<Frees> {
        let l = &self.levels;
        let deletions = |t: &Arc<Table>| t.deletions().filter(|_| t.meta.versions.1 <= oldest).unwrap_or(0);
        let all = |tables: &mut dyn Iterator<Item = &Arc<Table>>| tables.fold((0, 0), |(b, r), t| (b + t.bytes(), r + t.meta.rows));
        let below = |level: usize, from: &Bytes, to: &Bytes| all(&mut l.deep.iter().skip(level).flat_map(|r| r.iter()).filter(|t| t.overlaps(from, to)));
        let under = |level: usize, from: &Bytes, to: &Bytes| -> Vec<Arc<Table>> {
            l.deep.get(level).map_or_else(Vec::new, |r| r.iter().filter(|t| t.overlaps(from, to)).cloned().collect())
        };
        let mut best: Option<(u64, u64, Frees)> = None;
        let mut take = |frees: u64, cost: u64, what: Frees| {
            let better = best.as_ref().is_none_or(|(f, c, _)| u128::from(frees) * u128::from(*c) > u128::from(*f) * u128::from(cost));
            if better {
                best = Some((frees, cost.max(1), what));
            }
        };
        // All that lies above the deep levels goes down together.
        let in_memory: u64 = self.mems().map(|m| m.deletions(oldest)).sum();
        let above = in_memory + l.level0.iter().flat_map(|r| r.iter()).map(deletions).sum::<u64>();
        if above > 0 {
            let first = l.level0.iter().flat_map(|r| r.first()).map(|t| t.meta.first.clone()).chain(self.mems().filter_map(|m| m.first_key())).min();
            let last = l.level0.iter().flat_map(|r| r.last()).map(|t| t.meta.last.clone()).chain(self.mems().filter_map(|m| m.last_key())).max();
            if let (Some(from), Some(last)) = (first, last) {
                let to = crate::after(&last);
                let job = Job { above: l.level0.clone(), under: under(0, &from, &to), level: 0, from, to, frees: true, leaves: Default::default(), stays: false };
                let (b0, r0) = all(&mut l.level0.iter().flat_map(|r| r.iter()));
                let (b, r) = below(0, &job.from, &job.to);
                // (What is deleted may never have been written out.)
                let (bm, rm) = self.mems().fold((0, 0), |(b, r), m| (b + m.row_bytes() as u64, r + m.rows()));
                let cost = job.bytes() + bm;
                if let Some(frees) = worth(above, bm + b0 + b, rm + r0 + r, cost, job.shared(ours)) {
                    take(frees, cost, if in_memory > 0 { Frees::Flush(cost) } else { Frees::Merge(job) });
                } else if job.shared(ours) > 0 {
                    // Too much of it is the parent's. What this branch wrote is merged among itself then, and stays above that.
                    let above: Vec<Run> = l.level0[..l.own_runs(ours)].to_vec();
                    // (What lies in a deep level may only come up if nothing newer stays between.)
                    let under = if above.len() == l.level0.len() { job.under.iter().filter(|t| t.is_of(ours)).cloned().collect() } else { Vec::new() };
                    // Only those count that lie above something here: the oldest run's are for the parent's rows, and stay.
                    let over = if under.is_empty() { above.len().saturating_sub(1) } else { above.len() };
                    let deleted = in_memory + above[..over].iter().flat_map(|r| r.iter()).map(deletions).sum::<u64>();
                    let job = Job { above, under, stays: true, ..job };
                    let (b, r) = all(&mut job.tables());
                    let cost = job.bytes() + bm;
                    // (Once it's one run it's done: the deletions stay, for the parent's rows.)
                    if (in_memory > 0 || job.runs() > 1)
                        && let Some(frees) = worth(deleted, bm + b, rm + r, cost, 0)
                    {
                        take(frees, cost, if in_memory > 0 { Frees::Flush(cost) } else { Frees::Merge(job) });
                    }
                }
            }
        }
        for (level, run) in l.deep.iter().enumerate() {
            for t in run.iter().filter(|t| deletions(t) > 0) {
                let (from, to) = (t.meta.first.clone(), crate::after(&t.meta.last));
                let (b, r) = below(level + 1, &from, &to);
                // (With nothing below, they and what they delete are in this table: an open snapshot kept both.)
                let (job, b, r) = match b {
                    0 => (Job { above: Vec::new(), under: vec![t.clone()], level, from, to, frees: true, leaves: Default::default(), stays: false }, t.bytes(), t.meta.rows),
                    _ => (Job { above: vec![Arc::new(vec![t.clone()])], under: under(level + 1, &from, &to), level: level + 1, from, to, frees: true, leaves: Default::default(), stays: false }, b, r),
                };
                let cost = job.bytes();
                if let Some(frees) = worth(deletions(t), b, r, cost, job.shared(ours)) {
                    take(frees, cost, Frees::Merge(job));
                }
            }
        }
        // What is deleted of large values lies in their objects until nothing of those is used any more. So what is used leaves them.
        let mut objects: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
        for (o, u) in l.tables().flat_map(|t| &t.meta.large) {
            let all = objects.entry(o).or_default();
            *all = (all.0 + u.used, u.size);
        }
        // (Of an object that others use too it's a part that goes: once all have left it.)
        let left = |tables: &mut dyn Iterator<Item = &Arc<Table>>| {
            let (mut frees, mut leaves) = (0, Leaves::default());
            for (o, u) in tables.flat_map(|t| &t.meta.large) {
                let (all, size) = objects[o.as_str()];
                let unused = size.saturating_sub(all);
                if unused > 0 && unused.saturating_mul(crate::freeing::WORTH) >= all {
                    frees += (u128::from(unused) * u128::from(u.used) / u128::from(all.max(1))) as u64;
                    leaves.used += u.used;
                    leaves.shared += if ours(o) { 0 } else { u.used };
                    leaves.objects.insert(o.clone());
                }
            }
            (frees, leaves)
        };
        let (frees, leaves) = left(&mut l.level0.iter().flat_map(|r| r.iter()));
        if frees > 0
            && let Some(job) = l.level0_down()
        {
            let job = Job { frees: true, leaves, ..job };
            let cost = job.bytes();
            if let Some(frees) = is_worth(frees, cost, job.shared(ours)) {
                take(frees, cost, Frees::Merge(job));
            }
        }
        for (level, run) in l.deep.iter().enumerate() {
            for t in run.iter().filter(|t| !t.meta.large.is_empty()) {
                let (frees, leaves) = left(&mut std::iter::once(t));
                let (from, to) = (t.meta.first.clone(), crate::after(&t.meta.last));
                let job = Job { above: Vec::new(), under: vec![t.clone()], level, from, to, frees: true, leaves, stays: false };
                let cost = job.bytes();
                if let Some(frees) = is_worth(frees, cost, job.shared(ours)) {
                    take(frees, cost, Frees::Merge(job));
                }
            }
        }
        best.map(|b| b.2).filter(|f| !matches!(f, Frees::Merge(j) if j.tables().any(|t| self.claimed.contains_key(&t.id))))
    }

    /// Whether anything is deleted in it that would make room, worth it or not.
    pub fn has_deletions(&self) -> bool {
        self.mems().any(|m| m.deletions(u64::MAX) > 0) || self.levels.tables().any(|t| t.deletions().is_some_and(|n| n > 0)) || {
            let mut unused: BTreeMap<&str, u64> = BTreeMap::new();
            for (o, u) in self.levels.tables().flat_map(|t| &t.meta.large) {
                let left = unused.entry(o).or_insert(u.size);
                *left = left.saturating_sub(u.used);
            }
            unused.into_values().any(|n| n > 0)
        }
    }

    /// Everything it holds from `from` to `to`, a head each.
    pub fn heads(&self, from: &Bytes, to: &Bytes, backward: bool, rows: usize, window: usize) -> Vec<Head> {
        let mut out = Vec::new();
        let mut mem = |m: &Arc<Mem>| {
            if !m.is_empty() {
                out.push(Head::mem(m.clone(), from, to, backward, rows));
            }
        };
        mem(&self.mem);
        self.frozen.iter().for_each(|f| mem(&f.mem));
        for r in self.frozen.iter().filter_map(|f| f.tables.as_ref()).chain(self.levels.runs()) {
            if r.iter().any(|t| t.overlaps(from, to)) {
                out.push(Head::run(r.clone(), from, to, backward, window));
            }
        }
        out
    }

    /// Whether a commit after `since` changed a key in `from..to`; also true if that isn't known in
    /// memory any more.
    pub fn changed_since(&self, from: &Bytes, to: &Bytes, since: u64) -> bool {
        self.levels.covered > since
            || self.frozen.iter().any(|f| f.covered > since && (f.tables.is_some() || f.mem.changed_since(from, to, since)))
            || self.mem.changed_since(from, to, since)
    }

    /// The version of `key` that `snapshot` sees.
    pub async fn get(&self, key: &[u8], snapshot: u64) -> Result<Option<Value>> {
        let seen = |hit: Option<(u64, Value)>| hit.filter(|(v, x)| *x != Value::Delete && !hidden(&self.drops, key, *v, snapshot)).map(|h| h.1);
        if let Some(hit) = self.mem.get(key, snapshot) {
            return Ok(seen(Some(hit)));
        }
        let mut unread = Vec::new();
        // Newest first, so the first that has it is right. From the first that has to be read on,
        // all are read together.
        let mut look = |run: &Run| -> Result<Option<(u64, Value)>> {
            let i = partition(run.len(), |i| run[i].meta.last < key);
            let Some(t) = run.get(i) else { return Ok(None) };
            match t.peek(key, snapshot)? {
                Known::Absent => {}
                Known::Found(v, x) if unread.is_empty() => return Ok(Some((v, x))),
                _ => unread.push(t.clone()),
            }
            Ok(None)
        };
        let mut found = None;
        for f in &self.frozen {
            if let Some(r) = &f.tables {
                found = look(r)?;
            }
            if found.is_none() {
                found = f.mem.get(key, snapshot);
            }
            if found.is_some() {
                break;
            }
        }
        if found.is_none() {
            for r in self.levels.runs() {
                found = look(r)?;
                if found.is_some() {
                    break;
                }
            }
        }
        if unread.is_empty() {
            return Ok(seen(found));
        }
        let read = futures::future::try_join_all(unread.iter().map(|t| t.get(key, snapshot))).await?;
        // `found` may be from a frozen memtable older than an unread table.
        Ok(seen(read.into_iter().flatten().chain(found).max_by_key(|h| h.0)))
    }

    /// Rows and bytes from `from` to `to`, by the indexes.
    pub async fn estimate(&self, from: &Bytes, to: &Bytes, most: usize) -> Result<(u64, u64)> {
        let (mut rows, mut bytes) = (0, 0);
        for m in std::iter::once(&self.mem).chain(self.frozen.iter().map(|f| &f.mem)) {
            let (r, b) = m.estimate(from, to, most);
            rows += r;
            bytes += b;
        }
        for t in self.frozen.iter().filter_map(|f| f.tables.as_ref()).chain(self.levels.runs()).flat_map(|r| r.iter()) {
            if !t.overlaps(from, to) {
                continue;
            }
            if t.meta.first >= *from && t.meta.last < *to {
                rows += t.meta.rows;
                bytes += t.meta.size;
                continue;
            }
            let index = t.index().await?;
            let n = index.blocks.len();
            let (lo, hi) = (index.block_of(from).unwrap_or(n), index.block_of(to).unwrap_or(n));
            if lo == hi {
                // Within a block: look, if it costs nothing.
                let Some(e) = index.blocks.get(lo) else { continue };
                let part = t.block_cached(&index, lo).map_or(u64::from(e.rows) / 8 + 1, |b| (b.lower_bound(to) - b.lower_bound(from)) as u64);
                rows += part;
                bytes += part * u64::from(e.raw) / u64::from(e.rows.max(1));
            } else {
                let half = |i: usize| index.blocks.get(i).map_or(0, |b| u64::from(b.rows) / 2);
                rows += index.blocks[lo..hi].iter().map(|b| u64::from(b.rows)).sum::<u64>() - half(lo) + half(hi);
                bytes += index.blocks[lo..hi].iter().map(|b| u64::from(b.raw)).sum::<u64>();
            }
        }
        Ok((rows, bytes))
    }
}

/// Which versions a merge keeps.
pub struct Keep {
    /// The moments somebody may read at, newest first: the last commit plain reads saw when the
    /// merge began, and every open snapshot. Later commits may each become such a moment.
    pub snapshots: Vec<u64>,
    pub drops: Vec<Dropped>,
    /// Nothing older lies below what is written: a deletion nobody has to see can go.
    pub bottom: bool,
}

impl Keep {
    fn oldest(&self) -> u64 {
        self.snapshots[self.snapshots.len() - 1]
    }

    /// `versions`, newest first, without those nobody can see.
    fn filter(&self, key: &[u8], versions: &mut Vec<(u64, Value)>) {
        let (settled, oldest) = (self.snapshots[0], self.oldest());
        if versions.len() > 1 || !self.drops.is_empty() {
            let mut keep: Vec<bool> = versions.iter().map(|v| v.0 > settled).collect();
            for s in &self.snapshots {
                if let Some(i) = versions.iter().position(|v| v.0 <= *s)
                    && !hidden(&self.drops, key, versions[i].0, *s)
                {
                    keep[i] = true;
                }
            }
            let mut keep = keep.into_iter();
            versions.retain(|_| keep.next() == Some(true));
        }
        if self.bottom && versions.last().is_some_and(|v| v.1 == Value::Delete && v.0 <= oldest) {
            versions.pop();
        }
    }
}

/// How new tables are written.
pub struct Out<'a> {
    pub cache: &'a Arc<Cache>,
    pub tenant: &'a tenant_log::Tenant,
    pub options: &'a crate::StoreOptions,
    /// Objects of large values that are mostly unused: what is used of them moves.
    pub sparse: HashSet<String>,
    /// About how much is written.
    pub bytes: usize,
    /// The sizes of the objects of large values the input uses.
    pub sizes: BTreeMap<String, u64>,
    /// A transaction's own changes: only the newest of each key, which doesn't say its version, and
    /// without what these drops took.
    pub own: Option<&'a [OwnDrop]>,
    /// Tables that stay where the new ones go, the first first: none has a key of what is written between its first and its last, and no
    /// new one is to reach across it.
    pub around: Vec<Arc<Table>>,
    /// Counters end a table, for a deep level: they come with every commit, and the rows beside them in it would be written anew each time.
    pub counters_apart: bool,
}

/// The sizes of the objects of large values `tables` use.
pub fn large_sizes<'a>(tables: impl Iterator<Item = &'a Arc<Table>>) -> BTreeMap<String, u64> {
    tables.flat_map(|t| t.meta.large.iter().map(|(o, l)| (o.clone(), l.size))).collect()
}

/// Merge `heads` into new tables, in object storage when this returns.
pub async fn write(heads: Vec<Head>, keep: Option<&Keep>, out: &Out<'_>) -> Result<Vec<Arc<Table>>> {
    let mut merge = Merge::new(heads, false);
    let (mut key, mut versions) = (Vec::new(), Vec::new());
    let mut tables = Vec::new();
    let mut table = TableWriter::new(out.options.block_bytes, out.bytes.min(out.options.table_bytes));
    let mut large = LargeWriter { out, object: None, bytes: Vec::new() };
    // Every drop that is so old that nobody sees behind it has been carried out in what is written.
    let carried_out = keep.map_or(0, |k| k.drops.iter().map(|d| d.version).filter(|v| *v <= k.oldest()).max().unwrap_or(0));
    let mut blocks = 0;
    let mut around = out.around.iter().peekable();
    let mut counters = false;
    while merge.next_all(&mut key, &mut versions).await? {
        match keep {
            Some(k) => k.filter(&key, &mut versions),
            None => {
                versions.truncate(1);
                versions.retain(|v| !out.own.is_some_and(|drops| dropped(drops, &key, v.0 - OWN)));
            }
        }
        if versions.is_empty() {
            continue;
        }
        let is_counter = key.starts_with(crate::db::COUNTER);
        let mut across = out.counters_apart && counters && !is_counter;
        counters = is_counter;
        while around.next_if(|t| t.meta.first < key).is_some() {
            across = true;
        }
        if table.size() >= out.options.table_bytes || (across && !table.is_empty()) {
            large.flush().await?;
            tables.push(store(std::mem::replace(&mut table, TableWriter::new(out.options.block_bytes, out.bytes.min(out.options.table_bytes))), carried_out, out).await?);
        }
        for (version, value) in versions.drain(..) {
            let version = if out.own.is_some() { 0 } else { version };
            let value = match value {
                Value::Put(b) if b.len() >= out.options.large_value => Value::Large(large.add(&b).await?),
                Value::Large(l) if Cache::is_local(&l.object) => Value::Large(large.bring(&l).await?),
                Value::Large(l) if out.sparse.contains(&*l.object) => Value::Large(large.add(&read_large(out.cache, &l).await?).await?),
                v => v,
            };
            table.add(&key, version, &value)?;
        }
        // Packing a block is a good moment to let others run.
        if table.size() >> 15 != blocks {
            blocks = table.size() >> 15;
            tokio::task::yield_now().await;
        }
    }
    large.flush().await?;
    if !table.is_empty() {
        tables.push(store(table, carried_out, out).await?);
    }
    Ok(tables)
}

async fn store(table: TableWriter, dropped: u64, out: &Out<'_>) -> Result<Arc<Table>> {
    let deletions = table.deletions;
    let (bytes, mut meta) = table.finish()?;
    meta.dropped = dropped;
    for (o, l) in &mut meta.large {
        if Cache::is_local(o) {
            bail!("a table would name {o}, a file of this machine");
        }
        // A new one is all this table's.
        l.size = out.sizes.get(o).copied().unwrap_or(l.used);
    }
    let inline = out.options.inline_bytes;
    if bytes.len() <= inline || meta.index.len() > inline {
        meta.index = Bytes::new();
    }
    if bytes.len() <= inline {
        // (It stays, and what it was written in is larger.)
        meta.inline = Bytes::copy_from_slice(&bytes);
    } else {
        meta.object = out.tenant.new_key("table");
        out.cache.objects().put(&meta.object, bytes).await?;
    }
    let table = Table::new(out.cache, meta, None);
    table.has_deletions(deletions);
    Ok(table)
}

/// Large values, together in objects of about a table's size.
struct LargeWriter<'a> {
    out: &'a Out<'a>,
    object: Option<Arc<str>>,
    bytes: Vec<u8>,
}

impl LargeWriter<'_> {
    async fn add(&mut self, value: &[u8]) -> Result<Large> {
        self.room(value.len()).await?;
        self.fits(value.len() + 4);
        let stored = seal_to(&mut self.bytes, value)?;
        self.added(stored, value.len().try_into()?).await
    }

    /// One that is sealed already, in a file of its transaction.
    async fn bring(&mut self, l: &Large) -> Result<Large> {
        self.room(l.stored as usize).await?;
        let sealed = self.out.cache.read_large(&l.object, l.offset..l.offset + u64::from(l.stored)).await?;
        intact(&sealed).with_context(|| format!("a large value in {}", l.object))?;
        // (Nobody else has it: the first of an object is where it is to go.)
        if self.bytes.is_empty() {
            self.bytes = sealed.into();
        } else {
            self.fits(sealed.len());
            self.bytes.extend_from_slice(&sealed);
        }
        self.added(l.stored as usize, l.raw).await
    }

    /// What is here goes first if so much more would be too much together.
    async fn room(&mut self, more: usize) -> Result<()> {
        if !self.bytes.is_empty() && self.bytes.len() + more > self.out.options.table_bytes { self.flush().await } else { Ok(()) }
    }

    /// Place for `more` beside what is here: for the whole object at once, as growing takes it twice.
    fn fits(&mut self, more: usize) {
        let need = self.bytes.len() + more;
        if self.bytes.capacity() < need && !self.bytes.is_empty() {
            self.bytes.reserve_exact(need.max(self.out.options.table_bytes) - self.bytes.len());
        }
    }

    /// The last `stored` bytes are a value.
    async fn added(&mut self, stored: usize, raw: u32) -> Result<Large> {
        let object = self.object.get_or_insert_with(|| self.out.tenant.new_key("large").into()).clone();
        let l = Large { local: None, object, offset: (self.bytes.len() - stored) as u64, stored: stored.try_into()?, raw };
        if self.bytes.len() >= self.out.options.table_bytes {
            self.flush().await?;
        }
        Ok(l)
    }

    async fn flush(&mut self) -> Result<()> {
        if let Some(object) = self.object.take() {
            self.out.cache.objects().put(&object, std::mem::take(&mut self.bytes).into()).await?;
        }
        Ok(())
    }
}

pub async fn read_large(cache: &Cache, l: &Large) -> Result<Bytes> {
    let (range, raw) = (l.offset..l.offset + u64::from(l.stored), l.raw as usize);
    let read = if l.is_whole() { unseal(&cache.read_large(&l.object, range).await?, raw) } else { cache.unpack_large(&l.object, range, raw).await };
    read.with_context(|| format!("a large value in {}", l.object))
}

/// A commit in the log: records one after the other, each a kind and what it has. The kinds of
/// [`Value`] are rows, then there are:
const DROP: u8 = 16;
/// Tables written ahead of the commit, as JSON.
const TABLES: u8 = 17;

#[derive(Default)]
pub struct Commit {
    pub rows: Vec<(Bytes, Value)>,
    pub drops: Vec<(Bytes, Bytes)>,
    pub tables: Vec<TableRef>,
}

/// A value from this size is a piece of its own.
const PIECE: usize = 64 << 10;

impl Commit {
    /// Its encoding, in pieces that follow each other: large values as they are, not copied.
    pub fn pieces(&self) -> Result<Vec<Bytes>> {
        let size = self.rows.iter().map(|(k, v)| k.len() + 12 + if v.size() < PIECE { v.size() } else { 0 }).sum();
        let (mut all, mut out) = (Vec::new(), Vec::with_capacity(size));
        for (k, v) in &self.rows {
            out.push(v.kind());
            put_bytes(&mut out, k);
            match v {
                Value::Delete => {}
                Value::Put(b) if b.len() >= PIECE => {
                    put_uvarint(&mut out, b.len() as u64);
                    all.extend([Bytes::copy_from_slice(&out), b.clone()]);
                    out.clear();
                }
                v => put_bytes(&mut out, &v.payload()),
            }
        }
        for (from, to) in &self.drops {
            out.push(DROP);
            put_bytes(&mut out, from);
            put_bytes(&mut out, to);
        }
        if !self.tables.is_empty() {
            out.push(TABLES);
            put_bytes(&mut out, &serde_json::to_vec(&self.tables)?);
        }
        all.push(out.into());
        Ok(all)
    }

    pub fn decode(frame: &Bytes) -> Result<Self> {
        let mut r = Reader::new(frame);
        let mut c = Self::default();
        while r.left() > 0 {
            match r.u8()? {
                DROP => c.drops.push((r.bytes()?, r.bytes()?)),
                TABLES => c.tables = known("a commit's tables", serde_json::from_slice(&r.bytes()?))?,
                // (Before anything of it is read: it may have another form.)
                kind if kind > 2 => return Err(newer(format!("a record of kind {kind} in the log")).into()),
                kind => {
                    let key = r.bytes()?;
                    let payload = if kind == Value::Delete.kind() { Bytes::new() } else { r.bytes()? };
                    c.rows.push((key, Value::from_parts(kind, payload)?));
                }
            }
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tenant_log::{is_damage, is_newer};

    /// What this release writes it reads, and what a newer one adds to it, wherever it does, is refused as that: not passed over, and
    /// no damage. (A rollback, or a node that is still the older one, meets it.)
    #[tokio::test]
    async fn what_a_newer_release_adds_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().into())).unwrap();
        let cache = Cache::new(objects, 1 << 20, None, None).unwrap();
        let state = json!({
            "format": 1,
            "level0": [[{ "object": "o", "size": 9, "index_at": 4, "index_raw": 5, "rows": 1, "first": "YQ", "last": "Yg", "versions": [1, 2], "large": { "l": { "used": 1, "size": 2 } } }]],
            "levels": [],
            "drops": [{ "from": "YQ", "to": "Yg", "version": 3 }]
        });
        let load = |s: &serde_json::Value| Levels::load(s, 0, &cache);
        assert_eq!(load(&state).unwrap().tables().count(), 1);
        for at in ["", "/level0/0/0", "/level0/0/0/large/l", "/drops/0"] {
            let mut s = state.clone();
            s.pointer_mut(at).unwrap()["more"] = json!(0);
            let e = load(&s).err().unwrap_or_else(|| panic!("{at}: passed over"));
            assert!(is_newer(&e) && !is_damage(&e), "{at}: {e:#}");
        }
        // Whatever else is there.
        let e = load(&json!({ "format": 7, "tables": "elsewhere" })).err().unwrap();
        assert!(is_newer(&e) && format!("{e:#}").contains("version is 7"), "{e:#}");
        // Not everything that can't be read is newer.
        assert!(is_damage(&load(&json!({ "format": 1, "level0": [] })).err().unwrap()));

        let large = Value::Large(Large { local: None, object: "l".into(), offset: 1, stored: 2, raw: 3 });
        let tables = vec![serde_json::from_value(state["level0"][0][0].clone()).unwrap()];
        let c = Commit { rows: vec![("a".into(), Value::Put("b".into())), ("c".into(), large.clone()), ("d".into(), Value::Delete)], drops: vec![("e".into(), "f".into())], tables };
        let frame: Bytes = c.pieces().unwrap().concat().into();
        assert_eq!(Commit::decode(&frame).unwrap().rows, c.rows);
        let record = |kind: u8, parts: &[&[u8]]| {
            let mut out = vec![kind];
            parts.iter().for_each(|p| put_bytes(&mut out, p));
            out
        };
        let mut table = state["level0"][0][0].clone();
        table["more"] = json!(0);
        for (what, more) in [
            ("a kind of record", vec![18, 255]),
            ("a field of a table", record(TABLES, &[json!([table]).to_string().as_bytes()])),
            ("more behind a large value's place", record(1, &[b"g", &[&large.payload()[..], b"!"].concat()])),
        ] {
            let e = Commit::decode(&[&frame[..], &more].concat().into()).err().unwrap_or_else(|| panic!("{what}: passed over"));
            assert!(is_newer(&e) && !is_damage(&e), "{what}: {e:#}");
        }
        assert!(is_damage(&Commit::decode(&frame.slice(..frame.len() - 1)).err().unwrap()));
    }
}
