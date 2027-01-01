//! One log a node for many tenants, with object storage as the source of truth
//! (docs/databases/README.md, "tenant-log").
//!
//! ```text
//! dblog/seg/<node>.<random>/<seq>.zst   segments: frames of many tenants, or a fence
//! dblog/idx/<node>.<random>/<seq>.zst   what 256 segments hold, by tenant
//! dblog/t/<tenant>/manifest.json        state, frames after it, history, owner
//! dblog/t/<tenant>/o/…                  the product's own immutable objects
//! dblog/t/<tenant>/h/…                  the log's own: frames and states kept for the tenant
//! dblog/t/<tenant>/b/<child>            a branch was made from it
//! ```
//!
//! # Who may commit
//!
//! A tenant's manifest names the log its owner writes to, or none. If it names none, everything
//! acknowledged is in the manifest and what that refers to: the tenant sleeps, or its owner commits
//! by writing the manifest.
//!
//! **The manifest decides.** Every write of it is a compare-and-swap on the version the writer read.
//! Of two that go on from the same version one succeeds, whatever either believes about its lease.
//! So these need nobody's leave:
//! - *Opening a tenant that sleeps writes nothing.* The handle reads what the manifest says; its
//!   first write makes it the owner, or fails because someone else wrote. Until then it can't know
//!   of another owner, so its answers are as current as the caller's lease, which the caller checks
//!   when it answers: also that a commit is stored. Then what was acknowledged was stored before the
//!   next holder of the lease opened the tenant, and is in what that one read ([`Tenant`]).
//! - *The first commits of a wake ([`Tuning::swaps`]) are writes of the manifest* with the frames in
//!   it (in an object beside it beyond 32 KiB). They are durable with it, and it still names no log.
//! - *Closing then writes nothing.* The next opener has no log to look into, because no frame of the
//!   tenant is in one: frames go to a log only once the manifest that names it is stored. So waking,
//!   committing once and sleeping is one PUT, and less there can't be: a commit has to be stored.
//!
//! An owner whose write fails has to tell a takeover from lesser things. Every owner's write leaves a
//! new random mark, and whoever changes something the owner needn't know (retention, history past
//! it, that there is a branch) leaves the mark alone. The mark of the very write says that it went
//! through and only the answer was lost; the mark it started from says that it may go on from what
//! is there now; any other is another owner's (`tenant::Shared::write`).
//!
//! **From the third commit on frames go into the node's log**, shared with all its tenants: the
//! manifest that holds that commit names the log and the last segment started, and closing takes the
//! name out again. Every process writes a log of its own, numbered create-only objects without
//! gaps: segment `s` may be started before `s - 1` is stored (four at a time), but a frame is
//! acknowledged only when every segment up to its own is resolved, in order, and every frame of its
//! tenant before it is stored. An upload whose answer is lost is sent again with the same bytes under
//! the same number until storage says whose they are, so it can't be stored twice or be taken for
//! lost. For the same reason one that takes long may be sent a second time at once: whichever
//! arrives first counts.
//!
//! If the manifest names the log of an owner A, that one may be alive. A new owner B
//! 1. swaps the manifest: the epoch goes up. From here on no manifest write of A's succeeds.
//! 2. creates a **fence**, an object that names the tenant and B's epoch, at the first free number
//!    `k` of A's log.
//! 3. reads the tenant's frames of A's epoch before `k`.
//!
//! *Nothing A acknowledged is lost, and A acknowledges nothing more.* When the fence is created,
//! `k` is free and everything before it exists. A resolves its segments in order, so what it
//! acknowledged is before `k`, where B reads it. To go on A has to resolve `k`: it finds the fence
//! and drops the tenant. What A had in flight behind `k` may be stored, but is after the fence, so
//! neither B nor any later reader counts it, and A never acknowledges it.
//!
//! *The other tenants of A's log notice nothing.* A stores the frames it meant for `k`, without the
//! lost tenant's, under its next number. A reader puts frames in order by their number (they
//! are numbered by tenant) and stops at a gap: a frame after one wasn't acknowledged. This is why
//! a takeover costs one object, however many tenants the old owner has; and takeovers of many
//! tenants of one log at a time share their fences and what they read of it.
//!
//! *A fence goes some time, its meaning doesn't.* It is deleted a quarantine after nobody needs it to
//! read by, and number `k` would be free again. An owner that was quiet since could acknowledge there
//! what nobody will ever read. So a log goes on only as long as it goes on: if it stored nothing for a
//! quarter of the quarantine, by whichever of this process's steady and wall clocks says more
//! ([`tuning::Moment`]: one stands still in a suspended machine, the other may be set back), or gave a
//! segment up, the process starts a log of a new name. Every tenant commits into its manifest again,
//! whose swap decides, and names that one. What is stored more than half a quarantine after the upload
//! before it began isn't acknowledged, and the log and all its tenants are given up. The other quarter
//! is what the clocks of two nodes may differ.
//!
//! That is the first net. A machine that was suspended may wake up with both clocks wrong. So a fence that
//! no index covers stays for thirty quarantines: until then the writer finds it at `k`, whatever it
//! believes the time to be. (One that an index covers it has met: it writes the index.)
//!
//! *One case rests on the clocks alone.* A manifest is stored later than a quarantine after it was built, or after
//! an object that it names first, by a machine whose two clocks both don't say so, and nobody else wrote it
//! meanwhile. It may name an object that is gone. If it is the one that names the log, segments behind the number it
//! names may be gone too: what is acknowledged in the log after that can be lost, since the next owner takes the first
//! gap for the end. It takes a suspension of more than a day in the middle of that one write, and a wall clock that is
//! still wrong after it. S3 refuses even that write, as it takes no request whose signature is more than 15 minutes
//! off: object_store's own retries keep the signature from before the suspension, and the log's second try
//! (`Log::twice`), which signs anew, does so by the wrong clock. (With a right one it isn't sent: each try looks at the
//! clocks first.) What is left is a clock that is set right between that look and the signature, and storage that
//! doesn't look at when a request was signed.
//!
//! *A lost answer.* An owner that finds another's mark in the manifest may have written before that one
//! without hearing of it. So every manifest has the last mark of each of the eight owners before: if
//! its own last write is there, the commit is stored and the next owner has it; if not, and there
//! weren't more owners since, it isn't. What went to the log is stored for certain if it was before the fence, and not
//! if the fence was met first. In the cases left the answer is [`Error::Unknown`].
//!
//! *A takeover is short.* It reads the indexes since the segment the manifest names, so an owner whose
//! manifest names one far back writes it anew ([`Tuning::reach`]), also if the tenant is only read
//! from: that is noticed when the log finishes an index, and costs nothing on a node that is quiet.
//!
//! *Standing still is no danger to a reader, whatever its clocks say.* It lists the indexes and then the
//! segments, and may be suspended in between, or before its fence arrives, until numbers it took for the
//! end of the log were used and collected. But of what a manifest leads to a segment goes only once an index covers it,
//! and that index stays as long as the manifest leads there. So the last thing a reader does is to ask for
//! indexes once more: is there a new one, it reads again, and a fence it put before that is none.
//!
//! *Every reader sees the same end.* The first fence in a log that names the tenant with a later epoch than
//! a run of frames ends that run, for every reader, always the same. If B dies before it wrote a
//! manifest that lists the frames, that still names A's log, and the next owner finds the same ones.
//!
//! A tenant opened twice in one process doesn't need the fence: the process forgets the first
//! handle and what it hadn't uploaded, and waits for what it had.
//!
//! # Branches
//!
//! A branch reads its parent's manifest and, if it names a log, the segments its owner wrote since.
//! What was acknowledged before the call is in one of them, whatever the owner does meanwhile:
//! advance (the segments stay for the quarantine) or lose the tenant (the new owner replays the same
//! frames). Only an owner whose manifest doesn't name the log any more takes the tenant out of the
//! log's index, so a manifest that changed so meanwhile is read again. The branch's frames out of
//! shared segments are copied into its manifest (or an object if there are many); everything else it
//! shares with its parent by key.
//!
//! # What is kept, and for whom
//!
//! Segments are shared, so nothing long-lived may point into them. When a tenant advances or closes,
//! its frames in segments are dropped, or, for its history or because its state doesn't cover them
//! yet, copied to storage of its own: into the manifest up to 32 KiB, into an object beyond. So a
//! segment is needed only by tenants that are open (or crashed) and have frames in it their state
//! doesn't cover. What a tenant's retention costs is in its own objects; what a long-open tenant
//! that never advances holds is the segments its frames are in, not the log.
//!
//! Who stops needing an object **notes** that in the log before the manifest without it is stored.
//! [`Log::collect_garbage`] gathers the notes, waits for the [`LogConfig::quarantine`], and deletes
//! those keys then that no manifest of the tenant or of what was branched from it names. It looks at
//! nothing else, so tenants that sleep cost it nothing.
//! - *Nothing needed is deleted.* A key that left a tenant's state never comes back to it. A branch
//!   may take it from a manifest it read before: once it's stored, it looks whether its parent names
//!   that still, and begins again if not. A manifest is stored within a quarter of it after its note, or the note is
//!   written again. If the manifest was never stored the key is still named, and stays.
//! - *What nobody ever named* (a product's or the log's object whose manifest wasn't stored) goes a
//!   quarantine after its key was given out. So a state that names it first isn't stored any more once that is half
//!   a quarantine ago, by either of this process's clocks, or once the wall clock was set back by as much: a machine
//!   may be suspended between the two. The tenant is given up, and its next open has everything from the log. It is noted
//!   when the handle goes. If the process dies: the next owner of a tenant whose manifest names a log
//!   has it searched for. Only an object stored while the manifest named none is missed, until the
//!   tenant is deleted.
//! - *Segments* are needed by tenants whose manifest names their log. Those are found in the log
//!   itself: before a manifest names a log, the log's next segment is told to list the tenant. So a
//!   pass that sees any segment after the named one knows the tenant. And since readers take the
//!   first free number for the end of a log, no segment without an index goes while a manifest names
//!   its log from before it. An index stays as long as any segment in it is needed: it tells whose.
//! - *History* that ends while its tenant sleeps is let go by a pass; that it will end was noted when
//!   it began.
//! - *A deleted tenant's* manifest stays, without a state, until nothing branched from it exists.
//!
//! **Nothing is deleted on the word of the past alone.** What an earlier pass found is why this one looks,
//! and says since when. That something isn't needed is what this pass has read itself: the manifests, and
//! for a segment its entry in the index or its own header. If a pass dies after it wrote the book, what
//! it hadn't deleted yet is found again, and judged again.
//!
//! # No key comes back
//!
//! A key that is deleted and written again could be deleted for what it was. So, for every key there is:
//!
//! | Key | Why it is never written again, or what if it is |
//! | --- | --- |
//! | `seg/<log>/<number>` | A log's name has 64 random bits and is this process's alone. Its writer uses each number once: where a fence was, it meets that, or has left the log before the fence can be gone. Two fences may take turns at one number of a dead log, but the end of a log isn't deleted while a manifest names it from before. An upload that was given up may arrive late: it is judged as any segment that is new. |
//! | `idx/<log>/<number>` | One task writes it, and again only with the same bytes. Late, it is judged as one that is new. |
//! | `gc/book.zst` | Only ever swapped for the version that was read. Deleted by hand, it costs the notes it had. |
//! | `t/<tenant>/manifest.json` | Swapped, or created where nothing is. A deleted tenant's stays until nothing needs it; then the name is free, and who takes it begins with an epoch (the time) later than all before it. A swap that arrives late finds another version, or nothing. |
//! | `t/<tenant>/o/…` | [`Tenant::new_key`] gives it out: the time, 32 random bits for each handle, and a count. A product writes no other. Sent twice, the bytes are the same. |
//! | `t/<tenant>/h/…` | The time and 64 random bits, for one object. |
//! | `t/<tenant>/b/<branch>` | Written again if a branch's name is used again. The new one looks for it after its manifest is stored, and puts it back if the old one's end took it along. |
//!
//! # What has to agree
//!
//! Who needs an object is written where it's needed, and found from where it lies. For each such pair,
//! both sides are there or neither is needed:
//!
//! | Names it | Leads there | Holds because |
//! | --- | --- | --- |
//! | a manifest's frames in a segment | the entry in the segment's header, then in its index | an index goes only when nothing in its block is needed, and its block's segments with it or before |
//! | a manifest's log, from a segment on | the entry the next segment of that log has for it | the log is told before the manifest is stored, and says it even if the tenant is gone or a fence comes first |
//! | the same | every index from there on, and every later number | they stay for the earliest of those who name the log |
//! | a manifest without a log | nothing: it has no frame in a segment | such a manifest is only written with all frames in storage of the tenant's own |
//! | a branch's shared keys | the note at its parent, the parent's mark that there are branches, and the parent's manifest | made in that order before the branch, and gone after it |
//! | a list of the log's own (`h/`) | the keys in it | both are judged in one pass, and written down before either goes |
//! | a note of what isn't needed any more | the segment it's in | that goes only once the note is in the book |
//!
//! A pass checks what it comes across of this before it deletes anything: a segment whose index is gone,
//! a named log, segment or object that isn't there, one it is about to delete although some manifest
//! it read names it, a branch its parent doesn't know, a manifest it can't read. Then nothing goes
//! that this may concern, in this pass and every one after it, until someone has looked:
//! - *of a log* whose index is gone, or in which a tenant is that can't tell what it needs: none of it.
//!   Other logs say themselves who needs them.
//! - *of a tenant*: nothing of its own, and nothing of those it was branched from, step by step, since
//!   a branch needs only what is its own or its ancestors'. Nor of a tenant that has such a branch.
//!
//! ([`Collected::held`] says what and why.)
//!
//! # What it costs while nothing happens
//!
//! Nothing: there is no task, timer or request unless frames wait to be stored. A tenant that isn't
//! open has no trace in memory.

