//! A project's flows (docs/previews.md, "Flows: recorded sessions as regression tests"): made from
//! a team member's session replay, edited within it, and replayed by every screenshot run of a
//! preview whose head may run them, on a copy of its data ("On a copy of its data"): the first
//! service run again as `<name>@flows` on copy-on-write copies of every branch, deleted after, so
//! a flow's writes never reach what the preview serves and the next run starts from the same data.

use super::*;
use crate::flows::{Flow, FlowFrom, FlowRun, FlowStep};
use super::main_on_change::{Copy, swap};

/// What a screenshot run's flows were taken on, and their pictures ([`Engine::flows_shot`]).
pub(super) struct FlowsShot {
    /// The flows' run: `None` where the backend took none.
    pub shot: Option<crate::ports::Shot>,
    pub on_copy: bool,
    /// Why they ran on the preview's own data, where they did.
    pub own_data: Option<String>,
}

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
            // A value given to a typed step is masked in its words from now on.
            self.stale_masks(&r.id);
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

    /// A screenshot run's flows, in a browser run of their own on `first`, the preview's first
    /// service: on a copy of every one of its branches where it can (`first` run again as
    /// `<name>@flows` on them, shut in as a replay's run is), else on the preview's own service and
    /// data, saying why. The run and the copies go after, whatever happened. An error (a copy the
    /// product failed to make) is the screenshot run's: tried again, never run on the real data.
    /// The flows that failed on timing are replayed once more ([`Engine::flows_again`]).
    pub(super) async fn flows_shot(&self, r: &Row, first: &crate::Service, opts: crate::ports::ShotOptions) -> anyhow::Result<FlowsShot> {
        let mut taken = self.flows_try(r, first, &opts).await?;
        if let Some(why) = &taken.own_data {
            self.store.log(&r.id, &format!("its flows ran on the preview's own data, and what they wrote stays: {why}"))?;
        } else if let Some(others) = self.store.services(&r.id)?.iter().skip(1).map(|s| s.name.clone()).reduce(|a, b| format!("{a}, {b}")) {
            self.store.log(&r.id, &format!("its flows ran on a copy of {}'s data, shut in: {others} didn't run on the copies and the run reached none of it, so a page's call to it failed there, as on main's", first.name))?;
        }
        if let Some(shot) = taken.shot.as_mut() {
            self.flows_again(r, first, &opts, taken.on_copy, shot).await;
        }
        Ok(taken)
    }

    /// The flows of `shot` (a flows' run) that failed on timing, replayed once more in a second
    /// flows' run on fresh copies, with the same limits (docs/previews.md, "A flow that fails only
    /// on timing is replayed once more"): the flows before the last of them too, in order, so each
    /// starts from the data it did in the first run (its digest); only the timed-out flows take the
    /// second run's checkpoints, each saying how its first try failed (`retried`). Never on the
    /// preview's own data (a second try would write into it again), never where the first try's
    /// pages sent a write to another host than their own (outside the copies: it would be sent
    /// again), and never a third try: a second run that can't be made leaves the first try's
    /// failures standing.
    async fn flows_again(&self, r: &Row, first: &crate::Service, opts: &crate::ports::ShotOptions, on_copy: bool, shot: &mut crate::ports::Shot) {
        let timed_out = crate::flows::timed_out(&opts.flows, &shot.pages);
        let Some(last) = timed_out.iter().filter_map(|(f, _)| opts.flows.iter().position(|g| g.name == f.name)).max() else { return };
        let names = timed_out.iter().map(|(f, _)| f.name.as_str()).collect::<Vec<_>>().join(", ");
        if !on_copy {
            let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing and weren't tried again: they ran on the preview's own data, which a second try would write into again"));
            return;
        }
        let flows = opts.flows[..=last].to_vec();
        // What the flows a second try replays sent outside the copies (the browser's word).
        let mut elsewhere: Vec<&str> = Vec::new();
        for p in shot.pages.iter().filter(|p| flows.iter().any(|f| f.pages().contains(&p.path))) {
            for h in &p.report.sent_elsewhere {
                if !elsewhere.contains(&h.as_str()) {
                    elsewhere.push(h);
                }
            }
        }
        if !elsewhere.is_empty() {
            let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing and weren't tried again: its pages sent writes to {}, outside the copies, which a second try would send again", elsewhere.join(", ")));
            return;
        }
        let again = crate::ports::ShotOptions { pages: flows.iter().flat_map(FlowRun::pages).collect(), flows, ..opts.clone() };
        let second = match self.flows_try(r, first, &again).await {
            Ok(FlowsShot { shot: Some(second), on_copy: true, .. }) => second,
            Ok(_) => {
                let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing and couldn't be tried again: the second run took nothing"));
                return;
            }
            Err(e) => {
                let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing and couldn't be tried again: {e:#}"));
                return;
            }
        };
        for (f, failure) in &timed_out {
            let pages = f.pages();
            // The second try's checkpoints, each saying how the first failed; one it brought
            // nothing of fails its flow as any untaken checkpoint does (never the first try's).
            shot.pages.retain(|p| !pages.contains(&p.path));
            shot.pages.extend(second.pages.iter().filter(|p| pages.contains(&p.path)).cloned().map(|mut p| {
                p.report.retried = Some(failure.clone());
                p
            }));
            let now = crate::flows::LastRun::failure(&shot.pages, f);
            let said = match now {
                None => "it passed (flaky)".to_string(),
                Some(again) => format!("it failed again at {}", again.said()),
            };
            let _ = self.store.log(&r.id, &format!("replayed its flow {} once more on fresh copies, after its first try failed on timing at {}: {said}", f.name, failure.said()));
        }
        // What the second run served is looked through for the preview's secrets too.
        shot.bodies.extend(second.bodies);
        shot.container_ms += second.container_ms;
    }

    /// One flows' run ([`Engine::flows_shot`]): on fresh copies where it can, else on the
    /// preview's own data; the run and the copies gone after.
    async fn flows_try(&self, r: &Row, first: &crate::Service, opts: &crate::ports::ShotOptions) -> anyhow::Result<FlowsShot> {
        let run = format!("{}@{}", first.name, crate::FLOWS_RUN);
        let mut made: Vec<Copy> = Vec::new();
        let onto = self.flows_onto_copies(r, first, &run, &mut made).await;
        let (service, on_copy, own_data) = match &onto {
            Ok(None) => (run.as_str(), true, None),
            Ok(Some(why)) => (first.name.as_str(), false, Some(why.clone())),
            Err(_) => ("", false, None),
        };
        let shot = match onto {
            Err(e) => Err(e),
            Ok(_) => self.apps.screenshot(&r.id, service, opts).await,
        };
        if on_copy {
            self.main_runs.lock().remove(&(r.id.clone(), run.clone()));
            if let Err(e) = self.apps.remove(&r.id, &run).await {
                warn!(preview = %r.id, error = %e, "previews: stopping the flows' run on a copy");
            }
        }
        for Copy { b, parent, from, r#ref, kept, name } in made {
            if let Err(e) = b.delete_snapshot(&parent, &from, &r#ref, kept.as_deref(), &name).await {
                warn!(preview = %r.id, error = %e, "previews: deleting the copy the flows ran on");
            }
        }
        Ok(FlowsShot { shot: shot?, on_copy, own_data })
    }

    /// `first` set to run as `run` on fresh copies of every one of the preview's branches (made
    /// into `made`): `Ok(None)`. `Ok(Some(why))` where it can't (the flows then run on the
    /// preview's own data): its service isn't on roll's runtime, or a product can't copy its
    /// branch. Never some copied and others shared: a run on a copy with the real queue would be
    /// a second consumer of it, taking what the preview's own service should.
    async fn flows_onto_copies(&self, r: &Row, first: &crate::Service, run: &str, made: &mut Vec<Copy>) -> anyhow::Result<Option<String>> {
        let here = self.apps.live_build(&r.id, &first.name).await.is_none() && self.apps.can_swap(&r.id, &first.name).await.unwrap_or(false);
        let Some(rev) = first.revision.clone().filter(|_| here) else {
            return Ok(Some(format!("{} runs on roll apps, which takes no run on a copy from roll", first.name)));
        };
        let name = flows_copy_name(&r.id);
        self.clear_flow_copies(r).await?;
        let mut vars = self.resource_env(&r.id).await?;
        for res in self.store.resources(&r.id)? {
            let Some(branch) = &res.r#ref else { continue };
            let b = self.brancher(res.kind)?.clone();
            let copy = match b.snapshot(&res.parent, branch, &name).await {
                Ok(Some(copy)) => copy,
                // What was copied goes (the caller deletes `made`): none or all.
                Ok(None) => return Ok(Some(format!("{}:{} can't be copied", res.kind.as_str(), res.parent))),
                Err(e) => anyhow::bail!("copying {}:{} for its flows: {e:#}", res.kind.as_str(), res.parent),
            };
            made.push(Copy { b: b.clone(), parent: res.parent.clone(), from: branch.clone(), r#ref: copy.r#ref.clone(), kept: copy.kept.clone(), name: name.clone() });
            let old = crate::names::with_standard(res.kind, b.connect(&res.parent, branch, res.kept.as_deref()).await?);
            let new = crate::names::with_standard(res.kind, b.connect(&res.parent, &copy.r#ref, copy.kept.as_deref()).await?);
            swap(&mut vars, &old, &new);
        }
        self.main_runs.lock().insert((r.id.clone(), run.to_string()), (rev, vars));
        Ok(None)
    }

    /// The copies a flows' run makes, gone where one is left (a crash before they went, or a
    /// delete that failed), found by their name where each product makes them.
    pub(super) async fn clear_flow_copies(&self, r: &Row) -> anyhow::Result<()> {
        self.clear_copies(&r.id, &flows_copy_name(&r.id)).await
    }

    /// Preview `id`'s copies of its branches named `name` ([`Brancher::snapshot`]), deleted where
    /// a product still has one. Never the preview's own branch or its parent, whatever a product
    /// answers.
    pub(super) async fn clear_copies(&self, id: &str, name: &str) -> anyhow::Result<()> {
        for res in self.store.resources(id)? {
            let Some(branch) = &res.r#ref else { continue };
            let b = self.brancher(res.kind)?.clone();
            let Some(left) = b.find_snapshot(&res.parent, branch, name).await? else { continue };
            anyhow::ensure!(left != *branch && left != res.parent, "refusing to delete {}:{}'s {left} as a copy: it's the preview's branch or its parent", res.kind.as_str(), res.parent);
            b.delete_snapshot(&res.parent, branch, &left, None, name).await?;
        }
        Ok(())
    }

    /// What a screenshot run of `r` replays: every flow of its project recorded on its repo and
    /// its first service, each up to its first step it can't replay; none on a fork's preview at
    /// a head nobody approved (its code would be driven with the team's steps before a writer
    /// looked at it), and on one a writer approved, none of the values given to typed steps (its
    /// code would get them, as it would `github.login`'s): each stops before its first.
    pub fn flows_for_run(&self, r: &Row) -> Result<Vec<FlowRun>> {
        let approved = r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build()));
        let Some(first) = self.store.services(&r.id)?.into_iter().next() else { return Ok(Vec::new()) };
        if !approved {
            return Ok(Vec::new());
        }
        Ok(self.store.flows(&r.project_id)?.iter().filter(|f| f.runs_on(&r.repo, &first.name)).map(|f| FlowRun::replayed(&f.name, &f.page, &f.steps, r.trusted)).collect())
    }
}

/// The checkpoints of `ran` that `pages` (what a flows' run brought back) hasn't: a page that broke
/// without a word, or a run whose report couldn't be read. Each fails its flow at its checkpoint,
/// on a blank picture, so a flow that didn't run whole never passes.
pub(super) fn untaken_checkpoints(ran: &[FlowRun], pages: &[crate::ports::PageShot]) -> Vec<crate::ports::PageShot> {
    let mut out = Vec::new();
    for f in ran {
        for (k, page) in f.pages().into_iter().enumerate() {
            if pages.iter().any(|p| p.path == page) {
                continue;
            }
            let report = crate::PageReport { step: Some("its checkpoint wasn't taken: the browser's run brought back nothing of it".into()), step_at: Some(f.checkpoint_step(k + 1)), ..Default::default() };
            out.push(crate::ports::PageShot { path: page, png: blank_png(), errors: 0, report });
        }
    }
    out
}

/// One white pixel, as a PNG.
fn blank_png() -> Vec<u8> {
    let mut out = Vec::new();
    let _ = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 255, 255, 255])).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png);
    out
}

/// The name of the copies a flows' run makes of each branch: never the preview's own branch's
/// (deleting a copy by it would delete what the preview serves).
fn flows_copy_name(id: &str) -> String {
    format!("{}-f", branch_name(id))
}
