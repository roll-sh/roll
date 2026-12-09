//! A project's flows (docs/previews.md, "Flows: recorded sessions as regression tests"): made from
//! a team member's session replay, edited within it, and replayed by every screenshot run of a
//! preview whose head may run them, on a copy of its data ("On a copy of its data"): the service
//! the flow was recorded on run again as `<name>@flows` on copy-on-write copies of every branch,
//! deleted after, so a flow's writes never reach what the preview serves and the next run starts
//! from the same data. One run a service with flows, and one more in each other engine the project
//! asks for (`github.flow_browsers`), each on fresh copies of its own.

use super::*;
use crate::flows::{Flow, FlowFrom, FlowRun, FlowStep};
use super::main_on_change::{Copy, swap};

/// What one flows' run took, and what it ran on ([`Engine::flows_try`]).
pub(super) struct FlowsShot {
    /// The flows' run: `None` where the backend took none.
    pub shot: Option<crate::ports::Shot>,
    pub on_copy: bool,
    /// Why they ran on the preview's own data, where they did.
    pub own_data: Option<String>,
}

/// What a screenshot run's flows took, every service's and engine's runs together
/// ([`Engine::flows_shot`]).
pub(super) struct FlowsTaken {
    /// Their checkpoints (with the ones a run brought nothing of, failed), what was cut, their
    /// bodies and their containers' time: `None` where the backend took none.
    pub shot: Option<crate::ports::Shot>,
    /// Each service's: whether its flows ran on a copy, and why not where they didn't.
    pub data: Vec<(String, bool, Option<String>)>,
    /// The other engines whose run on some service broke, ran out of its time or brought back
    /// none of its checkpoints: not replayed there ([`EnginesRan`]).
    pub failed: Vec<String>,
    /// What the runs that broke took (ms): their containers' time is charged as any run's.
    pub failed_ms: u64,
}

impl FlowsTaken {
    fn add(&mut self, shot: crate::ports::Shot) {
        match &mut self.shot {
            None => self.shot = Some(shot),
            Some(all) => {
                all.pages.extend(shot.pages);
                all.skipped.pages.extend(shot.skipped.pages);
                all.bodies.extend(shot.bodies);
                all.container_ms += shot.container_ms;
            }
        }
    }
}

/// The runtime fact a screenshot run leaves beside [`FLOWS_RAN`]: how the other engines it replayed
/// the flows in (`github.flow_browsers`) went, at its head ([`EnginesRan`]), so turning one on
/// replays main's at once and one that broke is asked once more.
pub(super) const FLOWS_ENGINES: &str = "flows_engines";

/// How a preview's flows went in the other engines at `head` with the flows of digest `flows`:
/// `done` came back with their checkpoints (or can't run there: on the preview's own data, copies
/// a product can't make), or were asked twice; `tried` were asked once and didn't come back (a run
/// that broke or ran out of its time), so they're asked once more at the same head, as a failed
/// screenshot run is. Without that, main kept no checkpoint in an engine whose first run broke,
/// until its head or its flows changed, and its changes' same failures held them as their own.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct EnginesRan {
    head: String,
    flows: String,
    done: Vec<String>,
    tried: Vec<String>,
}

impl EnginesRan {
    /// A run at `head` of `flows` in `engines` starting, after `before`: each engine asked once at
    /// this head already is on its last try (done, whatever comes of it), the others tried once.
    pub(super) fn start(before: Option<Self>, head: &str, flows: &[FlowRun], engines: &[String]) -> Self {
        let digest = flows_digest(flows);
        let mut ran = before.filter(|b| b.head == head && b.flows == digest).unwrap_or_else(|| Self { head: head.to_string(), flows: digest, ..Default::default() });
        for e in engines {
            if ran.done.contains(e) {
                continue;
            }
            if ran.tried.contains(e) {
                ran.tried.retain(|t| t != e);
                ran.done.push(e.clone());
            } else {
                ran.tried.push(e.clone());
            }
        }
        ran
    }

    /// The run kept: the engines tried that didn't fail (`failed`) are done. Those still to be
    /// asked once more.
    pub(super) fn finish(&mut self, failed: &[String]) -> Vec<String> {
        let (again, done): (Vec<String>, Vec<String>) = std::mem::take(&mut self.tried).into_iter().partition(|e| failed.contains(e));
        self.done.extend(done);
        self.tried = again;
        self.tried.clone()
    }

    /// Whether every engine of `engines` is done at `head` with `flows`.
    fn settled(&self, head: &str, flows: &[FlowRun], engines: &[String]) -> bool {
        engines.is_empty() || (self.head == head && self.flows == flows_digest(flows) && engines.iter().all(|e| self.done.contains(e)))
    }
}