mod count;
mod failure;
#[cfg(test)]
mod formats;
mod gc;
mod manifest;
mod ranges;
mod reader;
mod segment;
mod tenant;
mod tuning;
mod writer;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use manifest::{Known, Manifest, now_ms};
use segment::Note;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tenant::{Held, Shared, Spare, Step};
use tuning::{HashSet, Moment, tuning};

pub use failure::{Newer, for_the_log, is_damage, is_newer};
pub use manifest::is_own;
#[doc(hidden)]
pub use tuning::Tuning;
pub use writer::Log;

/// `most`, or up to a quarter less, always the same for this id. For what a product does after so much: databases that began together
/// (a node was replaced) and write alike would come to it at the same moment, and all their commits would wait for the processors.
pub fn apart(id: &str, most: u64) -> u64 {
    use std::hash::BuildHasher;
    let of = tuning::HashMap::<(), ()>::default().hasher().hash_one(id) % 256;
    most - (u128::from(most) * u128::from(of) / 1024) as u64
}

/// A position in a tenant's own stream of frames: 1 for its first, no gaps. 0: before any.
pub type Lsn = u64;

/// The biggest frame.
pub const MAX_FRAME: usize = 1 << 30;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another node opened the tenant since: drop it here at once, acknowledge nothing more.
    #[error("another node took {0} over")]
    Fenced(String),
    /// Another node opened the tenant since, or storage doesn't answer ([`LogConfig::answer`]), and this
    /// node can't tell whether the commit it was asked about is stored: maybe. Drop the tenant as for
    /// [`Error::Fenced`], which says that it isn't stored; and don't tell anyone to try again.
    #[error("what was last committed to {0} may be stored or not")]
    Unknown(String),
    #[error("{0} doesn't exist")]
    NotFound(String),
    #[error("{0} exists already")]
    Exists(String),
    /// The moment asked for is older than the history kept, or in the future.
    #[error("{0}")]
    OutOfHistory(String),
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

