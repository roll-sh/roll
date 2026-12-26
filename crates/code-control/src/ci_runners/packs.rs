//! The trees runners fetch, packed once and shared. A push's checks all want the same tree, and
//! a busy repo pushes hundreds of times a minute: packing one per job would read and compress a
//! whole repo for each of them.
//!
//! - **One pack a tree.** Whoever asks first for a tree starts its pack; everyone who asks
//!   meanwhile waits for that one, and it's kept for [`KEEP`] after its last reader.
//! - **Only what changed.** A runner that names a tree it already holds (`?have=`) gets the
//!   difference ([`code_store::Store::tree_delta`]) when that's small, O(change) for roll and
//!   the runner alike.
//!
//! What's kept is bounded in bytes ([`super::RunnerConfig::tree_kept`]), the ones unused the
//! longest going first. A pack holds nothing but the tree: who may have it is the attempt's grant,
//! checked before anything here ([`super::api`]).

use super::RunnerConfig;
use crate::Code;
use code_store::{ChangesetId, Mode};
use parking_lot::Mutex;
use roll_fetch::Put;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, watch};

/// How long a packed tree is kept after it was last asked for.
const KEEP: Duration = Duration::from_secs(300);
/// The largest difference sent in place of a tree.
const DELTA_FILES: usize = 5_000;
const DELTA_BYTES: u64 = 64 << 20;
/// Differences made at once on a node (each holds at most [`DELTA_BYTES`]).
const DELTAS: usize = 16;

/// A tree, or the difference from one, packed in a file that goes when its last reader has it.
pub(crate) struct Packed {
    pub file: tempfile::NamedTempFile,
    /// It's the difference from the tree the runner named.
    pub delta: bool,
    bytes: u64,
}

/// Once it ended: the pack, or `None` for two trees too different to send a difference.
type Outcome = Option<Result<Option<Arc<Packed>>, Arc<str>>>;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    repo: String,
    tree: String,
    have: Option<String>,
}

struct Kept {
    outcome: watch::Receiver<Outcome>,
    used: Instant,
}

/// The packs of this node.
pub(crate) struct Packs {
    kept: Mutex<HashMap<Key, Kept>>,
    deltas: Arc<Semaphore>,
}

impl Default for Packs {
    fn default() -> Self {
        Packs { kept: Mutex::default(), deltas: Arc::new(Semaphore::new(DELTAS)) }
    }
}

impl Packs {
    /// Drop what wasn't asked for in [`KEEP`], then the least recently asked for until what's
    /// kept holds no more than `max` bytes. A pack going on is never dropped.
    fn prune(kept: &mut HashMap<Key, Kept>, max: u64) {
        let size = |k: &Kept| match &*k.outcome.borrow() {
            Some(Ok(Some(p))) => Some(p.bytes),
            Some(_) => Some(0),
            None => None,
        };
        kept.retain(|_, k| k.used.elapsed() < KEEP || size(k).is_none());
        let mut total: u64 = kept.values().filter_map(size).sum();
        while total > max {
            let Some((key, bytes)) = kept.iter().filter_map(|(key, k)| Some((key, size(k)?, k.used))).min_by_key(|(.., used)| *used).map(|(key, bytes, _)| (key.clone(), bytes)) else { return };
            kept.remove(&key);
            total -= bytes;
        }
    }
}

/// Why a tree can't be had now.
pub(crate) enum Unpacked {
    /// The node, or this owner, packs as many as it may: ask again.
    Busy,
    Failed(anyhow::Error),
}

impl Code {
    /// `tree` of a repo of `owner`'s, packed (or its difference from `have`): made now, or shared
    /// with whoever asked first. The pack goes on whatever its callers do, holding its permit and
    /// its owner's turn: callers that go away never add up to more packs than `tree_builds`.
    pub(crate) async fn packed_tree(&self, cfg: &RunnerConfig, owner: &str, repo: &str, tree: ChangesetId, have: Option<ChangesetId>) -> Result<Arc<Packed>, Unpacked> {
        if have.is_some()
            && let Some(delta) = self.pack_of(cfg, owner, repo, tree, have).await?
        {
            return Ok(delta);
        }
        self.pack_of(cfg, owner, repo, tree, None).await?.ok_or_else(|| Unpacked::Failed(anyhow::anyhow!("no tree was packed")))
    }

