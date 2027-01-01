//! Cross-cluster replication's control-plane half (docs/search/cross-cluster-replication.md,
//! sections 2 and 5): the **grants** a leader gives its followers, kept in the catalog
//! (`search_follow_grants`), and the check a follower makes before it reads its leader.
//!
//! - **A grant** is a leader's yes to one follower index: follower cluster, leader index uuid,
//!   the cross-cluster key that replicates it, and the key's expiry. It is made on the leader's
//!   owner, in the leader's own security state (`search_es::xpack::ccr::authorize_leader`), and
//!   deleted there before any change that ends it is saved, and at every load
//!   ([`search_es::xpack::ccr::FollowGrants`], here [`ControlGrants`]). The leader's owner keeps
//!   its cluster's grants in memory: that is where they are made and revoked, and a new owner
//!   reads them when it loads the cluster.
//! - **The check** ([`ControlLinks::follow_check`](search_es::remote::links::Links::follow_check))
//!   is the follower's, before every look at its leader: the link row still exists and still
//!   points at the very cluster the follower follows (by catalog id: a name can be freed and
//!   taken again), its maker may still administer it ([`Control::link_holds`]), and the grant
//!   row stands and hasn't expired. It answers the leader's current name. The follower reads
//!   objects with the node's own bucket credentials, so this row is the only thing a revoked
//!   key takes away.
//! - **The change number** (`change`): the leader's owner raises it after it stored something its
//!   follower would find by looking: a state, a commit point, an adoption record, log with
//!   operations of the index. So a follower that asked and finds the number, the grant and the
//!   leader's lease as they were needn't look ([`FollowGrantRow::mark`]). Object storage first,
//!   then the number: a change is seen late, never missed, and a full look comes every
//!   [`FollowConfig::full_look`](search_server::persist::follow::FollowConfig::full_look) anyway.
//!   A server that doesn't know the number doesn't write its lease's into `raised_by`, and while
//!   the leader is such a one's, every look is a full one.
//! - Whoever removes a link deletes its grants ([`Control::unlink_remote`]), and a purged
//!   cluster's go with it.

use crate::control::{Control, ControlError};
use async_trait::async_trait;
use roll_cluster::LeaseState;
use search_es::remote::links::{self, FollowCheck};
use search_es::xpack::ccr::{FollowGrants, Grant};
use search_es::{EsError, EsResult};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio::time::Instant;

/// One row of `search_follow_grants`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowGrantRow {
    pub leader_id: String,
    pub follower_id: String,
    pub index_uuid: String,
    pub key_id: String,
    /// The key's expiry (Unix ms).
    pub expires_at: Option<i64>,
    pub created_at: i64,
    /// Goes up when the leader has something new for this index ("The change number" above).
    pub change: i64,
    /// The number of the lease under which the leader's owner raises `change` (`None`: nobody
    /// does). It only goes up.
    pub raised_by: Option<i64>,
}

impl FollowGrantRow {
    /// What a follower compares instead of looking, `lease` being the leader's now. None when
    /// whoever has the leader doesn't raise the number.
    fn mark(&self, lease: Option<&LeaseState>) -> Option<String> {
        let held = match lease {
            None => String::new(),
            Some(l) if l.runs && Some(l.epoch) == self.raised_by => format!("{} {}", l.epoch, l.node),
            Some(_) => return None,
        };
        Some(format!("{} {} {held}", self.created_at, self.change))
    }
}

/// The control plane as search-es's [`FollowGrants`].
#[derive(Default)]
pub struct ControlGrants {
    control: OnceLock<Weak<Control>>,
    me: OnceLock<Weak<ControlGrants>>,
    /// Grants of the clusters this node loaded, by the leader's catalog id.
    held: parking_lot::Mutex<HashMap<String, Vec<Grant>>>,
    /// What changed and wasn't raised yet: the cluster (its catalog id, or its name) and the index
    /// (`None`: all of it).
    noted: parking_lot::Mutex<BTreeSet<(String, Option<String>)>>,
    /// The task that raises runs.
    raising: AtomicBool,
    /// When it last did.
    raised: parking_lot::Mutex<Option<Instant>>,
}

fn unavailable(e: impl std::fmt::Display) -> EsError {
    EsError::new(503, "status_exception", format!("the replication grants can't be reached: {e}"))
}

impl ControlGrants {
    pub(crate) fn set(self: &Arc<Self>, c: Weak<Control>) {
        let _ = self.me.set(Arc::downgrade(self));
        let _ = self.control.set(c);
    }

    fn control(&self) -> EsResult<Arc<Control>> {
        self.control.get().and_then(Weak::upgrade).ok_or_else(|| unavailable("the control plane is gone"))
    }