impl Error {
    /// What is stored has a version that this release doesn't know ([`Newer`]).
    pub fn is_newer(&self) -> bool {
        matches!(self, Error::Storage(e) if is_newer(e))
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// It isn't storage's fault, nor what is stored: another time it goes ([`pg_storage::Passing`]).
fn passing(why: String) -> Error {
    Error::Storage(pg_storage::Passing(why).into())
}

#[derive(Clone, Debug)]
pub struct LogConfig {
    /// The least time between the starts of two uploads while commits keep coming, on average: a node
    /// that wrote less for a while goes faster for some hundred uploads, where waiting would bring
    /// no more commits together.
    pub min_gap: Duration,
    /// Upload before the gap is over once this much waits. Also what a segment holds, about.
    pub flush_bytes: usize,
    /// Appends wait while more than this isn't stored (object storage is slow).
    pub max_pending_bytes: usize,
    /// How long an object nobody references is kept before it's deleted.
    pub quarantine: Duration,
    /// How long a commit is waited for. After that nobody knows yet whether it will be stored
    /// ([`Error::Unknown`]), though the log goes on trying: a client can't wait for hours.
    pub answer: Duration,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { min_gap: Duration::from_millis(50), flush_bytes: 4 << 20, max_pending_bytes: 64 << 20, quarantine: Duration::from_secs(86_400), answer: Duration::from_secs(60) }
    }
}

/// A tenant's state as its product last stored it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The product's own description (its layers or SSTs, format version, …).
    pub state: serde_json::Value,
    /// Every frame up to here is in `state`.
    pub covered: Lsn,
    /// The keys of all objects `state` needs, a parent's included.
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub lsn: Lsn,
    /// When it was appended (Unix ms): what a restore to a moment goes by.
    pub at_ms: i64,
    pub payload: Bytes,
}