/// What `flows` replay, as a digest (never their given values).
fn flows_digest(flows: &[FlowRun]) -> String {
    use roll_crypto::sha2::Digest as _;
    hex::encode(&roll_crypto::sha2::Sha256::digest(serde_json::to_vec(flows).unwrap_or_default())[..12])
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
    /// are a stranger's code's), never a share link's guest's. It replays on the service it was
    /// recorded on, on a copy of the data as the first service's flows do.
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
        if !self.store.services(preview)?.iter().any(|s| s.name == service) {
            return Err(Error::BadRequest(format!("the recording's service {service} isn't the preview's any more")));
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
    /// made or changed since), or hasn't replayed them at its head in an engine the project asks
    /// for (turned on since, or its run broke once: [`EnginesRan`]): its screenshots are taken
    /// again at the same head.
    pub(super) async fn flows_due(&self, r: &Row) -> bool {
        if !self.is_main(r).await {
            return false;
        }
        let ran = self.store.runtime_fact::<Vec<FlowRun>>(&r.id, FLOWS_RAN).ok().flatten().unwrap_or_default();
        let engines = self.store.runtime_fact::<EnginesRan>(&r.id, FLOWS_ENGINES).ok().flatten().unwrap_or_default();
        let now = self.flow_engines(r);
        self.flows_for_run(r).is_ok_and(|flows| flows != ran || (!flows.is_empty() && !engines.settled(r.build(), &flows, &now)))
    }

    /// The engines the project's flows replay in besides Chromium (`github.flow_browsers`), as
    /// roll checks them.
    pub(super) fn flow_engines(&self, r: &Row) -> Vec<String> {
        let s = self.store.settings(&r.project_id).map(|s| s.github.flow_browsers).unwrap_or_default();
        s.into_iter().filter(|b| crate::flows::FLOW_BROWSERS.contains(&b.as_str())).collect()
    }

    /// A screenshot run's flows (`ran`, as [`Engine::flows_for_run`] gives them): for each service
    /// they replay on, in a browser run of their own on that service, on a copy of every one of the
    /// preview's branches where it can (the service run again as `<name>@flows` on them, shut in
    /// as a replay's run is), else on the preview's own service and data, saying why; then in each
    /// other engine `engines` names, on fresh copies again, only where the first ran on copies.
    /// The runs and the copies go after, whatever happened. An error (a copy the product failed to
    /// make for a Chromium run) is the screenshot run's: tried again, never run on the real data;
    /// another engine's run is best effort, said in the activity. The flows that failed on timing
    /// are replayed once more ([`Engine::flows_again`]), in the engine they failed in, and a
    /// checkpoint a run brought nothing of fails its flow there ([`untaken_checkpoints`]).
    pub(super) async fn flows_shot(&self, r: &Row, ran: &[FlowRun], base: &crate::ports::ShotOptions, engines: &[String]) -> anyhow::Result<FlowsTaken> {
        let services = self.store.services(&r.id)?;
        let mut taken = FlowsTaken { shot: None, data: Vec::new(), failed: Vec::new(), failed_ms: 0 };
        for (i, svc) in services.iter().enumerate() {
            let first = i == 0;
            let flows: Vec<FlowRun> = ran.iter().filter(|f| f.service.as_deref().unwrap_or(&services[0].name) == svc.name).cloned().collect();
            if flows.is_empty() {
                continue;
            }
            // `github.login` signs in on the first service's page: another's runs signed out.
            let login = if first { base.login.clone() } else { None };
            let opts = crate::ports::ShotOptions { pages: flows.iter().flat_map(FlowRun::pages).collect(), flows: flows.clone(), hide: base.hide.clone(), login, pages_only: true, ..Default::default() };
            let mut run = self.flows_try(r, svc, &opts).await?;
            if let Some(why) = &run.own_data {
                let on = if first { String::new() } else { format!(" on {}", svc.name) };
                self.store.log(&r.id, &format!("its flows{on} ran on the preview's own data, and what they wrote stays: {why}"))?;
            } else if let Some(others) = services.iter().filter(|s| s.name != svc.name).map(|s| s.name.clone()).reduce(|a, b| format!("{a}, {b}")) {
                self.store.log(&r.id, &format!("its flows ran on a copy of {}'s data, shut in: {others} didn't run on the copies and the run reached none of it, so a page's call to it failed there, as on main's", svc.name))?;
            }
            if !first && run.shot.is_some() && base.login.is_some() {
                self.store.log(&r.id, &format!("its flows on {} ran signed out: github.login signs in on {}", svc.name, services[0].name))?;
            }
            taken.data.push((svc.name.clone(), run.on_copy, run.own_data.clone()));
            if let Some(mut shot) = run.shot.take() {
                self.flows_again(r, svc, &opts, run.on_copy, &mut shot).await;
                shot.pages.extend(untaken_checkpoints(&flows, &shot.pages, None));
                taken.add(shot);
            }
            if engines.is_empty() {
                continue;
            }
            if !run.on_copy {
                let named: Vec<&str> = engines.iter().map(|e| crate::flows::in_engine(Some(e.as_str())).trim_start_matches(" in ")).collect();
                self.store.log(&r.id, &format!("its flows on {} weren't replayed in {}: they ran on the preview's own data, which another engine's replay would write into again", svc.name, named.join(" or ")))?;
                continue;
            }
            for engine in engines {
                let opts = crate::ports::ShotOptions { pages: flows.iter().flat_map(|f| f.pages_in(Some(engine.as_str()))).collect(), engine: Some(engine.clone()), ..opts.clone() };
                let started = std::time::Instant::now();
                let inn = crate::flows::in_engine(Some(engine.as_str()));
                match self.flows_try(r, svc, &opts).await {
                    Ok(FlowsShot { shot: Some(mut shot), on_copy: true, .. }) => {
                        // A run that brought back none of its checkpoints didn't come back.
                        if !opts.pages.is_empty() && !shot.pages.iter().any(|p| opts.pages.contains(&p.path)) && !taken.failed.contains(engine) {
                            taken.failed.push(engine.clone());
                        }
                        self.flows_again(r, svc, &opts, true, &mut shot).await;
                        shot.pages.extend(untaken_checkpoints(&flows, &shot.pages, Some(engine.as_str())));
                        taken.add(shot);
                    }
                    Ok(FlowsShot { on_copy: false, .. }) => self.store.log(&r.id, &format!("its flows on {} weren't replayed{inn}: its copies couldn't be made", svc.name))?,
                    Ok(FlowsShot { shot: None, .. }) => {}
                    Err(e) => {
                        // Its containers ran until it broke: charged as Chromium's are.
                        taken.failed_ms += started.elapsed().as_millis() as u64;
                        if !taken.failed.contains(engine) {
                            taken.failed.push(engine.clone());
                        }
                        self.store.log(&r.id, &format!("its flows on {} couldn't be replayed{inn}: {e:#}", svc.name))?
                    }
                }
            }
        }
        Ok(taken)
    }

    /// The flows of `shot` (a flows' run on `svc`, in `opts.engine`) that failed on timing,
    /// replayed once more in a second flows' run on fresh copies, in the same engine, with the same
    /// limits (docs/previews.md, "A flow that fails only on timing is replayed once more"): the
    /// flows before the last of them too, in order, so each starts from the data it did in the
    /// first run (its digest); only the timed-out flows take the second run's checkpoints, each
    /// saying how its first try failed (`retried`). Never on the preview's own data (a second try
    /// would write into it again), never where the first try's pages sent a write to another host
    /// than their own (outside the copies: it would be sent again), and never a third try: a
    /// second run that can't be made leaves the first try's failures standing.
    async fn flows_again(&self, r: &Row, svc: &crate::Service, opts: &crate::ports::ShotOptions, on_copy: bool, shot: &mut crate::ports::Shot) {
        let engine = opts.engine.as_deref();
        let timed_out = crate::flows::timed_out(&opts.flows, &shot.pages, engine);
        let Some(last) = timed_out.iter().filter_map(|(f, _)| opts.flows.iter().position(|g| g.name == f.name)).max() else { return };
        let names = timed_out.iter().map(|(f, _)| f.name.as_str()).collect::<Vec<_>>().join(", ");
        let inn = crate::flows::in_engine(engine);
        if !on_copy {
            let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing{inn} and weren't tried again: they ran on the preview's own data, which a second try would write into again"));
            return;
        }
        let flows = opts.flows[..=last].to_vec();
        // What the flows a second try replays sent outside the copies (the browser's word).
        let mut elsewhere: Vec<&str> = Vec::new();
        for p in shot.pages.iter().filter(|p| flows.iter().any(|f| f.pages_in(engine).contains(&p.path))) {
            for h in &p.report.sent_elsewhere {
                if !elsewhere.contains(&h.as_str()) {
                    elsewhere.push(h);
                }
            }
        }
        if !elsewhere.is_empty() {
            let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing{inn} and weren't tried again: its pages sent writes to {}, outside the copies, which a second try would send again", elsewhere.join(", ")));
            return;
        }
        let again = crate::ports::ShotOptions { pages: flows.iter().flat_map(|f| f.pages_in(engine)).collect(), flows, ..opts.clone() };
        let started = std::time::Instant::now();
        let second = match self.flows_try(r, svc, &again).await {
            Ok(FlowsShot { shot: Some(second), on_copy: true, .. }) => second,
            Ok(_) => {
                let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing{inn} and couldn't be tried again: the second run took nothing"));
                return;
            }
            Err(e) => {
                // Its containers ran until it broke: charged as any run's.
                shot.container_ms += started.elapsed().as_millis() as u64;
                let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing{inn} and couldn't be tried again: {e:#}"));
                return;
            }
        };
        for (f, failure) in &timed_out {
            let pages = f.pages_in(engine);
            // The second try's checkpoints, each saying how the first failed; one it brought
            // nothing of fails its flow as any untaken checkpoint does (never the first try's).
            shot.pages.retain(|p| !pages.contains(&p.path));
            shot.pages.extend(second.pages.iter().filter(|p| pages.contains(&p.path)).cloned().map(|mut p| {
                p.report.retried = Some(failure.clone());
                p
            }));
            let now = crate::flows::LastRun::failure(&shot.pages, f, engine);
            let said = match now {
                None => "it passed (flaky)".to_string(),
                Some(again) => format!("it failed again at {}", again.said()),
            };
            let _ = self.store.log(&r.id, &format!("replayed its flow {}{inn} once more on fresh copies, after its first try failed on timing at {}: {said}", f.name, failure.said()));
        }
        // What the second run served is looked through for the preview's secrets too.
        shot.bodies.extend(second.bodies);
        shot.container_ms += second.container_ms;
    }

    /// One flows' run ([`Engine::flows_shot`]): on fresh copies where it can, else on the
    /// preview's own data; the run and the copies gone after.
    async fn flows_try(&self, r: &Row, svc: &crate::Service, opts: &crate::ports::ShotOptions) -> anyhow::Result<FlowsShot> {
        let run = format!("{}@{}", svc.name, crate::FLOWS_RUN);
        let mut made: Vec<Copy> = Vec::new();
        let onto = self.flows_onto_copies(r, svc, &run, &mut made).await;
        let (service, on_copy, own_data) = match &onto {
            Ok(None) => (run.as_str(), true, None),
            // Another engine's replay never runs on the preview's own data.
            Ok(Some(_)) if opts.engine.is_some() => ("", false, None),
            Ok(Some(why)) => (svc.name.as_str(), false, Some(why.clone())),
            Err(_) => ("", false, None),
        };
        let shot = match onto {
            Err(e) => Err(e),
            Ok(_) if service.is_empty() => Ok(None),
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

    /// `svc` set to run as `run` on fresh copies of every one of the preview's branches (made
    /// into `made`): `Ok(None)`. `Ok(Some(why))` where it can't (the flows then run on the
    /// preview's own data): its service isn't on roll's runtime, or a product can't copy its
    /// branch. Never some copied and others shared: a run on a copy with the real queue would be
    /// a second consumer of it, taking what the preview's own service should.
    async fn flows_onto_copies(&self, r: &Row, svc: &crate::Service, run: &str, made: &mut Vec<Copy>) -> anyhow::Result<Option<String>> {
        let here = self.apps.live_build(&r.id, &svc.name).await.is_none() && self.apps.can_swap(&r.id, &svc.name).await.unwrap_or(false);
        let Some(rev) = svc.revision.clone().filter(|_| here) else {
            return Ok(Some(format!("{} runs on roll apps, which takes no run on a copy from roll", svc.name)));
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

    /// What a screenshot run of `r` replays: every flow of its project recorded on its repo, on
    /// the service it was recorded on (by service, in the preview's order, then by name), each up
    /// to its first step it can't replay; none on a fork's preview at a head nobody approved (its
    /// code would be driven with the team's steps before a writer looked at it), and on one a
    /// writer approved, none of the values given to typed steps (its code would get them, as it
    /// would `github.login`'s): each stops before its first.
    pub fn flows_for_run(&self, r: &Row) -> Result<Vec<FlowRun>> {
        let approved = r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build()));
        let services: Vec<String> = self.store.services(&r.id)?.into_iter().map(|s| s.name).collect();
        if !approved || services.is_empty() {
            return Ok(Vec::new());
        }
        let flows = self.store.flows(&r.project_id)?;
        let mut out = Vec::new();
        for (i, svc) in services.iter().enumerate() {
            for f in flows.iter().filter(|f| f.service_in(&r.repo, &services) == Some(svc.as_str())) {
                // The first service's flows say none, as they did before other services ran any.
                out.push(FlowRun { service: (i > 0).then(|| svc.clone()), ..FlowRun::replayed(&f.name, &f.page, &f.steps, r.trusted) });
            }
        }
        Ok(out)
    }
}

/// The checkpoints of `ran` in `engine` that `pages` (what a flows' run brought back) hasn't: a
/// page that broke without a word, or a run whose report couldn't be read. Each fails its flow at
/// its checkpoint, on a blank picture, so a flow that didn't run whole never passes.
pub(super) fn untaken_checkpoints(ran: &[FlowRun], pages: &[crate::ports::PageShot], engine: Option<&str>) -> Vec<crate::ports::PageShot> {
    let mut out = Vec::new();
    for f in ran {
        for (k, page) in f.pages_in(engine).into_iter().enumerate() {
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
