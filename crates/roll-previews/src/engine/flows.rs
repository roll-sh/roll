//! A project's flows (docs/previews.md, "Flows: recorded sessions as regression tests"): made from
//! a team member's session replay, edited within it, and replayed by every screenshot run of a
//! preview whose head may run them, on a copy of its data ("On a copy of its data"): the service
//! the flow was recorded on run again as `<name>@flows` on copy-on-write copies of every branch,
//! deleted after, so a flow's writes never reach what the preview serves and the next run starts
//! from the same data. A service's flows go in runs of 40 checkpoints at most, in Chromium and in
//! each other engine the project asks for (`checks.flow_browsers`), side by side, each on fresh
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
    /// The flows not replayed because none of their code is in the push ([`crate::FLOWS_KEPT`]).
    pub not_its_code: Vec<String>,
    /// The flows replayed because main's replay kept no coverage of them, its workers' doing, and
    /// why ([`crate::FLOWS_KEPT`]).
    pub replayed: Vec<(String, crate::coverage::Off)>,
    /// The other engines that didn't replay (some of) the flows at this head, and why: said on
    /// the change, never held (docs/previews.md, "Best effort").
    pub missed: Vec<crate::EngineMissed>,
}

/// A flows' run's copies of the preview's branches couldn't be made: the context its error has.
#[derive(Debug)]
struct CopiesFailed;

impl std::fmt::Display for CopiesFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("its copies couldn't be made")
    }
}

impl FlowsTaken {
    fn add(&mut self, shot: crate::ports::Shot) {
        match &mut self.shot {
            None => self.shot = Some(shot),
            Some(all) => {
                all.pages.extend(shot.pages);
                all.skipped.pages.extend(shot.skipped.pages);
                all.bodies.extend(shot.bodies);
                all.recordings.extend(shot.recordings);
                all.container_ms += shot.container_ms;
            }
        }
    }
}

/// The runtime fact a screenshot run leaves beside [`FLOWS_RAN`]: how the other engines it replayed
/// the flows in (`checks.flow_browsers`) went, at its head ([`EnginesRan`]), so turning one on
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

/// The runtime fact a change's preview keeps of its flows' runs that passed whole, and what each
/// started from ([`FlowsPassed`]): cleared before a screenshot run's pages are kept and written
/// after, so it never names checkpoints another run replaced.
pub(super) const FLOWS_PASSED: &str = "flows_passed";

/// Which recording a flow is made from.
pub enum FlowSource {
    Session(String),
    Note(String),
}