/// A moment in a tenant's history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum At {
    Now,
    Lsn(Lsn),
    /// The last frame at or before this (Unix ms).
    Ms(i64),
}

/// What a pass of [`Log::collect_garbage`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    /// Objects deleted.
    pub gone: u64,
    /// When (Unix ms) the next pass has something to do even if nothing is written until then: a
    /// quarantine is over, or some history. None: never.
    pub next_ms: Option<i64>,
    /// What it left alone, and will until a person has looked, each with why
    /// (docs/databases/garbage.md). A hundred at most.
    pub held: Vec<String>,
    /// What it left alone because a newer release wrote it, each with why: nothing has to be done about that. Its garbage goes
    /// once a node that knows it has the turn.
    pub newer: Vec<String>,
    /// It didn't look at anything, as a newer release wrote what the passes know. Then an empty [`Collected::held`] says nothing.
    pub blind: bool,
    /// Who pays for what a tenant doesn't need itself any more: news of those this pass looked at, and once
    /// more of those the last one did, in case nobody heard it. What was said of others still holds.
    pub kept: Vec<Kept>,
    /// Tenants that sleep and whose history this collection made shorter, with what each stores of its own now
    /// ([`Log::stored_bytes`]). Said once more a quarantine later, in case nobody heard it. Whoever opened
    /// one meanwhile knows better: what it says when it closes is newer.
    pub shorter: Vec<(String, u64)>,
}

/// Objects of a tenant that is deleted, or has branches, which only branches need.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub of: String,
    /// Bytes by tenant, each object on one: the oldest there is of those branched from `of`, at any depth, that
    /// need it. Empty: nothing is kept for others.
    pub by: Vec<(String, u64)>,
}

/// Requests made to object storage, for metering and the budget's tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub puts: u64,
    pub gets: u64,
    pub deletes: u64,
    pub lists: u64,
    pub bytes_put: u64,
    pub bytes_got: u64,
}

/// What [`Log::open`] found: the stored state, and the frames after it, in order.
pub struct Opened {
    pub tenant: Tenant,
    pub state: State,
    pub replay: futures::stream::BoxStream<'static, Result<Frame>>,
}

impl Log {
    /// Make a tenant. `id` is `<product>/<database id>`. [`Error::Exists`] if there is one, or was
    /// one until a while ago.
    pub async fn create(&self, id: &str, state: State, retention: Duration) -> Result<()> {
        manifest::check_id(id)?;
        let m = Manifest::new(Known { state, sizes: Vec::new() }, now_ms(), retention.as_millis() as i64);
        match self.objects().put_new(&manifest::manifest_key(id), m.json()?).await? {
            Some(_) => Ok(()),
            None => Err(Error::Exists(id.into())),
        }
    }

    /// Open a tenant. The owner is whoever writes first ([`Tenant`]); if the last one didn't close it
    /// in good order, this takes it over at once: every write of another node's fails from here on.
    /// If it's open in this process, that handle is fenced. [`Error::Fenced`] if another node takes it over at
    /// the same time, a moment later: that one has it.
    pub async fn open(self: &Arc<Self>, id: &str) -> Result<Opened> {
        self.open_with(id, |_| {}).await
    }

    /// Like [`Log::open`]. `found` gets the stored state as soon as it's read. For a tenant that was
    /// closed that is all there is to do; for one whose owner died it's some round trips before this
    /// returns: a product starts to fetch what it will need, and answers nothing from it until then.
    pub async fn open_with(self: &Arc<Self>, id: &str, found: impl FnOnce(&State)) -> Result<Opened> {
        self.take(id, false, found).await
    }

