//! A project's flows (docs/previews.md, "Flows: recorded sessions as regression tests"): made from
//! a team member's session replay, edited within it, and replayed by every screenshot run of a
//! preview whose head may run them, on a copy of its data ("On a copy of its data"): the service
//! the flow was recorded on run again as `<name>@flows` on copy-on-write copies of every branch,
//! deleted after, so a flow's writes never reach what the preview serves and the next run starts
//! from the same data. A service's flows go in runs of 40 checkpoints at most, in Chromium and in
//! each other engine the project asks for (`github.flow_browsers`), side by side, each on fresh
//! copies of its own.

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
    /// The screenshot run's flows' time was up: it didn't run, or didn't finish.
    pub late: bool,
}

/// What a screenshot run's flows took, every service's and engine's runs together
/// ([`Engine::flows_shot`]).
pub(super) struct FlowsTaken {
    /// Their checkpoints (with the ones a run brought nothing of, failed), what was cut, their
    /// bodies and their containers' time: `None` where the backend took none.
    pub shot: Option<crate::ports::Shot>,
    /// Each service's: whether its flows ran on a copy, and why not where they didn't.
    pub data: Vec<(String, bool, Option<String>)>,
    /// The checkpoints not replayed at this head, every engine's: an earlier head's are kept.
    pub kept: Vec<String>,
    /// The runs that passed whole at this head or are kept from one ([`FLOWS_PASSED`]).
    pub inputs: Vec<FlowsPassed>,
    /// The other engines one of whose runs (on some service, of some share) broke, ran out of its
    /// time or brought back none of its checkpoints: not replayed there ([`EnginesRan`]).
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
    use sha2::Digest as _;
    hex::encode(&sha2::Sha256::digest(serde_json::to_vec(flows).unwrap_or_default())[..12])
}

/// The runtime fact a screenshot run leaves as it starts: the flows it was asked to replay,
/// whatever it then did (a run that fails, or takes nothing, isn't asked for again until the
/// flows or the head change; a failure is tried once more, as any screenshot is).
pub(super) const FLOWS_RAN: &str = "flows_ran";

