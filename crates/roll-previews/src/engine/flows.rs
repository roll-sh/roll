//! A project's flows (docs/previews.md, "Flows: recorded sessions as regression tests"): made from
//! a team member's session replay, edited within it, and replayed by every screenshot run of a
//! preview whose head may run them.

use super::*;
use crate::flows::{Flow, FlowFrom, FlowRun, FlowStep};

/// The runtime fact a screenshot run leaves as it starts: the flows it was asked to replay,
/// whatever it then did (a run that fails, or takes nothing, isn't asked for again until the
/// flows or the head change; a failure is tried once more, as any screenshot is).
pub(super) const FLOWS_RAN: &str = "flows_ran";

/// Which recording a flow is made from.
pub enum FlowSource {
    Session(String),
    Note(String),
}

impl Engine {
    /// `POST …/projects/{project}/flows`: a flow named `name`, derived on the server from a team
    /// member's recording on `preview` (a kept session, or a note's replay a team visitor's page
    /// sent), and what it left out. Never a fork's preview's (its page, and so its selectors,
    /// are a stranger's code's), never a share link's guest's, only the first service's (flows
    /// replay there).
    pub async fn make_flow(&self, project: &str, preview: &str, name: &str, source: FlowSource, by: &str) -> Result<(Flow, Vec<String>)> {
        if !crate::settings::state_name_ok(name) {
            return Err(Error::BadRequest("name: 1 to 40 of a-z, 0-9 and -".into()));
        }
        let r = self.store.row(preview)?;
        if r.project_id != project {
            return Err(Error::NotFound("no such preview in the project".into()));
        }
        if !r.trusted {
            return Err(Error::BadRequest("a fork's preview's recording makes no flow: its page is a stranger's code, and so are its steps".into()));
        }
        let (json, service, mut from) = match source {
            FlowSource::Session(s) => {
                let (json, service) = self.kept_session(preview, &s).await?;
                (json, service, FlowFrom { preview: preview.to_string(), repo: None, service: None, session: Some(s), note: None })
            }
            FlowSource::Note(n) => {
                let (json, service, owner) = self.kept_recording(preview, &n).await?;
                if owner != "team" {
                    return Err(Error::BadRequest("a share link's guest's recording makes no flow: only a team member's".into()));
                }
                (json, service, FlowFrom { preview: preview.to_string(), repo: None, service: None, session: None, note: Some(n) })
            }
        };
        if self.store.services(preview)?.first().is_none_or(|s| s.name != service) {
            return Err(Error::BadRequest("flows replay on the project's first service: this recording is another's".into()));
        }
        // It runs where it was recorded: that repo's previews, on that service.
        (from.repo, from.service) = (Some(r.repo.clone()), Some(service));
        let d = crate::flows::derive(&json).map_err(Error::BadRequest)?;
        let flow = self.store.create_flow(project, name, &d.page, &d.steps, &from, by)?;
        self.flows_changed(project).await;
        Ok((flow, d.said))
    }

    /// `PUT …/flows/{flow}`: renamed, or its steps replaced within what its recording gave.
    pub async fn update_flow(&self, project: &str, id: &str, name: Option<&str>, steps: Option<&[FlowStep]>, version: Option<i64>, by: &str) -> Result<Flow> {
        if name.is_some_and(|n| !crate::settings::state_name_ok(n)) {
            return Err(Error::BadRequest("name: 1 to 40 of a-z, 0-9 and -".into()));
        }
        if let Some(steps) = steps {
            let flow = self.store.flow(project, id)?.ok_or_else(|| Error::NotFound("no such flow".into()))?;
            crate::flows::check_edit(&flow.recorded, steps).map_err(Error::BadRequest)?;
        }
        let flow = self.store.update_flow(project, id, name, steps, version, by)?;
        self.flows_changed(project).await;
        Ok(flow)
    }

    /// A flow made or changed: the project's baselines (main's previews, as stories ask them)
    /// replay the flows again at their heads, so its changes' checkpoints have main's to be
    /// compared with. Nothing else wakes: branch previews and the changes' own replay them at
    /// their next push. Each is asked of its holder: converged now, which asks for its
    /// screenshot ([`Engine::flows_due`]).
    async fn flows_changed(&self, project: &str) {
        for r in self.store.rows(Some(project)).unwrap_or_default() {
            if !self.is_main(&r).await {
                continue;
            }
            if let Err(e) = self.store.update(&r.id, |row| row.next_at = 0) {
                warn!(preview = %r.id, error = %e, "previews: asking main's preview to replay its project's flows");
            }
        }
        self.kick();
    }

    /// Whether `r`, main's preview, was last asked to replay other flows than it would now (one
    /// made or changed since): its screenshots are taken again at the same head.
    pub(super) async fn flows_due(&self, r: &Row) -> bool {
        if !self.is_main(r).await {
            return false;
        }
        let ran = self.store.runtime_fact::<Vec<FlowRun>>(&r.id, FLOWS_RAN).ok().flatten().unwrap_or_default();
        self.flows_for_run(r).is_ok_and(|now| now != ran)
    }

    /// What a screenshot run of `r` replays: every flow of its project recorded on its repo and
    /// its first service, each up to its first step it can't replay; none on a fork's preview at
    /// a head nobody approved (its code would be driven with the team's steps before a writer
    /// looked at it).
    pub fn flows_for_run(&self, r: &Row) -> Result<Vec<FlowRun>> {
        let approved = r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build()));
        let Some(first) = self.store.services(&r.id)?.into_iter().next() else { return Ok(Vec::new()) };
        if !approved {
            return Ok(Vec::new());
        }
        Ok(self.store.flows(&r.project_id)?.iter().filter(|f| f.runs_on(&r.repo, &first.name)).map(|f| FlowRun::of(&f.name, &f.page, &f.steps)).collect())
    }
}