    /// The catalog id `leader` (an id or a name) stands for.
    async fn id_of(&self, c: &Control, cluster: &str) -> EsResult<String> {
        c.get(cluster).await.map(|c| c.id).map_err(unavailable)
    }

    /// Cluster `name` has something new in object storage ([`search_store::Store::on_change`]).
    pub(crate) fn changed(self: &Arc<Self>, name: &str, index_uuid: Option<&str>) {
        if self.held.lock().values().all(Vec::is_empty) {
            return;
        }
        // (One that is loading isn't known by id yet: the task finds out.)
        let loaded = self.control().ok().and_then(|c| c.node.get_loaded(name));
        let id = loaded.map(|l| links::local_ref(&l.cluster).to_string());
        if id.as_ref().is_some_and(|id| self.held(id).is_empty()) {
            return;
        }
        self.note(id.unwrap_or_else(|| name.to_string()), index_uuid);
    }

    fn note(self: &Arc<Self>, cluster: String, index_uuid: Option<&str>) {
        self.noted.lock().insert((cluster, index_uuid.map(str::to_string)));
        self.ensure_raising();
    }

    /// At most one statement every [`FollowConfig::raise_every`], the first after a quiet time
    /// at once. What the catalog didn't take stays noted.
    ///
    /// [`FollowConfig::raise_every`]: search_server::persist::follow::FollowConfig::raise_every
    fn ensure_raising(self: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        if self.raising.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        rt.spawn(async move {
            while let Ok(every) = me.control().map(|c| c.cfg.follow.raise_every) {
                let last = *me.raised.lock();
                if let Some(at) = last {
                    tokio::time::sleep_until(at + every).await;
                }
                let noted = std::mem::take(&mut *me.noted.lock());
                if noted.is_empty() {
                    me.raising.store(false, Ordering::SeqCst);
                    // Something noted while this decided: take the job back.
                    if me.noted.lock().is_empty() || me.raising.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    continue;
                }
                *me.raised.lock() = Some(Instant::now());
                if let Err(e) = me.raise(&noted).await {
                    tracing::warn!(error = %format!("{e:#}"), clusters = noted.len(), "telling followers that there is something new failed; it's tried again");
                    me.noted.lock().extend(noted);
                }
            }
            me.raising.store(false, Ordering::SeqCst);
        });
    }

    async fn raise(&self, noted: &BTreeSet<(String, Option<String>)>) -> anyhow::Result<()> {
        let c = self.control().map_err(|e| anyhow::anyhow!("{}", e.reason()))?;
        let Some(leases) = c.cluster_leases().map(|l| l.cluster().clone()) else { return Ok(()) };
        let mut rows = BTreeSet::new();
        let mut known: Option<(&String, String, i64, Vec<String>)> = None;
        for (cluster, index) in noted {
            if known.as_ref().is_none_or(|k| k.0 != cluster) {
                let of = match c.store.get(cluster).await? {
                    Some(l) => Some(l),
                    None => c.store.by_name(cluster).await?,
                };
                let Some(l) = of else { continue };
                // (0: it isn't this node's any more. What it wrote is there all the same.)
                let epoch = leases.epoch(&crate::cluster::key(&l.name)).unwrap_or(0);
                let held = self.held.lock().get(&l.id).map(|g| g.iter().map(|g| g.index_uuid.clone()).collect());
                let followed = match held {
                    Some(f) => f,
                    // (Changed without being loaded here.)
                    None => c.store.follow_grants_of(&l.id).await?.into_iter().map(|g| g.index_uuid).collect(),
                };
                known = Some((cluster, l.id, epoch, followed));
            }
            let Some((_, id, epoch, followed)) = &known else { continue };
            rows.extend(followed.iter().filter(|u| index.as_ref().is_none_or(|i| i == *u)).map(|u| (id.clone(), u.clone(), *epoch)));
        }
        if rows.is_empty() {
            return Ok(());
        }
        c.store.raise_changes(&rows.into_iter().collect::<Vec<_>>()).await
    }
}