/// A flow made from steps instead of a recording (`POST …/flows` with `steps`): a Playwright
/// test the dashboard read (docs/previews.md, "Made from a Playwright test").
pub struct Imported {
    pub name: String,
    /// The repo its service is in, where the project has that service in more than one.
    pub repo: Option<String>,
    pub service: String,
    pub page: String,
    /// Its typed steps without values (`null`): they're in `given`.
    pub steps: Vec<FlowStep>,
    /// The values given to its typed steps, by the step's number (1 on): one of their own, kept
    /// sealed, or `$NAME`, a variable of the preview's read at each run.
    pub given: std::collections::BTreeMap<String, String>,
    /// The test file's name (`checkout.spec.ts`).
    pub spec: Option<String>,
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
                (json, service, FlowFrom { preview: preview.to_string(), repo: None, service: None, session: Some(s), note: None, spec: None })
            }
            FlowSource::Note(n) => {
                let (json, service, owner) = self.kept_recording(preview, &n).await?;
                if owner != "team" {
                    return Err(Error::BadRequest("a share link's guest's recording makes no flow: only a team member's".into()));
                }
                (json, service, FlowFrom { preview: preview.to_string(), repo: None, service: None, session: None, note: Some(n), spec: None })
            }
        };
        if !self.store.web_services(preview)?.iter().any(|s| s.name == service) {
            return Err(Error::BadRequest(format!("the recording's service {service} isn't the preview's any more")));
        }
        // It runs where it was recorded: that repo's previews, on that service.
        (from.repo, from.service) = (Some(r.repo.clone()), Some(service));
        let d = crate::flows::derive(&json).map_err(Error::BadRequest)?;
        let flow = self.store.create_flow(project, name, &d.page, &d.steps, &from, by)?;
        self.flows_changed(project).await;
        Ok((flow, d.said))
    }

    /// `POST …/projects/{project}/flows` with steps: a flow made from a Playwright test, its steps
    /// held to what a recorded one's are ([`crate::flows::check_steps`]: roll's grammar, the
    /// recorder's selectors, 30 steps, 1 to 5 checkpoints; the page a path from `/`; the
    /// project's checkpoints, a 409 past them). It runs where its service is: that repo's previews,
    /// on that service, found on the project's trusted previews (the repo named where the service
    /// is in more than one). Its given values are sealed and masked as an edit's are, and an edit
    /// is held to its steps as one of a recorded flow is to its recording's.
    pub async fn import_flow(&self, project: &str, f: Imported, by: &str) -> Result<Flow> {
        if !crate::settings::state_name_ok(&f.name) {
            return Err(Error::BadRequest("name: 1 to 40 of a-z, 0-9 and -".into()));
        }
        if !crate::flows::page_ok(&f.page) {
            return Err(Error::BadRequest("page: a path from / (no query)".into()));
        }
        if f.spec.as_deref().is_some_and(|s| s.is_empty() || s.len() > 100 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))) {
            return Err(Error::BadRequest("spec: the test file's name (1 to 100 of a-z, 0-9, ., - and _)".into()));
        }
        let mut steps = f.steps;
        if steps.iter().any(|s| matches!(s, FlowStep::Type(_, Some(_)))) {
            return Err(Error::BadRequest("steps: a typed step's value goes in given, by its step's number, never in steps".into()));
        }
        for (n, value) in f.given {
            let at = n.parse::<usize>().ok().filter(|n| *n >= 1).and_then(|n| steps.get_mut(n - 1));
            let Some(FlowStep::Type(_, v)) = at else {
                return Err(Error::BadRequest(format!("given: {n} isn't the number of one of its typed steps (1 on)")));
            };
            *v = Some(value);
        }
        crate::flows::check_steps(&steps).map_err(Error::BadRequest)?;
        if steps.iter().any(|s| matches!(s, FlowStep::Type(_, Some(v)) if v.is_empty())) {
            return Err(Error::BadRequest("given: a value is something (leave a step out of given to give it later)".into()));
        }
        // Where it runs: the repo whose previews have the service (main's preview first, as the
        // one its export reads the address of).
        let mut found: Vec<(String, String, bool)> = Vec::new();
        for r in self.store.rows(Some(project))? {
            if !r.trusted || f.repo.as_deref().is_some_and(|repo| repo != r.repo) || !self.store.web_services(&r.id)?.iter().any(|s| s.name == f.service) {
                continue;
            }
            found.push((r.repo.clone(), r.id.clone(), self.is_main(&r).await));
        }
        found.sort_by_key(|(.., main)| !*main);
        let mut repos: Vec<&str> = found.iter().map(|(repo, ..)| repo.as_str()).collect();
        repos.sort_unstable();
        repos.dedup();
        let (repo, preview) = match repos.as_slice() {
            [] => return Err(Error::BadRequest(format!("service: no preview of the project{} has a service named {}", f.repo.as_deref().map(|r| format!("'s repo {r}")).unwrap_or_default(), f.service))),
            [_] => (found[0].0.clone(), found[0].1.clone()),
            many => return Err(Error::BadRequest(format!("repo: the project's repos {} each have a service named {}: say which", many.join(", "), f.service))),
        };
        let from = FlowFrom { preview, repo: Some(repo), service: Some(f.service), session: None, note: None, spec: f.spec };
        let flow = self.store.create_flow(project, &f.name, &f.page, &steps, &from, by)?;
        self.flows_changed(project).await;
        Ok(flow)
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
        // Rules that can't be read name no engines to settle by: not due until they can be.
        let Ok(now) = self.store.settings(&r.project_id).map(|s| flow_engines(&s)) else { return false };
        self.flows_for_run(r).is_ok_and(|flows| flows != ran || (!flows.is_empty() && !engines.settled(r.build(), &flows, &now)))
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
        let services = self.store.web_services(&r.id)?;
        let mut taken = FlowsTaken { shot: None, data: Vec::new(), kept: Vec::new(), inputs: Vec::new(), failed: Vec::new(), failed_ms: 0, not_its_code: Vec::new(), replayed: Vec::new(), missed: Vec::new() };
        let shares = crate::flows::shares(ran);
        let mut units: Vec<FlowsUnit> = Vec::new();
        // Each service's sign-in for its flows (`checks.logins`; the first's, `checks.login` where
        // it has none there), resolved once a run, and why there's none.
        let checks = self.store.settings(&r.project_id)?.checks;
        let logins_set = checks.logins;
        let mut logins: HashMap<String, (Option<crate::ports::Login>, Option<String>)> = HashMap::new();
        for (i, svc) in services.iter().enumerate() {
            if !ran.iter().any(|f| f.service.as_deref().unwrap_or(&services[0].name) == svc.name) {
                continue;
            }
            let login = if i == 0 && !logins_set.contains_key(&svc.name) { (base.login.clone(), None) } else { self.flows_login(r, &svc.name, i == 0).await };
            logins.insert(svc.name.clone(), login);
        }
        let signs_in = base.login.is_some() || !logins_set.is_empty();
        let replay = self.flows_with_vars(r, ran).await;
        // Main's Chromium runs say what their flows ran ([`crate::coverage`]), for changes to pick by.
        let main = self.is_main(r).await;
        // The others' Chromium runs hand back their failed flows' recordings, where they may be kept.
        let record = !main && self.keeps_flow_recordings(r)?;
        for svc in services.iter() {
            let of_svc = |f: &FlowRun| f.service.as_deref().unwrap_or(&services[0].name) == svc.name;
            for share in 0..=shares.iter().zip(ran).filter(|(_, f)| of_svc(f)).map(|(s, _)| *s).max().unwrap_or(0) {
                let flows: Vec<FlowRun> = ran.iter().zip(&shares).filter(|(f, s)| of_svc(f) && **s == share).map(|(f, _)| f.clone()).collect();
                let replay: Vec<FlowRun> = replay.iter().zip(ran.iter().zip(&shares)).filter(|(_, (f, s))| of_svc(f) && **s == share).map(|(f, _)| f.clone()).collect();
                if flows.is_empty() {
                    continue;
                }
                for engine in std::iter::once(None).chain(engines.iter().map(|e| Some(e.clone()))) {
                    let login = logins.get(&svc.name).and_then(|(l, _)| l.clone());
                    let coverage = main && engine.is_none();
                    let record = record && engine.is_none();
                    units.push(FlowsUnit { svc: svc.clone(), share, engine, flows: flows.clone(), replay: replay.clone(), login, coverage, record });
                }
            }
        }
        // What each run starts from, and the runs that passed whole here last from the same.
        let (inputs, rest) = self.flows_inputs(r, base).await?;
        let passed: Vec<FlowsPassed> = if r.change_id.is_some() && !main { self.store.runtime_fact(&r.id, FLOWS_PASSED)?.unwrap_or_default() } else { Vec::new() };
        let had: Vec<String> = self.store.page_checks(&r.id)?.into_iter().map(|p| p.path).collect();
        let browser_paths = checks.browser_paths;
        let mut run: Vec<(FlowsUnit, String)> = Vec::new();
        // (where, the flows, the head whose results they keep, none of their code is in the push)
        let mut kept: Vec<(String, Vec<String>, String, bool)> = Vec::new();
        let mut shapes = HashMap::new();
        for u in units {
            let fp = u.fingerprint(&inputs);
            let pages: Vec<String> = u.flows.iter().flat_map(|f| f.pages_in(u.engine.as_deref())).collect();
            let whole = |p: &&FlowsPassed| p.run == u.key() && pages.iter().all(|k| had.contains(k));
            let same = passed.iter().filter(whole).find(|p| p.inputs == fp);
            // Else, in Chromium, a run whose only change is its service's code, none of it its flows'.
            let rebuilt = match (same, u.engine.as_deref(), browser_paths.get(&u.svc.name)) {
                (None, None, Some(globs)) => passed.iter().filter(whole).find(|p| p.rest.as_deref() == Some(u.but_its_code(&rest).as_str()) && p.revision.is_some()).map(|p| (p, globs)),
                _ => None,
            };
            let not_its_code = match rebuilt {
                Some((p, globs)) => match self.code_unreached(r, &u, p, globs, &mut shapes).await {
                    Ok(()) => Some(p),
                    Err(why) => {
                        if let crate::coverage::Why::Off(flow, off) = &why {
                            taken.replayed.push((flow.clone(), *off));
                        }
                        let names: Vec<&str> = u.flows.iter().map(|f| f.name.as_str()).collect();
                        self.store.log(&r.id, &format!("its flows {} on {} are replayed: {}", names.join(", "), u.svc.name, why.said()))?;
                        None
                    }
                },
                None => None,
            };
            match same.or(not_its_code) {
                Some(p) => {
                    taken.kept.extend(pages);
                    taken.inputs.push(p.clone());
                    let coverage = same.is_none();
                    if coverage {
                        taken.not_its_code.extend(u.flows.iter().map(|f| f.name.clone()));
                    }
                    let said = format!("{}{}", u.svc.name, crate::flows::in_engine(u.engine.as_deref()));
                    match kept.iter_mut().find(|(s, _, h, c)| *s == said && *h == p.head && *c == coverage) {
                        Some((_, names, ..)) => names.extend(u.flows.iter().map(|f| f.name.clone())),
                        None => kept.push((said, u.flows.iter().map(|f| f.name.clone()).collect(), p.head.clone(), coverage)),
                    }
                }
                None => run.push((u, fp)),
            }
        }
        for (on, names, head, coverage) in &kept {
            let why = if *coverage {
                format!("their code isn't in this change: nothing it changes since {} is code their scripts ran on main, and roll could see all of it", short(head))
            } else {
                format!("nothing their runs start from changed since {} (the service's build, the release, the data's branches, the flows' steps and the rules)", short(head))
            };
            self.store.log(&r.id, &format!("its flows {} on {on} weren't replayed at this head: {why}, so they keep that head's results", names.join(", ")))?;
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
                        let why_out = logins.get(&u.svc.name).and_then(|(_, w)| w.clone());
                        self.say_where_flows_ran(r, &services, u, &d, signs_in, why_out.as_deref())?;
                    }
                    if let (Some(engine), Some(why)) = (&u.engine, d.missed) {
                        let m = crate::EngineMissed { engine: engine.clone(), why };
                        if !taken.missed.contains(&m) {
                            taken.missed.push(m);
                        }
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
                        taken.inputs.push(FlowsPassed { run: u.key(), inputs: fp.clone(), head: r.build().to_string(), rest: Some(u.but_its_code(&rest)), revision: u.svc.revision.clone() });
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

    /// What the activity says of where `u`'s service's flows ran in Chromium (`d`), and signed in
    /// how: `signs_in`, the project has a sign-in for some service; `why_out`, why this one's
    /// flows ran signed out where it has one (a fork's preview, its variables unread).
    fn say_where_flows_ran(&self, r: &Row, services: &[crate::Service], u: &FlowsUnit, d: &UnitTaken, signs_in: bool, why_out: Option<&str>) -> Result<()> {
        if d.shot.is_none() || d.late {
            return Ok(());
        }
        let svc = &u.svc;
        let first = services.first().is_some_and(|s| s.name == svc.name);
        if let Some(why) = &d.own_data {
            let on = if first { String::new() } else { format!(" on {}", svc.name) };
            self.store.log(&r.id, &format!("its flows{on} ran on the preview's own data, and what they wrote stays: {why}"))?;
        } else if let Some(others) = services.iter().filter(|s| s.name != svc.name).map(|s| s.name.clone()).reduce(|a, b| format!("{a}, {b}")) {
            self.store.log(&r.id, &format!("its flows ran on a copy of {}'s data, shut in: {others} didn't run on the copies and the run reached none of it, so a page's call to it failed there, as on main's", svc.name))?;
        }
        // The first service's sign-in is said with its screenshots'.
        match (&u.login, why_out) {
            (Some(l), _) if !first => self.store.log(&r.id, &format!("its flows on {} signed in through {} first (checks.logins.{})", svc.name, l.page, svc.name))?,
            (None, Some(why)) if !first => self.store.log(&r.id, &format!("its flows on {} ran signed out: {why}", svc.name))?,
            (None, None) if signs_in && !first => self.store.log(&r.id, &format!("its flows on {} ran signed out: the project gives {} no sign-in for its flows (checks.logins.{})", svc.name, svc.name, svc.name))?,
            _ => {}
        }
        Ok(())
    }

    /// One run of a service's flows (`u`: one share of them, in one engine), tried once more where
    /// a flow failed on timing. `own`: held while a run is on the service's own data, so its runs
    /// there go one after another; `until`: when the screenshot run's flows' time is up.
    async fn flows_unit(&self, r: &Row, u: &FlowsUnit, base: &crate::ports::ShotOptions, own: &tokio::sync::Mutex<()>, until: std::time::Instant) -> anyhow::Result<UnitTaken> {
        let (svc, flows, engine) = (&u.svc, &u.flows, u.engine.as_deref());
        // Its service's own sign-in (`checks.logins`, the first's `checks.login`), or none.
        let opts = crate::ports::ShotOptions { pages: flows.iter().flat_map(|f| f.pages_in(engine)).collect(), flows: u.replay.clone(), hide: base.hide.clone(), login: u.login.clone(), pages_only: true, engine: u.engine.clone(), coverage: u.coverage, record: u.record, ..Default::default() };
        let n = crate::flows::run_index(u.share, engine);
        let mut out = UnitTaken { shot: None, on_copy: false, own_data: None, own: false, late: false, whole: false, failed: false, failed_ms: 0, missed: None };
        let started = std::time::Instant::now();
        let mut run = match self.flows_try(r, svc, n, &opts, own, until).await {
            Ok(run) => run,
            // Another engine's run is best effort: one that broke is asked once more at the same
            // head on main ([`EnginesRan`]), and its containers' time is charged as any run's.
            Err(e) if engine.is_some() && std::time::Instant::now() < until => {
                (out.failed, out.failed_ms) = (true, started.elapsed().as_millis() as u64);
                out.missed = Some(if e.downcast_ref::<CopiesFailed>().is_some() { crate::MissedWhy::Copies } else { crate::MissedWhy::Broke });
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
            // Another engine's is best effort: its checkpoints go, said on the change, held by
            // nothing. Chromium's fail their flows, as any checkpoint not taken does.
            if engine.is_some() {
                out.missed = Some(crate::MissedWhy::OutOfTime);
                return Ok(out);
            }
            let why = format!("its run got no time: the preview's flows have {} min a screenshot run", crate::flows::FLOWS_STAGE.as_secs() / 60);
            let pages = untaken_checkpoints(flows, &[], engine, &why);
            out.shot = Some(crate::ports::Shot { png: Vec::new(), speed: None, health: None, a11y: None, text: None, links: None, api: None, phone: None, pages, crops: Vec::new(), bodies: Vec::new(), login: None, skipped: Default::default(), coverage: Vec::new(), recordings: Vec::new(), container_ms: 0 });
            return Ok(out);
        }
        let Some(mut shot) = run.shot.take() else {
            // Another engine on the preview's own data: never replayed there; else nothing taken.
            out.own = engine.is_some() && !run.on_copy;
            out.missed = out.own.then_some(crate::MissedWhy::OwnData);
            return Ok(out);
        };
        untype(&mut shot, &opts);
        // Another engine's run that brought back none of its checkpoints didn't come back.
        out.failed = engine.is_some() && !opts.pages.is_empty() && !shot.pages.iter().any(|p| opts.pages.contains(&p.path));
        if out.failed {
            out.missed = Some(crate::MissedWhy::NothingBack);
        }
        self.flows_again(r, svc, n, &opts, run.on_copy, &mut shot, own, until).await;
        shot.pages.extend(untaken_checkpoints(flows, &shot.pages, engine, "its checkpoint wasn't taken: the browser's run brought back nothing of it"));
        // A page that asked to sign in says something only of a run that wasn't signed in.
        if opts.login.is_some() {
            for p in &mut shot.pages {
                p.report.signin = false;
            }
        }
        // On the preview's own data what the flows wrote stays: the next run never starts from the same.
        out.whole = run.on_copy && flows.iter().all(|f| crate::flows::LastRun::failure(&shot.pages, f, engine).is_none());
        // What each flow that passed ran, for the changes' pushes to pick by: one that failed
        // stopped short of code a passing run reaches. One whose workers turned its coverage off
        // keeps only why, which a change's push that replays it says.
        if let (true, Some(rev)) = (u.coverage, svc.revision.as_deref()) {
            for ran in std::mem::take(&mut shot.coverage).into_iter().filter(|c| c.whole || c.covered.off.is_some()) {
                let Some(f) = flows.iter().find(|f| f.name == ran.flow) else { continue };
                if crate::flows::LastRun::failure(&shot.pages, f, None).is_some() {
                    continue;
                }
                if let Err(e) = self.store.keep_flow_coverage(&r.project_id, &f.name, &svc.name, rev, &flows_digest(std::slice::from_ref(f)), &ran.covered) {
                    warn!(preview = %r.id, error = %e, "previews: keeping what a flow ran");
                }
            }
        }
        out.shot = Some(shot);
        Ok(out)
    }

    /// What every flows' run of `r` starts from besides its own flows, service and engine: the
    /// release's head (its migrations), the data's branches, the project's rules (masks among
    /// them), the pages' hidden parts and sign-in, and whether it's given the flows' values.
    /// And the same without the release's head: what a run whose only change is its service's code
    /// starts from (the release's code is never a browser's, so a push that leaves its flows' runs
    /// alone touched none of it: [`crate::coverage::pick`]).
    async fn flows_inputs(&self, r: &Row, base: &crate::ports::ShotOptions) -> anyhow::Result<(String, String)> {
        let resources: Vec<(&str, String, Option<String>)> = self.store.resources(&r.id)?.into_iter().map(|x| (x.kind.as_str(), x.parent, x.r#ref)).collect();
        let settings = serde_json::to_string(&self.store.settings(&r.project_id)?)?;
        let released = self.store.released(&r.id)?;
        Ok((serde_json::to_string(&(&released, &resources, &settings, &base.hide, r.trusted))?, serde_json::to_string(&(released.is_some(), &resources, &settings, &base.hide, r.trusted))?))
    }

    /// Whether a change's push may keep `u`'s result from `p`, the run that passed whole on its
    /// preview at an earlier revision of `u`'s service, where only the service's code changed
    /// since (docs/previews.md, "Flows picked by what a change's code reaches"): by what main's
    /// replays ran at the change's merge base ([`crate::coverage::pick`]), against every file that
    /// differs between the merge base and either revision (main's coverage is the merge base's:
    /// what the change did before the kept run is that run's code too, and a revert, or main's
    /// changes a rebase brought in, differ there too), with `globs` the paths only the service's
    /// browser runs (`checks.browser_paths`). `shapes` keeps the files read for one push's runs.
    async fn code_unreached(&self, r: &Row, u: &FlowsUnit, p: &FlowsPassed, globs: &[String], shapes: &mut HashMap<String, Option<crate::coverage::Shape>>) -> std::result::Result<(), crate::coverage::Why> {
        use crate::coverage::{Covered, Why};
        let (Some(from), Some(to)) = (p.revision.as_deref(), u.svc.revision.as_deref()) else { return Err(Why::PathsUnknown) };
        let repo = u.svc.repo.as_str();
        let Some(at) = self.source.merge_base(repo, to).await.ok().flatten() else { return Err(Why::PathsUnknown) };
        let between = |a: String, b: String| async move {
            self.source.files_between(repo, &a, &b).await.unwrap_or_else(|e| {
                warn!(preview = %r.id, error = %e, "previews: reading what a push changed for its flows");
                None
            })
        };
        let (Some(to_files), Some(from_files)) = (between(at.clone(), to.to_string()).await, between(at.clone(), from.to_string()).await) else { return Err(Why::PathsUnknown) };
        // Each file once, in place only where it is in both.
        let mut files: Vec<(String, bool)> = to_files.clone();
        for (path, in_place) in &from_files {
            match files.iter_mut().find(|(p, _)| p == path) {
                Some((_, m)) => *m &= *in_place,
                None => files.push((path.clone(), *in_place)),
            }
        }
        let rows = self.store.flow_coverage(&r.project_id, &u.svc.name, &at).unwrap_or_default();
        let ran: Vec<(&str, Option<&Covered>)> = u.flows.iter().map(|f| (f.name.as_str(), rows.iter().find(|(n, s, _)| *n == f.name && *s == flows_digest(std::slice::from_ref(f))).map(|(.., c)| c))).collect();
        let seen: Vec<&Covered> = rows.iter().map(|(.., c)| c).collect();
        let browser: Vec<code_control::review::pattern::Pattern> = globs.iter().filter_map(|g| code_control::review::pattern::Pattern::new(g)).collect();
        let mut read = std::collections::BTreeMap::new();
        if files.len() <= crate::coverage::MAX_CHANGED {
            for path in crate::coverage::wanted(&ran, &files, &browser) {
                let key = format!("{repo}\n{at}\n{from}\n{to}\n{path}");
                if !shapes.contains_key(&key) {
                    let at_from = from_files.iter().any(|(p, _)| *p == path);
                    let shape = self.shape(repo, &at, &path, to, at_from.then_some(from)).await;
                    shapes.insert(key.clone(), shape);
                }
                if let Some(Some(shape)) = shapes.get(&key) {
                    read.insert(path, shape.clone());
                }
            }
        }
        crate::coverage::pick(&ran, &seen, Some(&files), &browser, &read)
    }

    /// File `path` of `repo` read where a push changed it since merge base `at` (to `to`, and to
    /// `from` where that changed it too) and where its functions are ([`crate::coverage::shape`]):
    /// none where it can't be read whole, within [`crate::coverage::SHAPE_BYTES`].
    async fn shape(&self, repo: &str, at: &str, path: &str, to: &str, from: Option<&str>) -> Option<crate::coverage::Shape> {
        let read = |rev: String| async move { self.source.file_at(repo, &rev, path, crate::coverage::SHAPE_BYTES).await.ok().flatten() };
        let base = read(at.to_string()).await?;
        let mut revisions = vec![read(to.to_string()).await?];
        if let Some(from) = from {
            revisions.push(read(from.to_string()).await?);
        }
        let path = path.to_string();
        tokio::task::spawn_blocking(move || crate::coverage::shape(&path, &base, &revisions.iter().map(Vec::as_slice).collect::<Vec<_>>())).await.ok().flatten()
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
            Ok(FlowsShot { shot: Some(mut second), on_copy: true, .. }) => {
                untype(&mut second, &again);
                second
            }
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
        // What each flow tried again ran is its second try's.
        shot.coverage.retain(|c| !timed_out.iter().any(|(f, _)| f.name == c.flow));
        shot.coverage.extend(second.coverage.into_iter().filter(|c| timed_out.iter().any(|(f, _)| f.name == c.flow)));
        // And its recording, where it failed again.
        shot.recordings.retain(|c| !timed_out.iter().any(|(f, _)| f.name == c.flow));
        shot.recordings.extend(second.recordings.into_iter().filter(|c| timed_out.iter().any(|(f, _)| f.name == c.flow)));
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
            onto => onto.map_err(|e| e.context(CopiesFailed))?,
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
    /// here, it failed, or roll apps refused it any way but one: the environment is at its views'
    /// limit, the deployment's image is gone, its runtime can't shut a view in): the run goes on
    /// the preview's own data. `Err`: the flows' time was up first, or the name is another
    /// deployment's view ([`crate::ports::ViewTaken`], roll apps' 409 `name_taken` only). Gone unless it's ready, and one of that name a
    /// crash left goes before it's made (the same name on other copies is another view).
    async fn flows_view(&self, r: &Row, svc: &crate::Service, name: &str, plain: &[(String, String)], branches: &[crate::ports::BranchVars], until: std::time::Instant) -> anyhow::Result<std::result::Result<(), String>> {
        let couldnt = |e: anyhow::Error| -> anyhow::Result<std::result::Result<(), String>> { Ok(Err(format!("{}'s view on a copy of the data couldn't be made: {e:#}", svc.name))) };
        let ready = async {
            if let Err(e) = self.apps.delete_view(&r.id, &svc.name, name).await {
                return couldnt(e);
            }
            // The deployment it's of, read once: a deploy while it starts mustn't name another.
            let deployment = match self.apps.active_deployment(&r.id, &svc.name).await {
                Ok(Some(d)) => d,
                Ok(None) => return Ok(Err(format!("{} has no live deployment in its preview", svc.name))),
                Err(e) => return couldnt(e),
            };
            loop {
                match self.apps.view(&r.id, &svc.name, name, &deployment, plain, branches).await {
                    // Taken by another deployment's: tried again later, never on the preview's own data.
                    Err(e) if e.is::<crate::ports::ViewTaken>() => return Err(e),
                    Err(e) => return couldnt(e),
                    Ok(None) => return Ok(Err(format!("{} runs on roll apps, which here takes no run on a copy of the data", svc.name))),
                    Ok(Some(crate::ports::ViewStatus::Ready(unreached))) => {
                        // Links with no copy roll apps shuts out of the view (fail-closed), as roll's
                        // runtime reaches nothing it wasn't given copies of: said (when they change),
                        // so a flow that failed calling one says why.
                        self.say_unreached(r, svc, unreached);
                        return Ok(Ok(()));
                    }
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
        if !matches!(out, Ok(Ok(())))
            && let Err(e) = self.apps.delete_view(&r.id, &svc.name, name).await
        {
            warn!(preview = %r.id, error = %e, "previews: deleting a flows' view that didn't come up");
        }
        out
    }

    /// The links `svc`'s flows' view reaches none of, said in the preview's activity when they
    /// aren't what it last said there (a failed write is only warned of: the run goes on).
    fn say_unreached(&self, r: &Row, svc: &crate::Service, unreached: Vec<String>) {
        let key = (r.id.clone(), svc.name.clone());
        // Nothing said yet is as none unreached.
        if self.views_unreached.lock().get(&key).map_or(unreached.is_empty(), |was| *was == unreached) {
            return;
        }
        if !unreached.is_empty()
            && let Err(e) = self.store.log(&r.id, &format!("{}'s view on the copies reaches none of {} (no copy of theirs), so a page's call through them failed there, as on main's", svc.name, unreached.join(", ")))
        {
            warn!(preview = %r.id, error = %e, "previews: saying what a flows' view reaches none of");
            return;
        }
        self.views_unreached.lock().insert(key, unreached);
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

    /// `ran` as its runs replay it: each typed value that names a variable of the preview's
    /// (`$NAME`, a flow made from a Playwright test's `process.env`) in its place, read from the
    /// preview's own environment as a sign-in's `$NAME`s are and masked wherever its words are
    /// kept. A flow whose variable the preview hasn't, or whose variables couldn't be read, stops
    /// before that step, saying so. Read only where a flow names one.
    async fn flows_with_vars(&self, r: &Row, ran: &[FlowRun]) -> Vec<FlowRun> {
        let names = |s: &FlowStep| matches!(s, FlowStep::Type(_, Some(v)) if crate::settings::var_ref(v).is_some());
        if !ran.iter().any(|f| f.steps.iter().any(names)) {
            return ran.to_vec();
        }
        let vars = self.login_vars(r, "flows").await.map_err(|e| format!("{e:#}"));
        let mut used = Vec::new();
        let mut out = ran.to_vec();
        for f in &mut out {
            for i in 0..f.steps.len() {
                let (sel, name) = match &f.steps[i] {
                    FlowStep::Type(sel, Some(v)) => match crate::settings::var_ref(v) {
                        Some(name) => (sel.clone(), name.to_string()),
                        None => continue,
                    },
                    _ => continue,
                };
                let stop = match vars.as_ref().map(|vars| vars.get(&name)) {
                    Ok(Some(value)) if FlowStep::Type(sel.clone(), Some(value.clone())).ok() => {
                        used.push(value.clone());
                        f.steps[i] = FlowStep::Type(sel.clone(), Some(value.clone()));
                        continue;
                    }
                    Ok(Some(_)) => format!("type {sel}: ${name} isn't a value roll types (one line, 200 characters at most)"),
                    Ok(None) => format!("type {sel}: ${name} isn't a variable of the preview's"),
                    Err(e) => format!("type {sel}: the preview's variables couldn't be read: {e}"),
                };
                f.steps.truncate(i);
                f.stop = Some(stop);
                break;
            }
        }
        self.add_masks(&r.id, used);
        out
    }

    /// What a screenshot run of `r` replays: every flow of its project recorded on its repo, on
    /// the service it was recorded on (by service, in the preview's order, then by name), each up
    /// to its first step it can't replay; none on a fork's preview at a head nobody approved (its
    /// code would be driven with the team's steps before a writer looked at it), and on one a
    /// writer approved, none of the values given to typed steps (its code would get them, as it
    /// would `checks.login`'s): each stops before its first.
    pub fn flows_for_run(&self, r: &Row) -> Result<Vec<FlowRun>> {
        let approved = r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build()));
        // A flow is of a page: never a worker's.
        let services: Vec<String> = self.store.web_services(&r.id)?.into_iter().map(|s| s.name).collect();
        if !approved || services.is_empty() {
            return Ok(Vec::new());
        }
        let flows = self.store.flows(&r.project_id)?;
        let mut out = Vec::new();
        for (i, svc) in services.iter().enumerate() {
            for f in flows.iter().filter(|f| f.service_in(&r.repo, &services) == Some(svc.as_str())) {
                // The first service's flows say none, as they did before other services ran any.
                out.push(FlowRun { service: (i > 0).then(|| svc.clone()), version: f.version, ..FlowRun::replayed(&f.name, &f.page, &f.steps, r.trusted) });
            }
        }
        Ok(out)
    }
}

/// The engines the project's flows replay in besides Chromium (`checks.flow_browsers`), as roll
/// checks them.
pub(super) fn flow_engines(s: &crate::Settings) -> Vec<String> {
    s.checks.flow_browsers.iter().filter(|b| crate::flows::FLOW_BROWSERS.contains(&b.as_str())).cloned().collect()
}

/// No reason in `shot` quotes what its run (`opts`) typed, a flow or its sign-in
/// ([`crate::flows::why_untyped`]): done as each run comes back, where the values are known, before
/// anything reads a reason (the activity, the second try's `retried`).
fn untype(shot: &mut crate::ports::Shot, opts: &crate::ports::ShotOptions) {
    let typed = opts.flows.iter().flat_map(|f| &f.steps).filter_map(|s| match s {
        FlowStep::Type(_, text) => text.as_deref(),
        _ => None,
    });
    let signed_in = opts.login.iter().flat_map(|l| &l.steps).filter_map(|s| match s {
        crate::settings::Step::Type(_, text) => Some(text.as_str()),
        _ => None,
    });
    let typed: Vec<&str> = typed.chain(signed_in).collect();
    for p in shot.pages.iter_mut().filter(|p| crate::flows::flow_key(&p.path).is_some()) {
        p.report.step = p.report.step.take().map(|why| crate::flows::why_untyped(why, &typed));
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
    share: usize,
    /// `None`: Chromium.
    engine: Option<String>,
    flows: Vec<FlowRun>,
    /// `flows` as its runs replay them: their `$NAME`s in place ([`Engine::flows_with_vars`]).
    replay: Vec<FlowRun>,
    /// The sign-in its runs take first (`checks.logins`, the first service's `checks.login`).
    login: Option<crate::ports::Login>,
    /// Main's Chromium run: it says what each flow ran ([`crate::coverage`]).
    coverage: bool,
    /// Another preview's Chromium run that may keep its failed flows' recordings
    /// ([`Engine::keeps_flow_recordings`]).
    record: bool,
}

impl FlowsUnit {
    /// Which of the preview's runs it is, from one screenshot run to the next.
    fn key(&self) -> String {
        format!("{}#{}@{}", self.svc.name, self.share, self.engine.as_deref().unwrap_or("chromium"))
    }

    /// What it starts from, as a digest: its service's build, its engine, its flows whole (with
    /// what their `$NAME`s read, as its sign-in's), and the preview's other inputs
    /// ([`Engine::flows_inputs`]).
    fn fingerprint(&self, inputs: &str) -> String {
        use roll_crypto::sha2::Digest as _;
        let json = serde_json::to_string(&(&self.svc.name, &self.svc.revision, self.share, &self.engine, &self.replay, &self.login, inputs)).unwrap_or_default();
        hex::encode(&roll_crypto::sha2::Sha256::digest(json.as_bytes())[..16])
    }

    /// [`FlowsUnit::fingerprint`] without its service's build: `rest` is
    /// [`Engine::flows_inputs`]'s second.
    fn but_its_code(&self, rest: &str) -> String {
        use roll_crypto::sha2::Digest as _;
        let json = serde_json::to_string(&(&self.svc.name, self.share, &self.engine, &self.replay, &self.login, rest)).unwrap_or_default();
        hex::encode(&roll_crypto::sha2::Sha256::digest(json.as_bytes())[..16])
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
    /// Another engine's run that didn't come back (or can't run there), and why.
    missed: Option<crate::MissedWhy>,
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
    /// [`FlowsUnit::fingerprint`] of what it started from but its service's code (the release's
    /// head left out), and the revision of the service it ran: a later push that changed only the
    /// service's code may keep it by what its flows ran on main ([`Engine::code_unreached`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// A failed flow's run's recording as it's read ([`Engine::flow_recording`]).
pub struct FlowRecording {
    /// The cleaned recording, with its steps (`recording::flow_run`'s JSON).
    pub json: String,
    /// The preview the run was on.
    pub preview: String,
    /// Its flow's service's origin there: the only one its player loads anything from.
    pub origin: String,
    /// A fork's preview's: its page's words are from outside the team.
    pub outside: bool,
}

impl Engine {
    /// `GET …/flows/{flow}/recording`: flow `flow`'s last run's recording, kept where it failed on
    /// a preview that keeps them (docs/previews.md, "A failed flow's run as a replay"); 404 when its
    /// last run kept none (it passed, it was main's, or the project's sessions' bytes let it go).
    pub async fn flow_recording(&self, project: &str, flow: &str) -> Result<FlowRecording> {
        let (store, p, f) = (self.store.clone(), project.to_string(), flow.to_string());
        let (kept, of) = tokio::task::spawn_blocking(move || Ok::<_, Error>((store.flow_recording(&p, &f)?, store.flow(&p, &f)?)))
            .await
            .map_err(|e| Error::Internal(format!("opening a flow's recording: {e}")))??;
        let (Some((json, preview)), Some(of)) = (kept, of) else { return Err(Error::NotFound("its last run kept no recording: only a failed run on a preview that keeps them has one".into())) };
        let service = of.from.service.unwrap_or_default();
        let origin = self.service_origin(&preview, &service).unwrap_or_default();
        let outside = self.store.row(&preview).map_or(true, |r| !r.trusted);
        Ok(FlowRecording { json, preview, origin, outside })
    }
}
