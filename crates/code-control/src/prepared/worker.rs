use super::{Domain, Root, Signed, Space, Writer, branch, packs::COMPACT};
use crate::{Code, db::now_ms};
use anyhow::{Context, Result, ensure};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

#[derive(Default, Debug, Clone, Copy)]
pub struct Metrics {
    pub lag_ms: u64,
    pub build_ms: u64,
    pub bytes: u64,
    pub covered: bool,
    pub lost_lease: bool,
    pub shadow: bool,
    pub compaction: bool,
}

#[derive(Default)]
pub(crate) struct Jobs {
    // Present while scheduled or running. A wake during a build sets the
    // dirty bit, including one between publication and removal.
    pending: Mutex<HashMap<String, bool>>,
}

pub(crate) fn start(code: &Arc<Code>) -> Result<()> {
    if code.config.checkout_roots.is_none() {
        return Ok(());
    }
    ensure!(code.config.review.secret_key.is_some(), "checkout roots need a deployment key");
    tokio::runtime::Handle::try_current()?;
    let weak = Arc::downgrade(code);
    code.store.on_checkout_change(move |repo| {
        if let Some(code) = weak.upgrade() {
            code.schedule_checkout(repo)
        }
    });
    // Cluster ownership acquisition calls resume_repo. Only a standalone
    // daemon owns everything, including refs changed while disabled.
    if code.cluster().is_none() {
        for id in code
            .store
            .db()
            .query("SELECT DISTINCT repo FROM refs", (), |r| r.get::<_, String>(0))?
        {
            code.schedule_checkout(&id);
        }
    }
    Ok(())
}

impl Code {
    pub(crate) fn schedule_checkout(&self, repo: &str) {
        if self.config.checkout_roots.is_none() || !self.owns_repo(repo) {
            return;
        }
        if self.prepared.pending.lock().insert(repo.into(), true).is_some() {
            return;
        }
        let weak = self.me.clone();
        let repo = repo.to_owned();
        tokio::spawn(async move {
            static SLOT: Semaphore = Semaphore::const_new(1);
            let mut compact = false;
            let mut retries = 0;
            loop {
                // Debounce in memory. Idle repos never touch the database.
                tokio::time::sleep(Duration::from_millis(50 << retries)).await;
                let Ok(slot) = SLOT.acquire().await else { return };
                let Some(code) = weak.upgrade() else { return };
                code.prepared.pending.lock().insert(repo.clone(), false);
                let me = code.clone();
                let id = repo.clone();
                let outcome = code_git::server::offload(async move {
                    let _slot = slot;
                    me.run_checkout(&id, compact).await
                })
                .await;
                let mut pending = code.prepared.pending.lock();
                if pending.get(&repo) == Some(&true) {
                    retries = 0;
                    compact = false;
                    continue;
                }
                match outcome {
                    Ok(Ok(true)) if !compact => {
                        compact = true;
                        continue;
                    }
                    Ok(Err(_)) | Err(_) if retries < 3 && code.owns_repo(&repo) => {
                        retries += 1;
                        continue;
                    }
                    _ => {}
                }
                pending.remove(&repo);
                break;
            }
        });
    }

    async fn run_checkout(&self, id: &str, compact: bool) -> Result<bool> {
        let start = Instant::now();
        let mut metrics = Metrics {
            compaction: compact,
            ..Default::default()
        };
        let result = self.while_owner_yielding(id, self.build_checkout(id, compact, &mut metrics)).await;
        metrics.build_ms = start.elapsed().as_millis() as u64;
        metrics.lost_lease = result.is_none() || !self.owns_repo(id);
        if matches!(result, Some(Ok(None))) {
            return Ok(false);
        }
        if let Some(report) = self.config.checkout_roots {
            report(metrics)
        }
        tracing::info!(?metrics, "checkout preparation");
        match result {
            Some(Ok(next)) => Ok(next.unwrap_or(false)),
            Some(Err(e)) => {
                tracing::warn!(error=%e,"checkout preparation failed");
                Err(e)
            }
            None => Ok(false),
        }
    }

    async fn build_checkout(&self, id: &str, compact: bool, metrics: &mut Metrics) -> Result<Option<bool>> {
        let Some(r) = self.db.repo_by_id(id)? else { return Ok(None) };
        let name = branch(&r)?;
        let guard = match self.cluster() {
            Some(cluster) => Some(cluster.guard(id).context("checkout lease lost")?),
            None => None,
        };
        let epoch = guard.as_ref().map_or(0, |g| g.epoch());
        let Some(ticket) = self.store.begin_checkout(id, &name, epoch)? else {
            return Ok(None);
        };
        let cs = ticket.landing.as_ref().map_or(ticket.head.id, |event| event.changeset);
        let at = ticket.landing.as_ref().map_or(ticket.head.updated, |event| event.at_ms);
        let previous = match &ticket.previous {
            Some(value) => Signed::open(self, &r, value).await.unwrap_or(None),
            None => None,
        };
        let (space, old) = match previous {
            Some((space, root)) => (space, Some(root)),
            None => (
                Space {
                    objects: self.objects.clone(),
                    domain: Domain::new(&r),
                },
                None,
            ),
        };
        if let Some(old) = &old
            && old.current(&ticket.head)
            && !compact
        {
            return Ok(None);
        }
        // The clone builder's 512 MiB working set plus up to a million
        // object ids and selection entries at 192 bytes each.
        let lease = self.git_budget.lease();
        lease.charge((512 << 20) + crate::clone_packs::MAX_IDS as u64 * 192).await?;
        let (commit, tree) = self.store.derive_git(id, &cs)?;
        if let Some(event) = &ticket.landing {
            ensure!(event.git_commit == commit, "land log differs from derived commit");
        }
        let mut writer = Writer {
            space,
            known: Default::default(),
            bytes: 0,
            entries: 0,
        };
        let index_seed = if let Some(base) = &old
            && base.tree == tree
        {
            base.index_seed.clone()
        } else {
            writer
                .tree(&self.store, tree, old.as_ref().map(|b| b.index_seed.as_str()), 0, 0)
                .await?
        };
        let packs = writer.packs(self, &r, cs, commit, old.as_ref(), compact).await?;
        let root = Root {
            domain: writer.space.domain.clone(),
            changeset: cs,
            commit,
            tree,
            version: ticket.head.version,
            updated: ticket.head.updated,
            head: name,
            index_seed,
            packs,
        };
        let digest = writer.page(&root).await?;
        metrics.bytes = writer.bytes;
        let signed = Signed::sign(self, root.domain.clone(), digest)?;
        // Sample 1/64 deterministically. Small first builds also exercise
        // the complete path without making every landing pay for a scan.
        if !compact && (commit.0[0] < 4 || (old.is_none() && writer.bytes < 1 << 20)) {
            metrics.shadow = true;
            writer.space.shadow(&root, &self.store).await?;
        }
        let held = || guard.as_ref().is_none_or(|g| g.is_valid());
        if held() && self.db.repo_by_id(id)?.is_some_and(|live| root.domain.matches(&live)) {
            metrics.covered = self.store.publish_checkout(&ticket, &signed, held)?;
        }
        metrics.lag_ms = (now_ms() - at).max(0) as u64;
        if !metrics.covered && held() {
            self.schedule_checkout(id);
        }
        Ok(Some(metrics.covered && !compact && root.packs.len() >= COMPACT))
    }
}