#[async_trait]
impl FollowGrants for ControlGrants {
    async fn grant(&self, leader: &str, grant: Grant) -> EsResult<()> {
        let c = self.control()?;
        let l = c.get(leader).await.map_err(unavailable)?;
        let (leader_id, raised_by) = (l.id, c.cluster_leases().and_then(|x| x.cluster().epoch(&crate::cluster::key(&l.name))));
        // The follower names itself by catalog id; one it made up reaches nothing.
        let follower_id = self.id_of(&c, &grant.follower).await?;
        let row = FollowGrantRow { leader_id, follower_id: follower_id.clone(), index_uuid: grant.index_uuid.clone(), key_id: grant.key_id.clone(), expires_at: grant.expires_ms, created_at: crate::meter::now_ms(), change: 0, raised_by };
        c.store.put_follow_grant(&row).await.map_err(unavailable)?;
        let grant = Grant { follower: follower_id, ..grant };
        let mut held = self.held.lock();
        let of = held.entry(leader.to_string()).or_default();
        of.retain(|g| !(g.follower == grant.follower && g.index_uuid == grant.index_uuid));
        of.push(grant);
        Ok(())
    }

    async fn load(&self, leader: &str) -> EsResult<()> {
        let c = self.control()?;
        // One read at every load of every cluster: `leader` is the cluster's catalog id (how a
        // cluster of the control plane names itself), which is what the rows are keyed by. A
        // cluster without one has no rows and can't be followed.
        let rows = c.store.follow_grants_of(leader).await.map_err(unavailable)?;
        let grants = rows.into_iter().map(|r| Grant { follower: r.follower_id, index_uuid: r.index_uuid, key_id: r.key_id, expires_ms: r.expires_at }).collect();
        self.held.lock().insert(leader.to_string(), grants);
        Ok(())
    }

    fn held(&self, leader: &str) -> Vec<Grant> {
        self.held.lock().get(leader).cloned().unwrap_or_default()
    }

    async fn notify(&self, follower: &str, leader: &str, index_uuid: &str) {
        if let Some(me) = self.me.get().and_then(Weak::upgrade) {
            me.note(leader.to_string(), Some(index_uuid));
        }
        if let Ok(c) = self.control() {
            c.notify_follower(follower, index_uuid).await;
        }
    }

    async fn revoke(&self, leader: &str, grants: &[Grant]) -> EsResult<()> {
        let c = self.control()?;
        let leader_id = self.id_of(&c, leader).await?;
        let pairs: Vec<(String, String)> = grants.iter().map(|g| (g.follower.clone(), g.index_uuid.clone())).collect();
        // The rows first: a follower reads them, not this node's memory.
        c.store.delete_follow_grants(&leader_id, &pairs).await.map_err(unavailable)?;
        if let Some(of) = self.held.lock().get_mut(leader) {
            of.retain(|g| !grants.contains(g));
        }
        Ok(())
    }
}

impl Control {
    /// Tells the owner of follower cluster `follower` (a catalog id) that a leader shipped
    /// operations of its index `index_uuid` ([`FollowGrants::notify`]): here when this node
    /// owns it, else a signed message to its owner ([`crate::cluster::FOLLOW_NOTIFY`]). Best
    /// effort, never waited on by a write: a lost message is a look the fallback poll makes.
    pub(crate) async fn notify_follower(&self, follower: &str, index_uuid: &str) {
        let Ok(f) = self.get(follower).await else { return };
        if self.node.get_loaded(&f.name).is_some() {
            self.node.follow_notified(&f.name, index_uuid);
            return;
        }
        crate::cluster::notify_owner(self, &f.name, index_uuid).await;
    }

