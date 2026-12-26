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
//! - Whoever removes a link deletes its grants ([`Control::unlink_remote`]), and a purged
//!   cluster's go with it.

use crate::control::{Control, ControlError};
use async_trait::async_trait;
use search_es::remote::links::FollowCheck;
use search_es::xpack::ccr::{FollowGrants, Grant};
use search_es::{EsError, EsResult};
use std::collections::HashMap;
use std::sync::{OnceLock, Weak};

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
}

/// The control plane as search-es's [`FollowGrants`].
#[derive(Default)]
pub struct ControlGrants {
    control: OnceLock<Weak<Control>>,
    /// Grants of the clusters this node loaded, by the leader's catalog id.
    held: parking_lot::Mutex<HashMap<String, Vec<Grant>>>,
}

fn unavailable(e: impl std::fmt::Display) -> EsError {
    EsError::new(503, "status_exception", format!("the replication grants can't be reached: {e}"))
}

impl ControlGrants {
    pub(crate) fn set(&self, c: Weak<Control>) {
        let _ = self.control.set(c);
    }

    fn control(&self) -> EsResult<std::sync::Arc<Control>> {
        self.control.get().and_then(Weak::upgrade).ok_or_else(|| unavailable("the control plane is gone"))
    }

    /// The catalog id `leader` (an id or a name) stands for.
    async fn id_of(&self, c: &Control, cluster: &str) -> EsResult<String> {
        c.get(cluster).await.map(|c| c.id).map_err(unavailable)
    }
}

#[async_trait]
impl FollowGrants for ControlGrants {
    async fn grant(&self, leader: &str, grant: Grant) -> EsResult<()> {
        let c = self.control()?;
        let leader_id = self.id_of(&c, leader).await?;
        // The follower names itself by catalog id; one it made up reaches nothing.
        let follower_id = self.id_of(&c, &grant.follower).await?;
        let row = FollowGrantRow { leader_id, follower_id: follower_id.clone(), index_uuid: grant.index_uuid.clone(), key_id: grant.key_id.clone(), expires_at: grant.expires_ms, created_at: crate::meter::now_ms() };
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

    async fn notify(&self, follower: &str, _leader: &str, index_uuid: &str) {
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
        match self.store.follow_grant(leader, &l.id, index_uuid).await {
            Ok(Some(g)) if g.expires_at.is_some_and(|e| e <= crate::meter::now_ms()) => return FollowCheck::Denied(format!("the API key of remote cluster [{alias}] expired")),
            // The key that was granted is the link's key: a link made again with another key
            // asks the leader again.
            Ok(Some(g)) if g.key_id != row.key_id => return FollowCheck::Denied(format!("remote cluster [{alias}] was linked again with another key")),
            Ok(Some(_)) => {}
            Ok(None) => return FollowCheck::Denied(format!("remote cluster [{alias}] no longer grants replication of the leader index")),
            Err(e) => return FollowCheck::Unknown(e.to_string()),
        }
        let t = match self.store.get(leader).await {
            Ok(Some(t)) => t,
            // The catalog has no live cluster of that id: deleted (its kept copy is promotion's).
            Ok(None) => return FollowCheck::Gone,
            Err(e) => return FollowCheck::Unknown(e.to_string()),
        };
        // Only a no ends the follow (it pauses until someone resumes it); not knowing reads
        // nothing and is asked again.
        match self.link_holds(&row, &l, &t).await {
            Ok(true) => FollowCheck::Granted { leader: t.name },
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
