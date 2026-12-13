//! Disposable, immutable packs shared by the repo's successive owners. A single
//! conditional pointer publishes a complete generation. Only a hint is needed to
//! refresh it: a stale pack is still useful, and fetch always plans independently.

mod build;
pub(crate) use build::git;
mod read;
mod snapshot;

use crate::{Code, db::now_ms};
use code_store::Oid;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{Semaphore, broadcast::error::RecvError};
use tokio::time::{Duration, sleep};

const INTERVAL: i64 = 15 * 60 * 1000;
pub(crate) const MAX_IDS: usize = 1_000_000;
const RECORD: usize = 32; // oid, end offset, one-based position of base (zero for a whole object)

#[derive(Serialize, Deserialize)]
struct Generation {
    id: String,
    built: i64,
    tips: Vec<Oid>,
    // When all branches point at the same commit, full is already the default pack.
    branch: Option<String>,
    default: Option<Pack>,
    full: Pack,
    snapshot: Pack,
}

#[derive(Serialize, Deserialize)]
struct Pack {
    bytes: u64,
    count: usize,
    // Pre-index generations remain usable by the smart HTTP reader.
    download: Option<Download>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Download {
    pub(crate) hash: Oid,
    pub(crate) sha256: String,
    pub(crate) idx_bytes: u64,
    pub(crate) idx_sha256: String,
}

fn prefix(repo: &str) -> String {
    format!("code/{repo}/clone/v1")
}

pub(super) struct Jobs {
    pending: Mutex<HashSet<String>>,
    pub(super) negotiations: Arc<Semaphore>,
}

impl Default for Jobs {
    fn default() -> Self {
        // Leave half the default 16-connection SQL pool for other work.
        Self { pending: Mutex::default(), negotiations: Arc::new(Semaphore::new(8)) }
    }
}

pub(super) fn start(code: &Arc<Code>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let mut land = code.store.subscribe_all();
    let mut moved = code.store.subscribe_refs();
    let weak = Arc::downgrade(code);
    tokio::spawn(async move {
        loop {
            let repo = tokio::select! {
                e = land.recv() => e.map(|e| e.repo),
                e = moved.recv() => e.map(|e| e.repo),
            };
            let Some(code) = weak.upgrade() else { return };
            match repo {
                Ok(id) => code.schedule_pack(&id),
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            }
        }
    });
}

impl Code {
    pub(crate) fn schedule_pack(self: &Arc<Self>, repo: &str) {
        if !self.owns_repo(repo) || !self.clone_packs.pending.lock().insert(repo.to_owned()) {
            return;
        }
        let weak = Arc::downgrade(self);
        let repo = repo.to_owned();
        tokio::spawn(async move {
            // Coalesce imports and a burst of ref updates without holding the repo lease.
            let mut delay = Duration::from_secs(5);
            loop {
                sleep(delay).await;
                let Some(code) = weak.upgrade() else { return };
                match code.refresh_pack(&repo).await {
                    Ok(Some(next)) => delay = next,
                    // A concurrent transfer can temporarily hold the builder's
                    // working set. Retry without holding the node's build slot.
                    Err(e) if matches!(e.downcast_ref(), Some(code_git::budget::BudgetError::Busy)) => {
                        delay = Duration::from_secs(5);
                    }
                    result => {
                        if let Err(e) = result {
                            tracing::warn!(repo, error = %e, "preparing clone pack");
                        }
                        code.clone_packs.pending.lock().remove(&repo);
                        return;
                    }
                }
            }
        });
    }

    async fn refresh_pack(self: &Arc<Self>, repo: &str) -> anyhow::Result<Option<Duration>> {
        static BUILDER: Semaphore = Semaphore::const_new(1);
        let slot = BUILDER.acquire().await?;
        let code = self.clone();
        let repo = repo.to_owned();
        code_git::server::offload(async move {
            let _slot = slot;
            code.refresh_when_owned(&repo).await
        }).await?
    }

    async fn refresh_when_owned(&self, repo: &str) -> anyhow::Result<Option<Duration>> {
        if !self.owns_repo(repo) {
            return Ok(None);
        }
        self.while_owner_yielding(repo, async {
            let Some(r) = self.db.repo_by_id(repo)? else { return Ok(None) };
            let Some(head) = self.head(&r)? else { return Ok(None) };
            let head = self.store.derive_git(repo, &head)?.0;
            let mut tips = vec![head];
            for item in self.store.refs(repo)? {
                if item.name.starts_with("refs/heads/") && item.commit != head {
                    tips.push(item.commit);
                }
            }
            tips[1..].sort_unstable();
            tips.dedup();
            if tips.len() > 4096 {
                tips.truncate(1);
            }
            let root = prefix(repo);
            let key = format!("{root}/current");
            let current = self.objects.get_versioned(&key).await?;
            let old = current.as_ref().and_then(|(b, _)| serde_json::from_slice::<Generation>(b).ok());
            if let Some(g) = &old {
                if g.tips == tips && g.branch.as_ref() == Some(&r.default_branch) && g.full.download.is_some()
                    && self.objects.list(&format!("{root}/{}", g.id)).await?.len() == if tips.len() == 1 { 6 } else { 9 }
                {
                    return Ok(None);
                }
                let wait = g.built + INTERVAL - now_ms();
                // Don't throttle the first indexed generation after an upgrade.
                if g.full.download.is_some() && (1..=INTERVAL).contains(&wait) {
                    return Ok(Some(Duration::from_millis(wait as u64)));
                }
            }
            let Some(plan) = self.store.clone_plan(repo, &tips, None, true, true).await? else { return Ok(None) };
            if !(128..=MAX_IDS).contains(&plan.objects.len()) {
                return Ok(None);
            }
            let Some(snapshot) = self.store.clone_plan(repo, &[head], Some(1), true, true).await? else { return Ok(None) };
            let id = crate::new_id(&now_ms().to_string());
            let path = format!("{root}/{id}");
            let (full, default, snapshot) = self.build_packs(repo, &path, &tips, &plan, &snapshot, old.as_ref()).await?;
            let g = Generation { id, built: now_ms(), tips, branch: Some(r.default_branch), default, full, snapshot };
            if self.owns_repo(repo)
                && self.db.repo_by_id(repo)?.is_some()
                && self.objects.put_if(&key, serde_json::to_vec(&g)?.into(), current.as_ref().map(|(_, v)| v)).await?.is_some()
            {
                // Readers can still be fetching windows from the previous generation.
                // Keep it through the next refresh even if it was built long ago.
                for (file, _) in self.objects.list(&root).await? {
                    let Some(name) = file.strip_prefix(&format!("{root}/")).and_then(|s| s.split_once('/')).map(|x| x.0) else {
                        continue;
                    };
                    if name != g.id
                        && old.as_ref().is_none_or(|previous| previous.id != name)
                        && name
                            .split_once('_')
                            .and_then(|(s, _)| s.parse::<i64>().ok())
                            .is_some_and(|t| t < g.built - 2 * INTERVAL)
                    {
                        self.objects.delete(&file).await?;
                    }
                }
            }
            // Catch up if refs changed while packing.
            Ok(Some(Duration::from_millis(INTERVAL as u64)))
        })
        .await
        .unwrap_or(Ok(None))
    }
}