    /// Like [`Log::open_with`]. `claim`: once this returns, whoever opened the tenant before the claim was stored,
    /// on any node, can't write it any more, also if none of them wrote to a log yet. (Without it the first to
    /// write goes on, and that may be a node that lost its lease and doesn't know it yet. The same holds for
    /// one that opens it without a claim after this one's was stored, even before this returns.)
    /// One write of the manifest more: for a node that takes over from one that may still have it open, not
    /// for a tenant that nobody had.
    pub async fn open_claiming(self: &Arc<Self>, id: &str, claim: bool, found: impl FnOnce(&State)) -> Result<Opened> {
        self.take(id, claim, found).await
    }

    /// `claim`: also one that names no log of another's is written.
    async fn take(self: &Arc<Self>, id: &str, claim: bool, found: impl FnOnce(&State)) -> Result<Opened> {
        manifest::check_id(id)?;
        self.evict(id, None);
        // What that open had on its way ends first.
        let turn = self.turn(id);
        let _turn = turn.lock.lock().await;
        self.evict(id, None);
        let (mark, mut tries, mut found) = ((tuning().random)(), 0, Some(found));
        let (m, version, claimed) = loop {
            let started = self.started();
            let (m, version) = manifest::read(self.objects(), id).await?;
            if let Some(found) = found.take() {
                found(&m.state);
            }
            // It names a log that this process writes to, or none: nobody has to be kept from writing.
            let ours = m.run.as_ref().is_none_or(|r| *r.log == *self.name());
            let (mut m, version, claimed) = if ours && !claim || m.wrote == mark {
                let claimed = m.wrote == mark;
                (m, version, claimed)
            } else {
                let mut next = m;
                next.next_owner();
                (next.wrote, next.made) = (mark, (tuning().random)());
                let put = self.objects().put_if(&manifest::manifest_key(id), next.json()?, Some(&version)).await;
                tries += 1;
                match put {
                    Ok(Some(version)) => (next, version, true),
                    // Someone wrote it meanwhile.
                    Ok(None) if tries < 100 => continue,
                    Err(_) if tries < 6 => {
                        tokio::time::sleep(Duration::from_millis(50 << tries)).await;
                        continue;
                    }
                    Ok(None) => return Err(passing(format!("{id} is being opened over and over"))),
                    Err(e) => return Err(e.into()),
                }
            };
            let Some(run) = m.run.clone() else { break (m, version, claimed) };
            let new = if ours {
                self.resolved(started).await;
                self.reader(&run.log).read(id, &run).await
            } else {
                self.reader(&run.log).seal(id, &run, m.epoch).await
            };
            // That may have taken any time. If someone else had the tenant meanwhile and stored a state, what
            // it had in the log may be gone, and what was read there be too little.
            if self.objects().version(&manifest::manifest_key(id)).await?.as_ref() != Some(&version) {
                // Whoever took it after this open did goes on, or the two would take it from each other for ever.
                // (The owner before is refused by now, in its log too.)
                if claimed && manifest::read_any(self.objects(), id).await?.is_some_and(|(now, _)| now.wrote != mark) {
                    new?;
                    return Err(Error::Fenced(id.into()));
                }
                tries += 1;
                if tries >= 100 {
                    return Err(passing(format!("{id} is being opened over and over")));
                }
                continue;
            }
            let end = m.end();
            reader::join(&mut m.pieces, end, new?)?;
            // Its owner may have died between storing an object and naming it.
            drop(self.note(Note { tenant: id.into(), ms: now_ms(), keys: Vec::new(), search: true }));
            break (m, version, claimed);
        };
        let id: Arc<str> = id.into();
        let state = m.state.clone();
        let pieces = m.pieces.iter().filter(|p| p.last > state.covered).cloned().collect();
        let replay = manifest::replay(self.objects().clone(), pieces, state.covered);
        let (handle, status) = self.opened(&id, &m);
        let held = tokio::sync::Mutex::new(Held { m, version, claimed, swaps: 0, tried: Vec::new() });
        let spare = Spare::new(self, &id);
        let shared = Arc::new(Shared { log: self.clone(), id, handle, status, held, spare, keeps: AtomicI64::new(i64::MAX), replays: AtomicU64::new(tuning().replay) });
        self.known_as(&shared);
        Ok(Opened { tenant: Tenant { shared, keys: AtomicU64::new(1), random: (tuning().random)() as u32 }, state, replay })
    }