/// The runtime fact a change's preview keeps of its flows' runs that passed whole, and what each
/// started from ([`FlowsPassed`]): cleared before a screenshot run's pages are kept and written
/// after, so it never names checkpoints another run replaced.
pub(super) const FLOWS_PASSED: &str = "flows_passed";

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

    /// A screenshot run's flows (`ran`, as [`Engine::flows_for_run`] gives them), in runs side by
    /// side (docs/previews.md, "Hundreds of flows, side by side"): each service's shared out in
    /// runs of [`crate::flows::RUN_PAGES`] checkpoints at most ([`crate::flows::shares`]), each
    /// share in Chromium and in each other engine `engines` names, every one a browser run of its
    /// own on that service, on copies of every one of the preview's branches of its own where it
    /// can (the service run again as `<name>@flows`, `<name>@flows-2`… on them, shut in as a
    /// replay's run is), else on the preview's own service and data, one after another and in
    /// Chromium only, saying why. [`crate::flows::MAX_FLOW_RUNS`] run at once a preview, and the
    /// node's [`flow_slots`] bound every preview's; the whole stage has
    /// [`crate::flows::FLOWS_STAGE`]: a run it leaves no time to fails its flows at their
    /// checkpoints, saying so. The runs and the copies go after, whatever happened. An error (a
    /// copy the product failed to make for a Chromium run) is the screenshot run's: tried again,
    /// never run on the real data; another engine's run is best effort, said in the activity. The
    /// flows that failed on timing are replayed once more ([`Engine::flows_again`]), in the engine
    /// they failed in, and a checkpoint a run brought nothing of fails its flow there
    /// ([`untaken_checkpoints`]). On a change's preview, a run nothing it starts from changed for
    /// since it last passed whole there isn't replayed: its flows keep that head's checkpoints.
    pub(super) async fn flows_shot(&self, r: &Row, ran: &[FlowRun], base: &crate::ports::ShotOptions, engines: &[String]) -> anyhow::Result<FlowsTaken> {
        use futures::StreamExt as _;
        let until = std::time::Instant::now() + crate::flows::FLOWS_STAGE;
        let services = self.store.services(&r.id)?;
        let mut taken = FlowsTaken { shot: None, data: Vec::new(), kept: Vec::new(), inputs: Vec::new(), failed: Vec::new(), failed_ms: 0 };
        let shares = crate::flows::shares(ran);
        let mut units: Vec<FlowsUnit> = Vec::new();
        for (i, svc) in services.iter().enumerate() {
            let of_svc = |f: &FlowRun| f.service.as_deref().unwrap_or(&services[0].name) == svc.name;
            for share in 0..=shares.iter().zip(ran).filter(|(_, f)| of_svc(f)).map(|(s, _)| *s).max().unwrap_or(0) {
                let flows: Vec<FlowRun> = ran.iter().zip(&shares).filter(|(f, s)| of_svc(f) && **s == share).map(|(f, _)| f.clone()).collect();
                if flows.is_empty() {
                    continue;
                }
                for engine in std::iter::once(None).chain(engines.iter().map(|e| Some(e.clone()))) {
                    units.push(FlowsUnit { svc: svc.clone(), first: i == 0, share, engine, flows: flows.clone() });
                }
            }
        }
        // What each run starts from, and the runs that passed whole here last from the same.
        let inputs = self.flows_inputs(r, base).await?;
        let passed: Vec<FlowsPassed> = if r.change_id.is_some() && !self.is_main(r).await { self.store.runtime_fact(&r.id, FLOWS_PASSED)?.unwrap_or_default() } else { Vec::new() };
        let had: Vec<String> = self.store.page_checks(&r.id)?.into_iter().map(|p| p.path).collect();
        let mut run: Vec<(FlowsUnit, String)> = Vec::new();
        let mut kept: Vec<(String, Vec<String>, String)> = Vec::new();
        for u in units {
            let fp = u.fingerprint(&inputs);
            let pages: Vec<String> = u.flows.iter().flat_map(|f| f.pages_in(u.engine.as_deref())).collect();
            match passed.iter().find(|p| p.run == u.key() && p.inputs == fp).filter(|_| pages.iter().all(|p| had.contains(p))) {
                Some(p) => {
                    taken.kept.extend(pages);
                    taken.inputs.push(p.clone());
                    let said = format!("{}{}", u.svc.name, crate::flows::in_engine(u.engine.as_deref()));
                    match kept.iter_mut().find(|(s, _, h)| *s == said && *h == p.head) {
                        Some((_, names, _)) => names.extend(u.flows.iter().map(|f| f.name.clone())),
                        None => kept.push((said, u.flows.iter().map(|f| f.name.clone()).collect(), p.head.clone())),
                    }
                }
                None => run.push((u, fp)),
            }
        }
        for (on, names, head) in &kept {
            self.store.log(&r.id, &format!("its flows {} on {on} weren't replayed at this head: nothing their runs start from changed since {} (the service's build, the release, the data's branches, the flows' steps and the rules), so they keep that head's results", names.join(", "), short(head)))?;
        }
        // A service's runs on its own data (it can't run on copies) go one after another.
        let own: HashMap<String, tokio::sync::Mutex<()>> = services.iter().map(|s| (s.name.clone(), tokio::sync::Mutex::new(()))).collect();
        let mut runs = Vec::with_capacity(run.len());
        for (i, (u, _)) in run.iter().enumerate() {
            let own = &own[&u.svc.name];
            runs.push(async move { (i, self.flows_unit(r, u, base, own, until).await) });
        }
        let mut done: Vec<(usize, anyhow::Result<UnitTaken>)> = futures::stream::iter(runs).buffer_unordered(crate::flows::MAX_FLOW_RUNS).collect().await;
        done.sort_by_key(|(i, _)| *i);
        let mut first_err = None;
        let mut own_said: Vec<(String, Option<String>)> = Vec::new();
        for ((u, fp), (_, d)) in run.iter().zip(done) {
            match d {
                Ok(d) => {
                    if u.engine.is_none() && !d.late && !taken.data.iter().any(|(s, ..)| *s == u.svc.name) {
                        taken.data.push((u.svc.name.clone(), d.on_copy, d.own_data.clone()));
                        self.say_where_flows_ran(r, &services, &u.svc, &d, base)?;
                    }
                    // Another engine never replays on the preview's own data: said once an engine.
                    if let Some(engine) = &u.engine
                        && d.own
                        && !own_said.contains(&(u.svc.name.clone(), Some(engine.clone())))
                    {
                        own_said.push((u.svc.name.clone(), Some(engine.clone())));
                        self.store.log(&r.id, &format!("its flows on {} weren't replayed{}: they ran on the preview's own data, which another engine's replay would write into again", u.svc.name, crate::flows::in_engine(Some(engine))))?;
                    }
                    if d.late && !own_said.contains(&(u.svc.name.clone(), None)) {
                        own_said.push((u.svc.name.clone(), None));
                        self.store.log(&r.id, &format!("some of its flows' runs on {} got no time: the preview's flows have {} min a screenshot run, so their checkpoints fail, saying so", u.svc.name, crate::flows::FLOWS_STAGE.as_secs() / 60))?;
                    }
                    if d.whole {
                        taken.inputs.push(FlowsPassed { run: u.key(), inputs: fp.clone(), head: r.build().to_string() });
                    }
                    // An engine is done only when every one of its runs came back.
                    if let Some(engine) = u.engine.as_ref().filter(|_| d.failed)
                        && !taken.failed.contains(engine)
                    {
                        taken.failed.push(engine.clone());
                    }
                    taken.failed_ms += d.failed_ms;
                    if let Some(shot) = d.shot {
                        taken.add(shot);
                    }
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(taken),
        }
    }

    /// What the activity says of where `svc`'s flows ran in Chromium (`d`).
    fn say_where_flows_ran(&self, r: &Row, services: &[crate::Service], svc: &crate::Service, d: &UnitTaken, base: &crate::ports::ShotOptions) -> Result<()> {
        if d.shot.is_none() || d.late {
            return Ok(());
        }
        let first = services.first().is_some_and(|s| s.name == svc.name);
        if let Some(why) = &d.own_data {
            let on = if first { String::new() } else { format!(" on {}", svc.name) };
            self.store.log(&r.id, &format!("its flows{on} ran on the preview's own data, and what they wrote stays: {why}"))?;
        } else if let Some(others) = services.iter().filter(|s| s.name != svc.name).map(|s| s.name.clone()).reduce(|a, b| format!("{a}, {b}")) {
            self.store.log(&r.id, &format!("its flows ran on a copy of {}'s data, shut in: {others} didn't run on the copies and the run reached none of it, so a page's call to it failed there, as on main's", svc.name))?;
        }
        if !first && base.login.is_some() {
            self.store.log(&r.id, &format!("its flows on {} ran signed out: github.login signs in on {}", svc.name, services[0].name))?;
        }
        Ok(())
    }

    /// One run of a service's flows (`u`: one share of them, in one engine), tried once more where
    /// a flow failed on timing. `own`: held while a run is on the service's own data, so its runs
    /// there go one after another; `until`: when the screenshot run's flows' time is up.
    async fn flows_unit(&self, r: &Row, u: &FlowsUnit, base: &crate::ports::ShotOptions, own: &tokio::sync::Mutex<()>, until: std::time::Instant) -> anyhow::Result<UnitTaken> {
        let (svc, flows, engine) = (&u.svc, &u.flows, u.engine.as_deref());
        // `github.login` signs in on the first service's page: another's runs signed out.
        let login = if u.first { base.login.clone() } else { None };
        let opts = crate::ports::ShotOptions { pages: flows.iter().flat_map(|f| f.pages_in(engine)).collect(), flows: flows.clone(), hide: base.hide.clone(), login, pages_only: true, engine: u.engine.clone(), ..Default::default() };
        let n = crate::flows::run_index(u.share, engine);
        let mut out = UnitTaken { shot: None, on_copy: false, own_data: None, own: false, late: false, whole: false, failed: false, failed_ms: 0 };
        let started = std::time::Instant::now();
        let mut run = match self.flows_try(r, svc, n, &opts, own, until).await {
            Ok(run) => run,
            // Another engine's run is best effort: one that broke is asked once more at the same
            // head on main ([`EnginesRan`]), and its containers' time is charged as any run's.
            Err(e) if engine.is_some() && std::time::Instant::now() < until => {
                (out.failed, out.failed_ms) = (true, started.elapsed().as_millis() as u64);
                self.store.log(&r.id, &format!("its flows on {} couldn't be replayed{}: {e:#}", svc.name, crate::flows::in_engine(engine)))?;
                return Ok(out);
            }
            Err(e) if std::time::Instant::now() < until => return Err(e),
            Err(e) => {
                warn!(preview = %r.id, error = %e, "previews: a flows' run past the flows' time");
                FlowsShot::late()
            }
        };
        (out.on_copy, out.own_data, out.late) = (run.on_copy, run.own_data.clone(), run.late);
        if run.late {
            // Stopped by the flows' time (or never started): what it ran is charged, and an
            // engine's run that didn't come back is asked once more on main.
            (out.failed, out.failed_ms) = (engine.is_some(), started.elapsed().as_millis() as u64);
            let why = format!("its run got no time: the preview's flows have {} min a screenshot run", crate::flows::FLOWS_STAGE.as_secs() / 60);
            let pages = untaken_checkpoints(flows, &[], engine, &why);
            out.shot = Some(crate::ports::Shot { png: Vec::new(), speed: None, health: None, a11y: None, text: None, links: None, api: None, phone: None, pages, crops: Vec::new(), bodies: Vec::new(), login: None, skipped: Default::default(), container_ms: 0 });
            return Ok(out);
        }
        let Some(mut shot) = run.shot.take() else {
            // Another engine on the preview's own data: never replayed there; else nothing taken.
            out.own = engine.is_some() && !run.on_copy;
            return Ok(out);
        };
        // Another engine's run that brought back none of its checkpoints didn't come back.
        out.failed = engine.is_some() && !opts.pages.is_empty() && !shot.pages.iter().any(|p| opts.pages.contains(&p.path));
        self.flows_again(r, svc, n, &opts, run.on_copy, &mut shot, own, until).await;
        shot.pages.extend(untaken_checkpoints(flows, &shot.pages, engine, "its checkpoint wasn't taken: the browser's run brought back nothing of it"));
        // On the preview's own data what the flows wrote stays: the next run never starts from the same.
        out.whole = run.on_copy && flows.iter().all(|f| crate::flows::LastRun::failure(&shot.pages, f, engine).is_none());
        out.shot = Some(shot);
        Ok(out)
    }

    /// What every flows' run of `r` starts from besides its own flows, service and engine: the
    /// release's head (its migrations), the data's branches, the project's rules (masks among
    /// them), the pages' hidden parts and sign-in, and whether it's given the flows' values.
    async fn flows_inputs(&self, r: &Row, base: &crate::ports::ShotOptions) -> anyhow::Result<String> {
        let resources: Vec<(&str, String, Option<String>)> = self.store.resources(&r.id)?.into_iter().map(|x| (x.kind.as_str(), x.parent, x.r#ref)).collect();
        let settings = serde_json::to_string(&self.store.settings(&r.project_id)?)?;
        Ok(serde_json::to_string(&(self.store.released(&r.id)?, resources, settings, &base.hide, &base.login, r.trusted))?)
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
    #[allow(clippy::too_many_arguments)]
    async fn flows_again(&self, r: &Row, svc: &crate::Service, n: usize, opts: &crate::ports::ShotOptions, on_copy: bool, shot: &mut crate::ports::Shot, own: &tokio::sync::Mutex<()>, until: std::time::Instant) {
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
        let second = match self.flows_try(r, svc, n, &again, own, until).await {
            Ok(FlowsShot { shot: Some(second), on_copy: true, .. }) => second,
            Ok(FlowsShot { late: true, .. }) => {
                // Stopped by the flows' time: its containers ran until then, charged as any run's.
                shot.container_ms += started.elapsed().as_millis() as u64;
                let _ = self.store.log(&r.id, &format!("its flows {names} failed on timing{inn} and couldn't be tried again: the preview's flows' time was up"));
                return;
            }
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

    /// One flows' run ([`Engine::flows_shot`]), the `n`th of the preview's
    /// ([`crate::flows::run_index`]), in one of the node's slots: on fresh copies of its own where
    /// it can (the service run again on roll's runtime, or roll apps' view of it), else on the
    /// preview's own data (holding `own`, so one at a time there); the run, the view and the
    /// copies gone after. Within what's left of the flows' time (`until`): none left, it's `late`
    /// and nothing starts.
    async fn flows_try(&self, r: &Row, svc: &crate::Service, n: usize, opts: &crate::ports::ShotOptions, own: &tokio::sync::Mutex<()>, until: std::time::Instant) -> anyhow::Result<FlowsShot> {
        let _slot = self.flowing.clone().acquire_owned().await?;
        if until.saturating_duration_since(std::time::Instant::now()) < crate::flows::RUN_LEAST {
            return Ok(FlowsShot::late());
        }
        let run = format!("{}@{}", svc.name, crate::flows_run(n));
        let mut made: Vec<Copy> = Vec::new();
        let onto = self.flows_onto_copies(r, svc, n, &run, &mut made, until).await;
        let on_copies = match &onto {
            Ok(Onto::Run) => Some(self.flows_shoot(r, &run, None, opts, until).await),
            Ok(Onto::View(view)) => Some(self.flows_shoot(r, &svc.name, Some(view), opts, until).await),
            Ok(Onto::Own(_)) | Err(_) => None,
        };
        // The run, its view and the copies go, whatever happened.
        match &onto {
            Ok(Onto::Run) => {
                self.main_runs.lock().remove(&(r.id.clone(), run.clone()));
                if let Err(e) = self.apps.remove(&r.id, &run).await {
                    warn!(preview = %r.id, error = %e, "previews: stopping the flows' run on a copy");
                }
            }
            Ok(Onto::View(view)) => {
                if let Err(e) = self.apps.delete_view(&r.id, &svc.name, view).await {
                    warn!(preview = %r.id, error = %e, "previews: deleting the view the flows ran in");
                }
            }
            Ok(Onto::Own(_)) | Err(_) => {}
        }
        for Copy { b, parent, from, r#ref, kept, name } in made {
            if let Err(e) = b.delete_snapshot(&parent, &from, &r#ref, kept.as_deref(), &name).await {
                warn!(preview = %r.id, error = %e, "previews: deleting the copy the flows ran on");
            }
        }
        let onto = match onto {
            Err(_) if std::time::Instant::now() >= until => return Ok(FlowsShot::late()),
            onto => onto?,
        };
        let why = match (onto, on_copies) {
            (Onto::Own(why), _) => why,
            // A holder that predates views takes none: the preview's own data, as on an older roll apps.
            (_, Some(Err(e))) if e.is::<crate::ports::NoView>() => format!("{}'s instance is on {e}, so it takes no run in a view on a copy of the data", svc.name),
            (_, shot) => return FlowsShot::ended(shot.unwrap_or(Ok(None)), true, None, until),
        };
        // Another engine's replay never runs on the preview's own data.
        if opts.engine.is_some() {
            return Ok(FlowsShot { shot: None, on_copy: false, own_data: None, late: false });
        }
        let _alone = own.lock().await;
        FlowsShot::ended(self.flows_shoot(r, &svc.name, None, opts, until).await, false, Some(why), until)
    }

    /// A flows' run's browser run on `service` (in roll apps' `view` of it, where one is named),
    /// ending by the flows' time whatever its own budget.
    async fn flows_shoot(&self, r: &Row, service: &str, view: Option<&str>, opts: &crate::ports::ShotOptions, until: std::time::Instant) -> anyhow::Result<Option<crate::ports::Shot>> {
        let left = until.saturating_duration_since(std::time::Instant::now());
        let opts = crate::ports::ShotOptions { within_ms: Some(left.as_millis() as u64), view: view.map(str::to_string), ..opts.clone() };
        self.apps.screenshot(&r.id, service, &opts).await
    }

    /// Where `svc`'s `n`th flows' run goes: on fresh copies of every one of the preview's branches
    /// (made into `made`), as `run` on roll's runtime ([`Onto::Run`]) or in roll apps' view
    /// `flows-<n>` of its live deployment, ready ([`Onto::View`]); else on the preview's own
    /// service and data, saying why ([`Onto::Own`]): roll apps here has no views, a product can't
    /// copy its branch, or the view couldn't be made or failed. Never some copied and others
    /// shared: a run on a copy with the real queue would be a second consumer of it, taking what
    /// the preview's own service should. An `Err`: a copy the product failed to make, or the flows'
    /// time was up before the view was ready.
    async fn flows_onto_copies(&self, r: &Row, svc: &crate::Service, n: usize, run: &str, made: &mut Vec<Copy>, until: std::time::Instant) -> anyhow::Result<Onto> {
        let here = self.apps.live_build(&r.id, &svc.name).await.is_none() && self.apps.can_swap(&r.id, &svc.name).await.unwrap_or(false);
        let rev = svc.revision.clone().filter(|_| here);
        if rev.is_none() && !self.apps.views().await {
            return Ok(Onto::Own(format!("{} runs on roll apps, which here takes no run on a copy of the data (it predates views)", svc.name)));
        }
        // Only this run's: another's side by side is on copies of its own.
        let name = flows_copy_name(&r.id, n);
        self.clear_copies(&r.id, &name).await?;
        let mut vars = self.resource_env(&r.id).await?;
        let mut branches: Vec<crate::ports::BranchVars> = Vec::new();
        for res in self.store.resources(&r.id)? {
            let Some(branch) = &res.r#ref else { continue };
            let b = self.brancher(res.kind)?.clone();
            let copy = match b.snapshot(&res.parent, branch, &name).await {
                Ok(Some(copy)) => copy,
                // What was copied goes (the caller deletes `made`): none or all.
                Ok(None) => return Ok(Onto::Own(format!("{}:{} can't be copied", res.kind.as_str(), res.parent))),
                Err(e) => anyhow::bail!("copying {}:{} for its flows: {e:#}", res.kind.as_str(), res.parent),
            };
            made.push(Copy { b: b.clone(), parent: res.parent.clone(), from: branch.clone(), r#ref: copy.r#ref.clone(), kept: copy.kept.clone(), name: name.clone() });
            let old = crate::names::with_standard(res.kind, b.connect(&res.parent, branch, res.kept.as_deref()).await?);
            let raw = b.connect(&res.parent, &copy.r#ref, copy.kept.as_deref()).await?;
            swap(&mut vars, &old, &crate::names::with_standard(res.kind, raw.clone()));
            branches.push((res.kind, res.parent.clone(), raw));
        }
        if let Some(rev) = rev {
            self.main_runs.lock().insert((r.id.clone(), run.to_string()), (rev, vars));
            return Ok(Onto::Run);
        }
        let view = flows_view_name(n);
        Ok(match self.flows_view(r, svc, &view, &vars, &branches, until).await? {
            Ok(()) => Onto::View(view),
            Err(why) => Onto::Own(why),
        })
    }

    /// roll apps' view `name` of `svc` on the copies (`plain` and `branches`: their variables),
    /// asked for again until it's ready: `Ok(Ok(()))`. `Ok(Err(why))` where it can't be (none
    /// here, it failed, the environment is at its views' limit): the run goes on the preview's own
    /// data. `Err`: the flows' time was up first. Gone unless it's ready, and one of that name a
    /// crash left goes before it's made (the same name on other copies is another view).
    async fn flows_view(&self, r: &Row, svc: &crate::Service, name: &str, plain: &[(String, String)], branches: &[crate::ports::BranchVars], until: std::time::Instant) -> anyhow::Result<std::result::Result<(), String>> {
        let couldnt = |e: anyhow::Error| -> anyhow::Result<std::result::Result<(), String>> { Ok(Err(format!("{}'s view on a copy of the data couldn't be made: {e:#}", svc.name))) };
        let ready = async {
            if let Err(e) = self.apps.delete_view(&r.id, &svc.name, name).await {
                return couldnt(e);
            }
            loop {
                match self.apps.view(&r.id, &svc.name, name, plain, branches).await {
                    Err(e) => return couldnt(e),
                    Ok(None) => return Ok(Err(format!("{} runs on roll apps, which here takes no run on a copy of the data", svc.name))),
                    Ok(Some(crate::ports::ViewStatus::Ready)) => return Ok(Ok(())),
                    Ok(Some(crate::ports::ViewStatus::Failed(why))) => return Ok(Err(format!("{}'s view on a copy of the data failed: {why}", svc.name))),
                    Ok(Some(crate::ports::ViewStatus::Starting)) => {}
                }
                let left = until.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    anyhow::bail!("{}'s view on a copy of the data wasn't ready within the flows' time", svc.name);
                }
                tokio::time::sleep(VIEW_POLL.min(left)).await;
            }
        };
        let out = ready.await;
        if !matches!(out, Ok(Ok(()))) {
            if let Err(e) = self.apps.delete_view(&r.id, &svc.name, name).await {
                warn!(preview = %r.id, error = %e, "previews: deleting a flows' view that didn't come up");
            }
        }
        out
    }

    /// The copies and views flows' runs make, every share's, gone where one is left (a crash
    /// before they went, or a delete that failed), found by their names where each product makes
    /// them.
    pub(super) async fn clear_flow_copies(&self, r: &Row) -> anyhow::Result<()> {
        for n in 0..crate::flows::RUN_TAGS {
            self.clear_copies(&r.id, &flows_copy_name(&r.id, n)).await?;
        }
        if self.apps.views().await {
            for svc in self.store.services(&r.id)? {
                for n in 0..crate::flows::RUN_TAGS {
                    self.apps.delete_view(&r.id, &svc.name, &flows_view_name(n)).await?;
                }
            }
        }
        Ok(())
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
pub(super) fn untaken_checkpoints(ran: &[FlowRun], pages: &[crate::ports::PageShot], engine: Option<&str>, why: &str) -> Vec<crate::ports::PageShot> {
    let mut out = Vec::new();
    for f in ran {
        for (k, page) in f.pages_in(engine).into_iter().enumerate() {
            if pages.iter().any(|p| p.path == page) {
                continue;
            }
            let report = crate::PageReport { step: Some(why.to_string()), step_at: Some(f.checkpoint_step(k + 1)), ..Default::default() };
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

/// The name of the copies the preview's `n`th flows' run makes of each branch
/// ([`crate::flows::run_index`]: `-f`, then `-f2` on): never the preview's own branch's (deleting a
/// copy by it would delete what the preview serves), nor another run's, which is side by side.
fn flows_copy_name(id: &str, n: usize) -> String {
    match n {
        0 => format!("{}-f", branch_name(id)),
        n => format!("{}-f{}", branch_name(id), n + 1),
    }
}

/// The name of roll apps' view the preview's `n`th flows' run on a service there runs in
/// ([`Engine::flows_view`]): one a crash left is found by it, as the copies are.
fn flows_view_name(n: usize) -> String {
    format!("flows-{n}")
}

/// How often a flows' view that's starting is asked about again.
const VIEW_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// Where a flows' run goes ([`Engine::flows_onto_copies`]).
enum Onto {
    /// The service run again on roll's runtime as the run (`web@flows`), on the copies.
    Run,
    /// roll apps' view of that name, ready, on the copies.
    View(String),
    /// The preview's own service and data, and why.
    Own(String),
}

impl FlowsShot {
    /// The flows' time was up: it didn't run, or didn't finish.
    fn late() -> FlowsShot {
        FlowsShot { shot: None, on_copy: true, own_data: None, late: true }
    }

    /// What a browser run took: an error once the flows' time is up is `late`.
    fn ended(shot: anyhow::Result<Option<crate::ports::Shot>>, on_copy: bool, own_data: Option<String>, until: std::time::Instant) -> anyhow::Result<FlowsShot> {
        match shot {
            Err(_) if std::time::Instant::now() >= until => Ok(FlowsShot::late()),
            shot => Ok(FlowsShot { shot: shot?, on_copy, own_data, late: false }),
        }
    }
}

/// One run of a screenshot run's flows: one share of one service's, in one engine.
struct FlowsUnit {
    svc: crate::Service,
    /// The preview's first service (`github.login` signs its runs in).
    first: bool,
    share: usize,
    /// `None`: Chromium.
    engine: Option<String>,
    flows: Vec<FlowRun>,
}

impl FlowsUnit {
    /// Which of the preview's runs it is, from one screenshot run to the next.
    fn key(&self) -> String {
        format!("{}#{}@{}", self.svc.name, self.share, self.engine.as_deref().unwrap_or("chromium"))
    }

    /// What it starts from, as a digest: its service's build, its engine, its flows whole, and
    /// the preview's other inputs ([`Engine::flows_inputs`]).
    fn fingerprint(&self, inputs: &str) -> String {
        use sha2::Digest as _;
        let json = serde_json::to_string(&(&self.svc.name, &self.svc.revision, self.share, &self.engine, &self.flows, inputs)).unwrap_or_default();
        hex::encode(&sha2::Sha256::digest(json.as_bytes())[..16])
    }
}

/// What one [`FlowsUnit`] took ([`Engine::flows_unit`]).
struct UnitTaken {
    /// Its checkpoints, with what they said.
    shot: Option<crate::ports::Shot>,
    on_copy: bool,
    own_data: Option<String>,
    /// Another engine's, not replayed: the service's flows run on the preview's own data.
    own: bool,
    /// It got no time: the flows' time was up.
    late: bool,
    /// It ran on copies, came back and none of its flows failed: what a later head may keep.
    whole: bool,
    /// Another engine's run that broke, ran out of the flows' time or brought back none of its
    /// checkpoints: its engine isn't done at this head ([`EnginesRan`]).
    failed: bool,
    /// What a run that broke or was stopped took (ms): charged as any run's.
    failed_ms: u64,
}

/// A flows' run that passed whole on a change's preview, and what it started from
/// ([`FLOWS_PASSED`]): a later head whose run would start from the same isn't replayed.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct FlowsPassed {
    /// [`FlowsUnit::key`].
    pub run: String,
    /// [`FlowsUnit::fingerprint`].
    pub inputs: String,
    /// The head it passed at, whose checkpoints it keeps.
    pub head: String,
}