    async fn pack_of(&self, cfg: &RunnerConfig, owner: &str, repo: &str, tree: ChangesetId, have: Option<ChangesetId>) -> Result<Option<Arc<Packed>>, Unpacked> {
        let key = Key { repo: repo.to_string(), tree: crate::cs_id(&tree), have: have.as_ref().map(crate::cs_id) };
        let mut outcome = {
            let packs = &self.ci_runners.packs;
            let mut kept = packs.kept.lock();
            Packs::prune(&mut kept, cfg.tree_kept);
            match kept.get_mut(&key) {
                Some(k) => {
                    k.used = Instant::now();
                    k.outcome.clone()
                }
                None => {
                    let turn = match have {
                        Some(_) => Turn::Delta { _permit: packs.deltas.clone().try_acquire_owned().map_err(|_| Unpacked::Busy)? },
                        None => self.pack_turn(cfg, owner).ok_or(Unpacked::Busy)?,
                    };
                    let Some(me) = self.me.upgrade() else { return Err(Unpacked::Failed(anyhow::anyhow!("roll is stopping"))) };
                    let (tx, rx) = watch::channel(None);
                    kept.insert(key.clone(), Kept { outcome: rx.clone(), used: Instant::now() });
                    let key = key.clone();
                    tokio::spawn(async move {
                        let r = me.pack_now(&key.repo, tree, have, turn).await.map(|p| p.map(Arc::new)).map_err(|e| Arc::from(format!("{e:#}")));
                        // A failure is told to who waits, and tried anew by who asks next.
                        if r.is_err() {
                            me.ci_runners.packs.kept.lock().remove(&key);
                        }
                        let _ = tx.send(Some(r));
                    });
                    rx
                }
            }
        };
        let got = outcome.wait_for(Option::is_some).await.map(|o| o.clone());
        match got {
            Ok(Some(Ok(p))) => Ok(p),
            Ok(Some(Err(why))) => Err(Unpacked::Failed(anyhow::anyhow!("packing the tree: {why}"))),
            // The pack's task died without a word (a panic): the next to ask starts another.
            _ => {
                self.ci_runners.packs.kept.lock().remove(&key);
                Err(Unpacked::Failed(anyhow::anyhow!("packing the tree stopped")))
            }
        }
    }

    fn pack_turn(&self, cfg: &RunnerConfig, owner: &str) -> Option<Turn> {
        let turn = self.ci_runners.pack(cfg, owner)?;
        let permit = self.ci_runners.trees(cfg).try_acquire_owned().ok()?;
        Some(Turn::Tree { _permit: permit, _owner: turn })
    }

    async fn pack_now(&self, repo: &str, tree: ChangesetId, have: Option<ChangesetId>, turn: Turn) -> anyhow::Result<Option<Packed>> {
        let dir = self.config.home.join("code").join("ci-trees");
        tokio::fs::create_dir_all(&dir).await?;
        let made = |mut file: tempfile::NamedTempFile, delta: bool, write: &dyn Fn(&mut std::fs::File) -> anyhow::Result<()>| {
            write(file.as_file_mut())?;
            let bytes = file.as_file().metadata()?.len();
            anyhow::Ok(Some(Packed { file, delta, bytes }))
        };
        if let Some(have) = have {
            let Some(d) = self.store.tree_delta(repo, &have, &tree, DELTA_FILES, DELTA_BYTES).await? else { return Ok(None) };
            return tokio::task::spawn_blocking(move || {
                let _turn = turn;
                let file = tempfile::Builder::new().prefix("delta-").tempfile_in(&dir)?;
                // A link's target as a checkout writes it.
                let targets: Vec<_> = d.put.iter().map(|(_, mode, data)| if *mode == Mode::Symlink { String::from_utf8_lossy(data) } else { Default::default() }).collect();
                made(file, true, &|f| {
                    let put = d.put.iter().zip(&targets).map(|((path, mode, data), target)| {
                        let put = match mode {
                            Mode::Gitlink => Put::Dir,
                            Mode::Symlink => Put::Link(target),
                            Mode::Regular | Mode::Executable => Put::File { data, executable: *mode == Mode::Executable },
                        };
                        (path.as_str(), put)
                    });
                    roll_fetch::pack_delta(std::io::BufWriter::new(f), d.removed.iter().map(String::as_str), put)
                })
            })
            .await?;
        }
        let checkout = self.checkout(repo, &tree).await?;
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let file = tempfile::Builder::new().prefix("tree-").tempfile_in(&dir)?;
            made(file, false, &|f| roll_fetch::pack(std::io::BufWriter::new(f), &Default::default(), Some(checkout.path()), roll_fetch::Limits::default()))
        })
        .await?
    }
}

/// What a pack holds while it runs.
enum Turn {
    Tree { _permit: tokio::sync::OwnedSemaphorePermit, _owner: super::PackTurn },
    Delta { _permit: tokio::sync::OwnedSemaphorePermit },
}