    /// Take a tenant from whoever has it open, without opening it: from here on no write of theirs
    /// succeeds. Opening alone does that only to an owner that writes to a log.
    pub async fn fence(self: &Arc<Self>, id: &str) -> Result<()> {
        let tenant = match self.take(id, true, |_| {}).await {
            Ok(o) => o.tenant,
            // Someone else did it too, a moment later.
            Err(Error::Fenced(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        // That is done, whatever becomes of this: whoever has it now opened it later. But it should name
        // no log that nobody writes to.
        if let Err(e) = tenant.close().await {
            tracing::debug!(error = %e, tenant = id, "a tenant was fenced, and not closed");
        }
        Ok(())
    }

    /// A tenant's manifest with every frame acknowledged before this call, without taking it over.
    async fn look(&self, id: &str) -> Result<Manifest> {
        for _ in 0..20 {
            let (mut m, version) = manifest::read(self.objects(), id).await?;
            let Some(run) = m.run.clone() else { return Ok(m) };
            let end = m.end();
            // If it's open here: what it has stored since the manifest, unless that was written just now.
            let here = self.fresh_of(id, run.epoch).filter(|f| *run.log == *self.name() && f.first().is_none_or(|p| p.first <= end + 1));
            let remote = here.is_none();
            let read = match here {
                Some(fresh) => Ok(fresh),
                None => self.reader(&run.log).read(id, &run).await,
            };
            // If its owner left the log meanwhile, its frames aren't found by way of the log's index any
            // more, also if it's back by now: then the manifest names the log from a later segment on.
            if self.objects().version(&manifest::manifest_key(id)).await?.as_ref() != Some(&version) {
                let (now, _) = manifest::read(self.objects(), id).await?;
                if !remote || now.run.as_ref() != Some(&run) {
                    continue;
                }
            }
            reader::join(&mut m.pieces, end, read?)?;
            return Ok(m);
        }
        Err(passing(format!("{id} changes faster than it can be read")))
    }

    /// A new tenant with `from`'s state at `at`: only a manifest is written (and a note beside
    /// `from`'s, whose first branch it says; frames of the log beyond 32 KiB go into an object).
    /// `from` may be open,
    /// here or elsewhere; what it has acknowledged before the call is in the branch ([`At::Now`]).
    /// After an [`Error::Storage`] it may be there all the same: delete it, or try another name.
    pub async fn branch(self: &Arc<Self>, from: &str, to: &str, at: At, retention: Duration) -> Result<()> {
        manifest::check_id(to)?;
        let (key, note) = (manifest::manifest_key(to), manifest::child_key(from, to));
        let spare = Spare::new(self, to);
        let mut stored = None;
        for _ in 0..20 {
            let m = match self.branched(from, to, at, retention, &spare).await {
                Ok(m) => m,
                Err(e) => {
                    // Nobody knows of it yet.
                    if stored.is_some() {
                        self.objects().delete(&key).await?;
                    }
                    return Err(e);
                }
            };
            // In this order: whoever collects garbage looks for branches where the manifest says there are.
            self.objects().put(&note, Bytes::new()).await?;
            let Some(version) = self.objects().put_if(&key, m.json()?, stored.as_ref()).await? else { return Err(Error::Exists(to.into())) };
            // One of the same name that went just now took its note along.
            if !self.objects().exists(&note).await? {
                self.objects().put(&note, Bytes::new()).await?;
            }
            // From here on a pass knows what the branch needs. What the parent names still was never free to go
            // before that, however long this took: what it lets go of it never names again.
            let shared = m.keys().into_iter().filter(|k| manifest::parse_key(k).is_none_or(|k| k.0 != to)).collect();
            if self.leads_to(from, shared).await? {
                spare.named(m.keys());
                return Ok(());
            }
            stored = Some(version);
        }
        self.objects().delete(&key).await?;
        Err(passing(format!("{from} changes faster than a branch can be made")))
    }

    /// Whether the manifest of `id` names all of `keys`, or lists of the log's own that it names do.
    async fn leads_to(&self, id: &str, mut keys: HashSet<String>) -> Result<bool> {
        let mut next = manifest::read_any(self.objects(), id).await?.map_or(Vec::new(), |m| m.0.keys());
        while !keys.is_empty() && !next.is_empty() {
            next.iter().for_each(|k| _ = keys.remove(k));
            if keys.is_empty() {
                break;
            }
            let lists = futures::stream::iter(next.into_iter().filter(|k| manifest::lists(k))).map(|k| async move { anyhow::Ok(match self.objects().get(&k).await? { Some(raw) => manifest::keys_in(&k, &raw)?, None => Vec::new() }) });
            next = lists.buffer_unordered(16).try_collect::<Vec<_>>().await?.concat();
        }
        Ok(keys.is_empty())
    }

    /// The manifest of a branch `to`, from what `from` is now. `from` says from here on that it has some.
    async fn branched(self: &Arc<Self>, from: &str, to: &str, at: At, retention: Duration, spare: &Spare) -> Result<Manifest> {
        let parent = self.look(from).await?;
        let (state, state_ms, pieces) = parent.at(self.objects(), from, at).await?;
        let mut m = Manifest::new(state, state_ms, retention.as_millis() as i64);
        (m.pieces, m.parent) = (pieces, Some(from.into()));
        m.stored = spare.keys.clone();
        m.settle(self.objects(), to, Lsn::MAX).await?;
        if !parent.branched {
            self.edit(from, |m| m.branched = true).await?;
        }
        Ok(m)
    }

    /// The oldest moment [`Log::branch`] can go back to (Unix ms).
    pub async fn oldest_ms(&self, id: &str) -> Result<i64> {
        Ok(manifest::read(self.objects(), id).await?.0.oldest_ms())
    }

    /// History past it goes when the tenant next stores a state, closes, or garbage is collected.
    pub async fn set_retention(self: &Arc<Self>, id: &str, retention: Duration) -> Result<()> {
        self.edit(id, |m| m.retention_ms = retention.as_millis() as i64).await?;
        drop(self.note(Note { tenant: id.into(), ms: now_ms(), keys: Vec::new(), search: false }));
        Ok(())
    }

    /// Bytes stored for the tenant: those of its own making that it needs, and all it needs. What a
    /// branch shares with its parent is the parent's. One GET, however many branches there are;
    /// [`Tenant::close`] says it for nothing.
    pub async fn stored_bytes(&self, id: &str) -> Result<(u64, u64)> {
        let w = manifest::read(self.objects(), id).await?.0.weight(id)?;
        Ok((w.0, w.1))
    }

    /// What [`Log::stored_bytes`] would say of its own making with a history of each of `retentions`, once the rest of it
    /// is gone ([`Log::set_retention`]), and the retention it has now. One GET.
    pub async fn weigh(&self, id: &str, retentions: &[Duration]) -> Result<(Duration, Vec<u64>)> {
        let m = manifest::read(self.objects(), id).await?.0;
        let now = now_ms();
        let with = |r: &Duration| {
            let mut m = m.clone();
            m.retention_ms = r.as_millis() as i64;
            m.trim(now);
            Ok(m.weight(id)?.0)
        };
        Ok((Duration::from_millis(m.retention_ms.max(0) as u64), retentions.iter().map(with).collect::<Result<_>>()?))
    }

    /// Its objects go with a later [`Log::collect_garbage`], those a branch needs stay. Ok also if there is
    /// no such tenant, or it is deleted already: then nothing that was asked for before and arrives late
    /// can make it either, for a quarantine.
    pub async fn delete(self: &Arc<Self>, id: &str) -> Result<()> {
        loop {
            let found = manifest::read_any(self.objects(), id).await?.map(|m| m.0);
            if found.as_ref().is_some_and(|m| m.deleted_ms.is_some()) {
                break;
            }
            let keys = found.as_ref().map_or(Vec::new(), Manifest::keys);
            let noted = self.note(Note { tenant: id.into(), ms: now_ms(), keys, search: false });
            noted.await.map_err(|_| passing(format!("the log of {} is lost", self.name())))?;
            let gone = || Manifest { deleted_ms: Some(now_ms()), ..Manifest::new(Known::default(), 0, 0) };
            if found.is_none() {
                if self.objects().put_new(&manifest::manifest_key(id), gone().json()?).await?.is_some() {
                    break;
                }
                // It arrived just now.
                continue;
            }
            // The owner finds a later epoch, as if it had been taken over.
            let edited = self.edit(id, |m| {
                m.next_owner();
                let past = std::mem::take(&mut m.past);
                *m = Manifest { epoch: m.epoch, past, parent: m.parent.take(), branched: m.branched, ..gone() };
            });
            match edited.await {
                // Someone else deleted it.
                Err(Error::NotFound(_)) => {}
                r => break r?,
            }
        }
        self.evict(id, None);
        Ok(())
    }

    /// Change a manifest whoever owns the tenant: the owner goes on from there. So its version stays as it is, and no key is let go of
    /// here, which would need it raised if that is noted in a newer log ([`manifest::KNOWS`]). Only [`Log::delete`] does both, and
    /// takes the tenant over with it.
    async fn edit(&self, id: &str, change: impl Fn(&mut Manifest)) -> Result<()> {
        // What was noted of it has to come true soon, or not at all (`gc`).
        let (began, quarantine) = (Moment::now(), self.config().quarantine);
        while quarantine.is_zero() || began.elapsed() < quarantine / 4 {
            let (mut m, version) = manifest::read(self.objects(), id).await?;
            change(&mut m);
            m.made = (tuning().random)();
            if self.objects().put_if(&manifest::manifest_key(id), m.json()?, Some(&version)).await?.is_some() {
                return Ok(());
            }
        }
        Err(passing(format!("the manifest of {id} changes too fast")))
    }

    /// Delete what no manifest references. One node at a time; the products call it only after
    /// writes and when the last pass said, never on a timer over idle tenants. A pass reads what
    /// was noted since the last one, the manifests of tenants that changed or are open, and lists the
    /// segments there are: what sleeps costs nothing.
    /// See [`Collected::held`]: that is something to raise an alarm on.
    pub async fn collect_garbage(&self) -> Result<Collected> {
        gc::collect(self.objects(), self.config().quarantine).await
    }
}

/// An open tenant. Dropping it without [`Tenant::close`] is a crash: the log is replayed.
///
/// Opening a tenant that was closed writes nothing. Until it writes, this handle is a reader of the
/// manifest it found. Its first commit or state makes it the owner, if nobody else has written
/// since; if someone has, that is [`Error::Fenced`], and what it answered since may have been out of
/// date. Storage sees to it that no two owners commit; that an answer is current is up to the caller
/// and its lease. **Answer only while you still hold the lease, reads and commits alike:** a commit
/// told to a client after the lease ended may be one that the next owner, who opened the tenant
/// before it was stored, doesn't have, and won't until it writes. Whoever has to be sure that
/// nobody else writes any more, without a lease, calls [`Log::fence`].
pub struct Tenant {
    shared: Arc<Shared>,
    keys: AtomicU64,
    /// In its keys, so that two handles never give out the same one.
    random: u32,
}

impl Drop for Tenant {
    fn drop(&mut self) {
        self.shared.log.evict(self.id(), Some(self.shared.handle));
    }
}

impl Tenant {
    /// What it needs by now of its own making, with a history of `retention`, by the manifest it has in memory
    /// ([`Log::weigh`]): what is older is let go when it next stores a state, which one that writes nothing doesn't. What is
    /// only in the log isn't in it yet. No request, no wait: `None` while the manifest is being written.
    pub fn stores_now(&self, retention: Duration) -> Option<u64> {
        let m = self.shared.held.try_lock().ok()?.m.clone();
        Some(self.needs(m, retention.as_millis() as i64).ok()?.0)
    }

    /// Its history is to go back so far at most, though its manifest may not have heard of it yet: that is what
    /// [`Tenant::close`] weighs.
    pub fn keeps(&self, retention: Duration) {
        self.shared.keeps.store(retention.as_millis() as i64, Relaxed);
    }

    /// From now on a state is kept in the history once so many bytes of frames lie after the last one, if not sooner: about the most that
    /// going back to a moment replays. Less than 512 MB for a product that is slow at it. (Each open says it again.)
    pub fn replays_at_most(&self, bytes: u64) {
        self.shared.replays.store(bytes, Relaxed);
    }

    /// What `m` needs once what is too old is gone.
    fn needs(&self, mut m: Manifest, retention_ms: i64) -> Result<(u64, u64)> {
        m.retention_ms = m.retention_ms.min(retention_ms);
        m.trim(now_ms());
        let w = m.weight(&self.shared.id)?;
        Ok((w.0, w.1))
    }

    pub fn id(&self) -> &str {
        &self.shared.id
    }

    fn log(&self) -> &Arc<Log> {
        &self.shared.log
    }

    /// Queue a frame made of `parts`, in order. Doesn't wait; the caller serializes its appends.
    pub fn append(&self, parts: &[&[u8]]) -> Result<Lsn> {
        Log::append(&self.shared, parts)
    }

    /// Returns once every frame up to `lsn` is in object storage: only then acknowledge it.
    /// [`Error::Fenced`]: it isn't and won't be. [`Error::Unknown`]: nobody here can tell.
    pub async fn durable(&self, lsn: Lsn) -> Result<()> {
        let mut status = self.shared.status.clone();
        let told = tokio::time::timeout(self.log().config().answer, status.wait_for(|s| s.durable >= lsn || s.gone)).await.is_ok();
        let s = *status.borrow();
        match lsn {
            // Stored before the takeover: the new owner has it.
            _ if lsn <= s.durable => Ok(()),
            _ if lsn <= s.maybe || !told => Err(Error::Unknown(self.id().into())),
            _ => Err(Error::Fenced(self.id().into())),
        }
    }

    /// Wait while the log is over `max_pending_bytes`.
    pub async fn ready(&self) -> Result<()> {
        self.log().ready().await;
        self.log().appended(self.id(), self.shared.handle).map(|_| ())
    }

    /// Resolves when another node took the tenant over (or it was deleted, or opened again, here).
    /// This node finds out when it next writes something: a handle that only reads isn't told.
    pub async fn fenced(&self) {
        let _ = self.shared.status.clone().wait_for(|s| s.gone).await;
    }

    /// Where a new object of this tenant goes: a key never used before. It must be in a state within half
    /// the quarantine, and before this handle is closed or dropped: after that it's garbage. A state that
    /// comes later is refused, and the tenant given up ([`Error::Fenced`]).
    pub fn new_key(&self, kind: &str) -> String {
        let kind: String = kind.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
        let key = format!("{}{}/o/{kind}-{:x}-{:08x}-{:x}", manifest::TENANTS, self.id(), now_ms(), self.random, self.keys.fetch_add(1, Relaxed));
        self.shared.spare.add(key.clone());
        key
    }

    /// The product stored its frames up to `state.covered` in objects of its own: from now on they
    /// are replayed from there. The objects must be in object storage already.
    pub async fn advance(&self, state: State) -> Result<()> {
        self.advance_ahead(state, Vec::new()).await
    }

    /// Like [`Tenant::advance`], for a state that refers to objects which only frames after it name: `ahead`, of its `refs`. As long as
    /// such a frame can be replayed they stay, from whichever state in the history that begins.
    /// A state that replaces it at the same position has to refer to the same objects.
    pub async fn advance_ahead(&self, state: State, ahead: Vec<String>) -> Result<()> {
        self.durable(state.covered).await?;
        let mut held = self.shared.held.lock().await;
        self.shared.write(&mut held, &Step::Advance(Some((state, ahead)))).await
    }

    /// The log after `covered`, as far as it's stored: how much a wake-up would replay, in bytes and
    /// in pieces to fetch.
    pub fn backlog(&self) -> (u64, usize) {
        self.log().backlog(self.id(), self.shared.handle)
    }

    /// Whether [`Tenant::close`] would write nothing now: the manifest has all there is. A product
    /// that has no other reason to store a state before it closes had better not.
    pub fn rests(&self) -> bool {
        self.log().clean(self.id(), self.shared.handle)
    }

    /// Wait for everything appended and forget the tenant, whose manifest then has all of it and
    /// names no log. Usually it does already. Returns what [`Log::stored_bytes`] would once the history that
    /// is over is gone: a tenant that rests writes nothing, and its manifest still has it.
    pub async fn close(self) -> Result<(u64, u64)> {
        self.close_with(None).await
    }

    /// Like [`Tenant::advance`] and then [`Tenant::close`], in one write of the manifest.
    pub async fn close_with(self, state: Option<State>) -> Result<(u64, u64)> {
        self.durable(self.log().appended(self.id(), self.shared.handle)?).await?;
        let mut held = self.shared.held.lock().await;
        if state.is_some() || !self.rests() {
            self.shared.write(&mut held, &Step::Close(state)).await?;
        }
        self.needs(held.m.clone(), self.shared.keeps.load(Relaxed))
    }
}

impl std::fmt::Debug for Tenant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tenant({})", self.id())
    }
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} at {:?}", self.tenant, self.state)
    }
}