    /// Whether follower cluster `local` may read, now, index `index_uuid` of the cluster with
    /// catalog id `leader` through its remote `alias` (see the module docs).
    pub(crate) async fn follow_check(&self, local: &str, alias: &str, leader: &str, index_uuid: &str) -> FollowCheck {
        let l = match self.get(local).await {
            Ok(l) => l,
            Err(e) => return FollowCheck::Unknown(e.to_string()),
        };
        let row = match self.store.remote(&l.id, alias).await {
            Ok(Some(r)) => r,
            Ok(None) => return FollowCheck::Denied(format!("remote cluster [{alias}] was unlinked")),
            Err(e) => return FollowCheck::Unknown(e.to_string()),
        };
        if row.target_id != leader {
            return FollowCheck::Denied(format!("remote cluster [{alias}] no longer names the cluster this index follows"));
        }
        // The grant before anything else: a follower whose grant was revoked is cut off (it
        // pauses), whatever became of its leader since. The row outlives a deleted leader
        // until its purge.
        let grant = match self.store.follow_grant(leader, &l.id, index_uuid).await {
            Ok(Some(g)) if g.expires_at.is_some_and(|e| e <= crate::meter::now_ms()) => return FollowCheck::Denied(format!("the API key of remote cluster [{alias}] expired")),
            // The key that was granted is the link's key: a link made again with another key
            // asks the leader again.
            Ok(Some(g)) if g.key_id != row.key_id => return FollowCheck::Denied(format!("remote cluster [{alias}] was linked again with another key")),
            Ok(Some(g)) => g,
            Ok(None) => return FollowCheck::Denied(format!("remote cluster [{alias}] no longer grants replication of the leader index")),
            Err(e) => return FollowCheck::Unknown(e.to_string()),
        };
        let t = match self.store.get(leader).await {
            Ok(Some(t)) => t,
            // The catalog has no live cluster of that id: deleted (its kept copy is promotion's).
            Ok(None) => return FollowCheck::Gone,
            Err(e) => return FollowCheck::Unknown(e.to_string()),
        };
        // Only a no ends the follow (it pauses until someone resumes it); not knowing reads
        // nothing and is asked again.
        match self.link_holds(&row, &l, &t).await {
            Ok(true) => {
                let mark = match self.cluster_leases().map(|l| l.cluster().clone()) {
                    Some(c) => {
                        let key = crate::cluster::key(&t.name);
                        let lease = tokio::task::spawn_blocking(move || c.lease_state(&key)).await;
                        lease.ok().and_then(Result::ok).and_then(|l| grant.mark(l.as_ref()))
                    }
                    None => None,
                };
                FollowCheck::Granted { leader: t.name, mark }
            }
            Ok(false) if !crate::remotes::linkable(&l, &t) => FollowCheck::Denied(format!("remote cluster [{alias}] and this one no longer run the same flavor")),
            Ok(false) => FollowCheck::Denied(format!("whoever linked remote cluster [{alias}] may no longer administer it")),
            Err(e) => FollowCheck::Unknown(e),
        }
    }

    /// The grants cluster `id` gave its followers (for tests and the operator).
    pub async fn follow_grants(&self, id: &str) -> crate::control::Result<Vec<FollowGrantRow>> {
        let c = self.get(id).await?;
        self.store.follow_grants_of(&c.id).await.map_err(ControlError::Internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(change: i64, raised_by: Option<i64>) -> FollowGrantRow {
        FollowGrantRow { leader_id: "srch_l".into(), follower_id: "srch_f".into(), index_uuid: "u".into(), key_id: "k".into(), expires_at: None, created_at: 7, change, raised_by }
    }

    #[test]
    fn a_mark_is_the_same_only_while_nothing_changed() {
        let lease = |node: &str, epoch, runs| LeaseState { node: node.into(), epoch, runs };
        let g = grant(3, Some(5));
        let mark = g.mark(Some(&lease("a", 5, true))).unwrap();
        assert_eq!(g.mark(Some(&lease("a", 5, true))), Some(mark.clone()));
        let others = [grant(4, Some(5)).mark(Some(&lease("a", 5, true))), FollowGrantRow { created_at: 8, ..g.clone() }.mark(Some(&lease("a", 5, true))), g.mark(None)];
        for o in others {
            assert!(o.is_some_and(|o| o != mark));
        }
        // The leader's owner doesn't raise the number, or nobody knows whether it's still there.
        assert_eq!(g.mark(Some(&lease("b", 6, true))), None);
        assert_eq!(g.mark(Some(&lease("a", 5, false))), None);
        assert_eq!(grant(3, None).mark(Some(&lease("a", 5, true))), None);
        // No lease, twice.
        assert_eq!(grant(3, None).mark(None), g.mark(None));
    }

    #[tokio::test]
    async fn a_number_only_goes_up() {
        let s = crate::store::Store::memory().unwrap();
        let get = async || s.follow_grant("srch_l", "srch_f", "u").await.unwrap().map(|g| (g.change, g.raised_by));
        let raise = async |epoch: i64| s.raise_changes(&[("srch_l".into(), "u".into(), epoch), ("srch_x".into(), "u".into(), 9)]).await.unwrap();
        s.put_follow_grant(&grant(0, None)).await.unwrap();
        raise(4).await;
        assert_eq!(get().await, Some((1, Some(4))));
        raise(3).await;
        assert_eq!(get().await, Some((2, Some(4))), "an owner that was replaced");
        // A grant that replaces one is a change, and keeps the higher number.
        s.put_follow_grant(&grant(0, None)).await.unwrap();
        assert_eq!(get().await, Some((3, Some(4))));
        s.put_follow_grant(&grant(0, Some(8))).await.unwrap();
        assert_eq!(get().await, Some((4, Some(8))));
        // More than one statement takes.
        let many: Vec<(String, String, i64)> = (0..2500).map(|i| (format!("srch_{i}"), "u".to_string(), 1)).chain([("srch_l".into(), "u".into(), 9)]).collect();
        s.raise_changes(&many).await.unwrap();
        assert_eq!(get().await, Some((5, Some(9))));
    }
}
