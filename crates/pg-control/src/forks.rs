//! Branches, restores and history of projects on roll's engine ([`crate::engine`]): their data is
//! a prefix in object storage (`pg_remote`), and a branch is a copy of it as of a moment.

use crate::control::{Control, ControlError, Result};
use crate::engine::prefix;
use crate::history::{History, Target};
use crate::ids::{new_id, now};
use crate::store::{Branch, Endpoint, EndpointState, Project};
use tracing::warn;

/// One second's end, in ms: a time a person gives is a whole second.
fn end_of(second: i64) -> i64 {
    second.saturating_mul(1000).saturating_add(999)
}

impl Control {
    /// `parent`'s data, now or `at` a time, as `branch`'s. The parent goes on serving.
    pub(crate) async fn fork_branch(&self, parent: &Branch, parent_ep: &Endpoint, branch: &Branch, at: Option<Target>, schema_only: bool) -> Result<()> {
        let until = match at {
            None | Some(Target::Latest) => None,
            Some(target) => Some(self.moment(parent, target).await?),
        };
        self.fork_data(parent, parent_ep, branch.dir_name(), until, schema_only).await
    }

    async fn fork_data(&self, from: &Branch, from_ep: &Endpoint, dir: &str, until: Option<i64>, schema_only: bool) -> Result<()> {
        if schema_only {
            self.driver.docker("A structure-only branch")?;
        }
        // (Its lock: never the half of a first start.)
        let lock = self.lock(&from_ep.id);
        let _held = lock.lock().await;
        let to = prefix(dir);
        if let Err(e) = pg_remote::fork(&self.objects, &prefix(from.dir_name()), &to, until).await {
            let _ = self.objects.delete_prefix(&to).await;
            return Err(e.into());
        }
        Ok(())
    }

    /// [`Control::reset_branch`]: `branch` on a copy of `parent`'s data.
    pub(crate) async fn reset_fork(self: &std::sync::Arc<Self>, branch: &Branch, ep: &Endpoint, parent: &Branch, parent_ep: &Endpoint, schema_only: bool) -> Result<Branch> {
        // While the branch goes on serving its old data: on failure nothing changed.
        let name = new_id(&branch.id);
        self.fork_data(parent, parent_ep, &name, None, schema_only).await?;
        {
            let lock = self.lock(&ep.id);
            let _held = lock.lock().await;
            self.driver.stop(&ep.id).await?;
            self.store.set_endpoint_state(&ep.id, EndpointState::Suspended, None)?;
            self.store.close_segment(&ep.id)?;
            self.store.set_branch_data_dir(&branch.id, &name)?;
            self.store.forget_schema(&branch.id)?;
        }
        if let Err(e) = self.objects.delete_prefix(&prefix(branch.dir_name())).await {
            warn!(branch = %branch.id, error = %e, "a reset branch's old data wasn't removed");
        }
        if branch.app_password.is_some() {
            return self.ensure_app_role(&branch.project_id, &branch.id).await;
        }
        if !schema_only {
            self.hand_down_schema(&parent.id, &branch.id).await;
        }
        self.branch_in(&branch.project_id, &branch.id)
    }

    /// The moment `target` names in `branch`'s history, in unix ms: one its data can be read as
    /// of.
    pub(crate) async fn moment(&self, branch: &Branch, target: Target) -> Result<i64> {
        let at = match target {
            Target::Latest => return Ok(i64::MAX),
            Target::Time(at) => at,
            Target::Lsn { .. } => return Err(ControlError::Invalid("restore to a time: a WAL position isn't available yet".into())),
        };
        if at > now() {
            return Err(ControlError::Invalid("that time is in the future".into()));
        }
        match pg_remote::history(&self.objects, &prefix(branch.dir_name())).await? {
            Some(start) if end_of(at) >= start => Ok(end_of(at)),
            _ => Err(ControlError::Invalid("no history at that time (before the restore window)".into())),
        }
    }

    pub(crate) async fn engine_history(&self, branch: &Branch, project: &Project) -> Result<History> {
        let start = pg_remote::history(&self.objects, &prefix(branch.dir_name())).await?;
        Ok(History {
            start: start.map(|ms| ms.div_euclid(1000).max(now() - project.history_retention_s)),
            end: start.map(|_| now()),
            timeline: None,
            flush_lsn: None,
            retention_s: project.history_retention_s,
            bases: Vec::new(),
        })
    }

    /// What `branch` holds in object storage, history and all. Listed only when it may have
    /// changed: a branch at rest costs nothing.
    pub(crate) async fn stored_bytes(&self, branch_id: &str) -> Result<u64> {
        let branch = self.store.branch(branch_id)?.ok_or_else(|| ControlError::NotFound(branch_id.into()))?;
        let ep = self.store.endpoint_for_branch(branch_id)?;
        let active = ep.as_ref().map_or(0, |e| e.last_active);
        let running = ep.is_some_and(|e| e.state != EndpointState::Suspended);
        if !running
            && let Some((dir, at, bytes)) = self.sizes.lock().unwrap().get(branch_id)
            && dir == branch.dir_name()
            && *at == active
        {
            return Ok(*bytes);
        }
        let bytes = self.objects.list(&prefix(branch.dir_name())).await?.iter().map(|(_, n)| n).sum();
        // (Listed while it ran, it isn't what it stopped with.)
        if !running {
            self.sizes.lock().unwrap().insert(branch_id.to_string(), (branch.dir_name().to_string(), active, bytes));
        }
        Ok(bytes)
    }

    /// Endpoints whose engine ended by itself aren't running (or metered) any more: the next
    /// connection starts them.
    pub(crate) async fn settle_ended(&self) -> Result<()> {
        let Some(engine) = self.driver.engine() else { return Ok(()) };
        for ep in self.local_endpoints()?.into_iter().filter(|e| e.state == EndpointState::Running && engine.ports(&e.id).is_none()) {
            self.settle_one(&ep.id).await?;
        }
        Ok(())
    }

    /// `endpoint` isn't running, if this node's engine doesn't run it.
    pub(crate) async fn settle_one(&self, endpoint_id: &str) -> Result<()> {
        let Some(engine) = self.driver.engine() else { return Ok(()) };
        let lock = self.lock(endpoint_id);
        let _held = lock.lock().await;
        if engine.ports(endpoint_id).is_none() && self.store.endpoint(endpoint_id)?.is_some_and(|e| e.state != EndpointState::Suspended) {
            warn!(endpoint = endpoint_id, "its engine ended by itself");
            self.store.set_endpoint_state(endpoint_id, EndpointState::Suspended, None)?;
            self.store.close_segment(endpoint_id)?;
        }
        Ok(())
    }
}
