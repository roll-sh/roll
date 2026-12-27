//! Bringing one preview to its desired state, and deleting one.

use super::*;
use crate::ports::Branched;

/// What [`Engine::mask_branch`] masked: the columns (by rules or by default; never `keep`), and
/// those masked by default (column, why).
#[derive(Default)]
pub(super) struct Masked {
    /// Those with a rule of which the parent itself hides more: hidden as both say.
    pub(super) kept: Vec<String>,
    pub(super) columns: Vec<String>,
    pub(super) by_default: Vec<(String, String)>,
}

/// A branch [`Engine::masked_branch`] made, and what it masked there. Column (or field) names
/// only, never a value or a credential.
#[derive(Debug, Clone)]
pub struct MaskedBranch {
    /// The branch, as the product made it.
    pub branched: Branched,
    /// Columns whose rule (`keep` too) shows more than the parent's own mask: what that hides is
    /// hidden too.
    pub masks_kept: Vec<String>,
    /// The columns or fields masked, by the project's rules and by default (never a `keep`
    /// one). Empty means nothing was masked, whatever the reason: a product that can't mask
    /// (Redis, buckets, streams, queues…), structure only with no rules, or every column `keep`.
    pub masked: Vec<String>,
    /// Those of `masked` that no rule named: masked because they look like people's data.
    pub by_default: Vec<String>,
    /// [`Engine::mask_digest`] for the branch's parent as it was masked: when it differs from
    /// what `mask_digest` says now, the project's rules moved, and a fresh branch is due.
    pub digest: String,
}

/// A service kept on its earlier build at a head (`roll.toml` `watch`): the head, and the
/// revision it runs.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct KeptBuild {
    pub head: String,
    pub revision: String,
}

/// Said of columns whose rule shows more than their database does.
const KEPT_MASKS: &str = "the database itself hides more of these than the rules, and that stays hidden in previews (to show more, change its masks on the database)";

/// How long one resource's columns are read for mask suggestions before it's named in `unread`.
pub const SUGGEST_READ_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a parent's statistics are read for a subset's estimate (each `where` is planned for
/// a few seconds at most) before the estimate gives up.
pub const ESTIMATE_READ_FOR: std::time::Duration = std::time::Duration::from_secs(20);

/// How strong a Postgres lock mode is (`pg_locks.mode`): `ShareLock` (5) and up make writes wait,
/// `AccessExclusiveLock` (8) reads too.
fn lock_rank(mode: &str) -> u8 {
    match mode {
        "AccessShareLock" => 1,
        "RowShareLock" => 2,
        "RowExclusiveLock" => 3,
        "ShareUpdateExclusiveLock" => 4,
        "ShareLock" => 5,
        "ShareRowExclusiveLock" => 6,
        "ExclusiveLock" => 7,
        "AccessExclusiveLock" => 8,
        _ => 0,
    }
}

/// How long a converge holds its claim on making a masked base (a dead one's lapses).
const MASK_BASE_HOLD_MS: i64 = 30 * 60_000;
/// How long a branch waits for a masked base another converge is making.
const MASK_BASE_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// The data a preview of `project` branches under `s` (`trusted`: not a fork's): every data
/// resource on its canvas the rules don't skip, and the outside database its rules name (first,
/// so it takes `DATABASE_URL`), with how each is branched.
pub(super) fn data_wanted(project: &roll_workspace::Project, s: &Settings, trusted: bool) -> Vec<(Kind, String, Mode)> {
    let outside = s.database.iter().map(|d| d.resource());
    let canvas = project.resources.iter().filter_map(|res| Kind::of_workspace(res.kind).map(|k| (k, res.r#ref.clone())));
    outside.chain(canvas).filter_map(|(k, parent)| s.mode_for(k, &parent, trusted).map(|m| (k, parent, m))).collect()
}

/// The runtime fact of a preview that didn't start for a rule its runtime can't keep (why).
const UNKEPT: &str = "unkept";
/// The runtime fact of a preview no screenshot is taken of, for want of a browser (what it said).
const NO_BROWSER: &str = "no_browser";
/// What a browser that's a task of its own leaves out of a preview's run, as said (a runtime fact).
const BROWSER_APART: &str = "browser_apart";

impl Engine {
    pub(super) async fn converge_one(&self, r: Row) {
        let id = r.id.clone();
        // While it converges its `next_at` is a lease, not 0: a request meanwhile (a variable
        // removed, a push, a keep) sets it to 0, which is a change, so it bumps the generation and
        // this converge doesn't settle over it. A crash mid-converge is retried when it ends.
        let lease = self.store.now_ms().unwrap_or_default() + CONVERGE_LEASE_MS;
        if self.store.update(&id, |row| row.next_at = lease).is_err() {
            return;
        }
        let deleting = r.desired == Desired::Deleted;
        let result = if deleting { self.teardown(&r).await } else { self.converge(&r).await };
        Counters::add(&self.counters.converges);
        match result {
            Ok(()) => {}
            Err(e) => {
                Counters::add(&self.counters.converge_failures);
                let msg = format!("{e:#}");
                warn!(preview = %id, error = %msg, "previews: converging");
                let now = self.store.now_ms().unwrap_or_default();
                let updated = self.store.update(&id, |row| {
                    row.attempts += 1;
                    // Asked for again meanwhile (deleted, reset): now, not after the backoff.
                    row.next_at = if row.generation == r.generation { now + (BACKOFF_MS << (row.attempts - 1).clamp(0, 10)).min(MAX_BACKOFF_MS) } else { 0 };
                    row.error = Some(msg.chars().take(4000).collect());
                    if !deleting {
                        row.state = State::Failed;
                    }
                });
                if let Ok(row) = updated {
                    let _ = self.store.log(&id, &format!("failed: {}", msg.lines().next().unwrap_or("")));
                    // Its change's author is told, once a head (a retry that fails again tells nobody).
                    if row.state == State::Failed && row.desired != Desired::Deleted {
                        self.tell_failed(&row).await;
                    }
                    if row.attempts == 1 {
                        self.report(row).await;
                    }
                }
            }
        }
    }

    /// A product's error as a preview may show it: masked as its logs are (its branches'
    /// credentials, its secrets); when what to mask can't be read, without its details.
    async fn masked_error(&self, id: &str, e: &anyhow::Error) -> String {
        match self.masks(id).await {
            Ok(hide) => code_control::ci::mask(&format!("{e:#}"), &hide),
            Err(_) => "(its details are hidden: what to mask in them couldn't be read)".into(),
        }
    }

    pub(super) fn brancher(&self, kind: Kind) -> anyhow::Result<&Arc<dyn Brancher>> {
        self.branchers.get(&kind).ok_or_else(|| anyhow::anyhow!("roll {} isn't on this node, so it can't be branched", kind.as_str()))
    }

    /// Refuses masks `new` adds or changes over `old` that a product says can't work (a NoSQL
    /// key column, a string mask on a search field that isn't text). A product that can't be asked (not on this node, unreachable) doesn't hold
    /// the settings up: its own read policy still applies. Answers what to say of the others: the
    /// columns of which the database itself hides more, which stays hidden ([`Self::mask_branch`]).
    pub(crate) async fn check_masks(&self, old: &Settings, new: &Settings) -> crate::Result<Vec<String>> {
        let (mut problems, mut said) = (Vec::new(), Vec::new());
        for (key, columns) in &new.masking {
            let Some((kind, parent)) = key.strip_prefix("nosql:").map(|p| (Kind::Nosql, p)).or_else(|| key.strip_prefix("search:").map(|p| (Kind::Search, p))) else { continue };
            let changed: BTreeMap<String, String> = columns.iter().filter(|(c, f)| old.masking.get(key).and_then(|o| o.get(*c)) != Some(f)).map(|(c, f)| (c.clone(), f.clone())).collect();
            if changed.is_empty() {
                continue;
            }
            let Ok(b) = self.brancher(kind) else { continue };
            // `keep` isn't a mask: nothing for the product to refuse.
            let added: BTreeMap<String, String> = changed.iter().filter(|(_, f)| f.trim() != crate::mask::KEEP).map(|(c, f)| (c.clone(), f.clone())).collect();
            match b.hide_as_parent(parent, &mut added.clone()).await {
                Ok(kept) => {
                    let kept: Vec<String> = kept.into_iter().filter(|c| changed.contains_key(c)).collect();
                    if !kept.is_empty() {
                        said.push(format!("masking: {key}: {KEPT_MASKS}: {}", kept.join(", ")));
                    }
                }
                Err(e) => warn!(error = %e, "comparing {} masks with {parent}'s own", kind.as_str()),
            }
            if added.is_empty() {
                continue;
            }
            match b.mask_problems(parent, &added).await {
                Ok(p) => problems.extend(p.into_iter().map(|p| format!("masking: {key}: {p}"))),
                Err(e) => tracing::warn!(error = %e, "checking {} masks against {parent}'s schema", kind.as_str()),
            }
        }
        if problems.is_empty() { Ok(said) } else { Err(crate::Error::BadRequest(problems.join("; "))) }
    }

    /// The `[preview]` roll suggests for each of the project's repos (`GET …/suggest`): the repos
    /// on its canvas it stands for (`Workspace::trusts`, as its previews run them), each read on
    /// its default branch's head by roll apps' detector, files only. A project whose services are
    /// roll apps' gets none (`why` says so), as does a repo whose `roll.toml` has a `[preview]`.
    pub async fn suggest(&self, project_id: &str) -> crate::Result<serde_json::Value> {
        let project = self.workspace_project(project_id)?;
        if self.apps.catalog(project_id).await.map_err(|e| crate::Error::Internal(format!("reading the project's services: {e:#}")))?.is_some_and(|c| !c.is_empty()) {
            return Ok(serde_json::json!({ "repos": [], "why": "its previews run its roll apps services, which say how they build" }));
        }
        let repos: Vec<String> = project
            .resources
            .iter()
            .filter(|x| x.kind == roll_workspace::Kind::Repo && !x.r#ref.starts_with("git:") && self.workspace.trusts(&project, x.kind, &x.r#ref))
            .map(|x| x.r#ref.clone())
            .collect();
        let mut out = Vec::new();
        for repo in &repos {
            out.push(match self.source.suggest(repo).await {
                Ok(Some(s)) => s,
                Ok(None) => crate::suggest::RepoSuggestion::none(repo, "roll can't read this repo here"),
                Err(e) => crate::suggest::RepoSuggestion::none(repo, format!("couldn't read it: {e:#}")),
            });
        }
        let why = repos.is_empty().then_some("it has no repository");
        Ok(serde_json::json!({ "repos": out, "why": why }))
    }

    /// Columns of the project's data that look like people's data and aren't masked yet
    /// (`GET …/mask-suggestions`): of every Postgres, NoSQL and search resource on its canvas that
    /// the project stands for (`Workspace::trusts`) and `may_read` allows (a scoped token's grant
    /// for that resource), whatever its rule now (the dialog shows them under those on `branch`,
    /// as the rule being edited says), at most [`crate::mask::SUGGEST_COLUMNS_MAX`] columns read
    /// each. A resource that isn't read is named in `unread`, with why: it sleeps (reading it
    /// would wake it), it didn't answer within [`SUGGEST_READ_FOR`], it couldn't be read, or it
    /// has more columns than are read.
    pub async fn mask_suggestions(&self, project_id: &str, may_read: impl Fn(Kind, &str) -> bool) -> crate::Result<serde_json::Value> {
        let max = crate::mask::SUGGEST_COLUMNS_MAX;
        let project = self.workspace_project(project_id)?;
        let s = self.store.settings(project_id)?;
        let resources: Vec<(Kind, String)> = project
            .resources
            .iter()
            .filter(|r| self.workspace.trusts(&project, r.kind, &r.r#ref))
            .filter_map(|r| Kind::of_workspace(r.kind).map(|k| (k, r.r#ref.clone())))
            .filter(|(k, parent)| matches!(k, Kind::Postgres | Kind::Nosql | Kind::Search) && may_read(*k, parent))
            .collect();
        // `None`: not read in time.
        let read = futures::future::join_all(resources.iter().map(|(k, parent)| async move {
            let b = match self.brancher(*k) {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            };
            tokio::time::timeout(SUGGEST_READ_FOR, b.columns(parent, max + 1)).await.ok()
        }))
        .await;
        let (mut suggestions, mut unread) = (Vec::new(), Vec::new());
        for ((kind, parent), columns) in resources.iter().zip(read) {
            let key = format!("{}:{parent}", kind.as_str());
            let why = match columns {
                Some(Ok(c)) => Ok(c),
                Some(Err(e)) if e.is::<crate::ports::Asleep>() => Err("asleep: open it to read its columns".to_string()),
                Some(Err(e)) => {
                    warn!(resource = %key, error = %format!("{e:#}"), "previews: reading columns for mask suggestions");
                    Err("its columns couldn't be read".into())
                }
                None => Err(format!("its columns weren't read within {} s", SUGGEST_READ_FOR.as_secs())),
            };
            let mut columns = match why {
                Ok(c) => c,
                Err(why) => {
                    unread.push(serde_json::json!({ "resource": key, "why": why }));
                    continue;
                }
            };
            if columns.len() > max {
                columns.truncate(max);
                unread.push(serde_json::json!({ "resource": key, "why": format!("only its first {max} columns were read") }));
            }
            // A name with a dot can't be named by a mask: one that looks like people's data fails
            // what's masked by default, so it's said here first.
            let dotted = columns.iter().filter(|c| c.dotted && crate::mask::suggest(*kind, c).is_some()).count();
            if dotted > 0 {
                unread.push(serde_json::json!({ "resource": key, "why": format!("{dotted} column(s) that look like people's data have a dot in a name, which no mask can name: rename them") }));
            }
            let masked = s.masking.get(&key);
            for c in columns.iter().filter(|c| !c.dotted) {
                // Already masked, or a path the settings wouldn't take as a mask.
                let unnameable = c.path.len() > 200 || (*kind == Kind::Search && c.path.contains(['*', ',', '/', ' ', '\\']));
                if unnameable || masked.is_some_and(|m| if *kind == Kind::Postgres { crate::mask::names_column(m, &c.path) } else { m.contains_key(&c.path) }) {
                    continue;
                }
                if let Some(x) = crate::mask::suggest(*kind, c) {
                    suggestions.push(serde_json::json!({ "resource": key, "path": c.path, "rule": x.rule, "why": x.why, "carries": x.carries }));
                }
            }
        }
        Ok(serde_json::json!({ "suggestions": suggestions, "unread": unread }))
    }

    /// What a subset of the project's Postgres resource `resource` (`postgres:<ref>`, one on its
    /// canvas that the project stands for) would keep (`POST …/subset-estimate`): under `rules`
    /// (a draft, checked as the settings check it), else the rules saved for it, following the
    /// relations saved for it. From the parent's statistics alone ([`crate::subset`]), read for
    /// [`ESTIMATE_READ_FOR`] at most; a parent that sleeps isn't woken for it (409), and a
    /// relation the subset would refuse is refused as it would be (400).
    pub async fn subset_estimate(&self, project_id: &str, resource: &str, rules: Option<crate::settings::SubsetRule>) -> crate::Result<crate::subset::Estimate> {
        let project = self.workspace_project(project_id)?;
        let Some(parent) = resource.strip_prefix("postgres:") else {
            return Err(crate::Error::BadRequest(format!("resource: {resource:?} isn't \"postgres:<ref>\" (only a Postgres branch can be a subset)")));
        };
        let on_canvas = project.resources.iter().any(|r| Kind::of_workspace(r.kind) == Some(Kind::Postgres) && r.r#ref == parent && self.workspace.trusts(&project, r.kind, &r.r#ref));
        if !on_canvas {
            return Err(crate::Error::NotFound(format!("{resource} isn't a database of {project_id}'s")));
        }
        let settings = self.store.settings(project_id)?;
        let rules = match rules {
            Some(r) => {
                r.check().map_err(|e| crate::Error::BadRequest(format!("rules: {e}")))?;
                r
            }
            None => settings.subset.get(resource).cloned().unwrap_or_default(),
        };
        let b = self.brancher(Kind::Postgres).map_err(|e| crate::Error::Conflict(e.to_string()))?;
        let stats = match tokio::time::timeout(ESTIMATE_READ_FOR, b.subset_stats(parent, &rules, settings.relations_of(resource))).await {
            Err(_) => return Err(crate::Error::Conflict(format!("{resource}'s statistics weren't read within {} s", ESTIMATE_READ_FOR.as_secs()))),
            Ok(Err(e)) if e.is::<crate::ports::Asleep>() => return Err(crate::Error::Conflict(format!("{resource} is asleep: open it to estimate a subset (reading its statistics would wake it)"))),
            Ok(Err(e)) if e.is::<crate::ports::Refused>() => return Err(crate::Error::BadRequest(format!("{resource}: {e}"))),
            Ok(Err(e)) => return Err(crate::Error::Internal(format!("reading {resource}'s statistics: {e:#}"))),
            Ok(Ok(None)) => return Err(crate::Error::BadRequest(format!("{resource} can't be a subset"))),
            Ok(Ok(Some(s))) => s,
        };
        crate::subset::estimate(&stats, &rules).map_err(crate::Error::BadRequest)
    }

    /// A head nobody approved yet: nothing of it runs (its services sleep) until a writer does.
    async fn await_approval(&self, r: &Row) -> anyhow::Result<()> {
        for svc in self.store.services(&r.id)? {
            self.apps.sleep(&r.id, &svc.name).await;
            self.store.set_service(&r.id, &svc.name, ServiceState::Sleeping, None, None)?;
        }
        let row = self.store.update(&r.id, |row| {
            row.state = State::AwaitingApproval;
            row.next_at = if row.generation == r.generation { SETTLED } else { 0 };
            row.attempts = 0;
            row.error = None;
        })?;
        self.report(row).await;
        Ok(())
    }

    /// `r` doesn't start: what runs its project's code here can't keep its rules (`why`,
    /// [`Settings::unkept_at_start`]). Whatever of it ran is stopped, it's `failed` with the
    /// reason, and it waits there until a push or its rules saved converge it again: it isn't
    /// retried into the same refusal, and its activity says why once.
    async fn refuse_unkept(&self, r: &Row, why: &str) -> anyhow::Result<()> {
        for svc in self.store.services(&r.id)? {
            self.apps.sleep(&r.id, &svc.name).await;
            self.store.set_service(&r.id, &svc.name, ServiceState::Sleeping, None, None)?;
        }
        let new = self.store.set_runtime_fact(&r.id, UNKEPT, Some(&why.to_string()))?;
        let row = self.store.update(&r.id, |row| {
            row.state = State::Failed;
            row.next_at = if row.generation == r.generation { SETTLED } else { 0 };
            row.attempts = 0;
            row.error = Some(why.to_string());
        })?;
        if new {
            self.store.log(&r.id, why)?;
        }
        self.report(row).await;
        Ok(())
    }

    /// `r`'s project's rules couldn't be read (`why`): nothing of it is copied, masked or started,
    /// and it says so ([`crate::RULES_UNREAD`]), once a head. What it already has stays as it is:
    /// one that's up goes on running. They're read again in a minute.
    async fn rules_unread(&self, r: &Row, why: &crate::Error) -> anyhow::Result<()> {
        warn!(preview = %r.id, project = %r.project_id, error = %why, "previews: nothing is copied or started by rules that can't be read");
        let again = self.store.now_ms()? + RULES_UNREAD_AGAIN_MS;
        let row = self.store.update(&r.id, |row| {
            if !matches!(row.state, State::Ready | State::Sleeping) {
                row.state = State::Failed;
            }
            row.attempts = 0;
            row.next_at = if row.generation == r.generation { again } else { 0 };
            row.error = Some(crate::RULES_UNREAD.into());
        })?;
        if r.error.as_deref() != Some(crate::RULES_UNREAD) {
            self.store.log(&r.id, crate::RULES_UNREAD)?;
            self.report(row).await;
        }
        Ok(())
    }

    /// No browser runs beside a preview where `r`'s project's code runs (`can`): nothing is
    /// taken at its head, and its activity says what that leaves out, once.
    /// `closed`: a browser runs here, as a task of its own with the internet, which never loads
    /// the pages of code held to roll's products.
    /// A fork's preview there under `egress_forks: "roll"`, when the project's own previews are
    /// compared: a required review still holds its change (the project's rule, never its
    /// author's runtime, lets go of one).
    fn say_no_browser(&self, r: &Row, can: &crate::ports::Can, closed: bool) {
        let s = self.store.settings(&r.project_id).ok();
        let required = s.as_ref().is_some_and(|s| s.visual_review == crate::settings::VisualReviewRule::Required);
        let holds = s.as_ref().is_some_and(|s| s.browser_for(can, true));
        let held = match (required, holds) {
            (false, _) => "",
            (true, false) => "; visual_review: \"required\" holds no change here",
            (true, true) => "; visual_review: \"required\" still holds this change, as the project's own previews are compared: with egress_forks \"open\" its pages are taken, or an admin's bypass lands it",
        };
        let why = match closed {
            true => format!("its code is held to roll's products, and this server's runtime ({}) runs its browser as a task of its own, with the internet", can.runtime),
            false => format!("this server's runtime ({}) runs no browser beside a preview", can.runtime),
        };
        let said = format!("no screenshots: {why}, so its pages aren't compared with main's, its flows aren't replayed and its notes get no crop{held}");
        if self.store.set_runtime_fact(&r.id, NO_BROWSER, Some(&said)).unwrap_or(false) {
            let _ = self.store.log(&r.id, &said);
        }
    }

    /// roll's browser is a task of its own where `r`'s project's code runs (`can`): it takes
    /// Chromium's run, and the activity says what the project asks for beyond it, once (and
    /// again when that changes).
    fn say_browser_apart(&self, r: &Row, can: &crate::ports::Can, flows: bool, browsers: bool, stories: bool) {
        let left: Vec<&str> = [(flows, "its flows aren't replayed"), (browsers, "its first page isn't taken in the other browsers"), (stories, "its Storybook's stories aren't taken")].into_iter().filter(|(asked, _)| *asked).map(|(_, what)| what).collect();
        if left.is_empty() {
            let _ = self.store.set_runtime_fact::<String>(&r.id, BROWSER_APART, None);
            return;
        }
        let said = format!("screenshots here come from a browser task of its own (this server's runtime is {}), which takes Chromium's pages only: {}", can.runtime, left.join(", "));
        if self.store.set_runtime_fact(&r.id, BROWSER_APART, Some(&said)).unwrap_or(false) {
            let _ = self.store.log(&r.id, &said);
        }
    }

    /// One data resource of a preview brought to what its rules want (branched, reset, masked,
    /// given credentials): `(whether it was reset, a problem to say)`. The resources of a preview
    /// are independent, so a converge runs them together.
    #[allow(clippy::too_many_arguments)]
    async fn converge_resource(&self, r: &Row, s: &Settings, name: &str, res: ResourceRow, reset_due: bool, asked: &[String], seeded: Option<&str>) -> anyhow::Result<(bool, Option<String>)> {
        let mut reset = false;
        let key = format!("{}:{}", res.kind.as_str(), res.parent);
        let b = match self.brancher(res.kind) {
            Ok(b) => b.clone(),
            Err(e) => {
                let msg = e.to_string();
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| {
                    x.state = ResourceState::Failed;
                    x.error = Some(msg.clone());
                })?;
                return Ok((false, Some(msg)));
            }
        };
        match &res.r#ref {
            None => {
                // As of `data_at` where the product keeps history (structure-only needs none).
                let at = s.data_at.as_deref().filter(|_| res.mode == Mode::Branch).and_then(|a| crate::settings::data_at_secs(a, self.store.now_ms().unwrap_or(0) / 1000));
                let past = match at {
                    Some(at) => b.branch_at(&res.parent, name, res.mode, at).await.map_err(|e| anyhow::anyhow!("branching {key} as of {at}: {e:#}"))?,
                    None => None,
                };
                if at.is_some() && past.is_none() {
                    self.store.log(&r.id, &format!("{key} keeps no history: branched as of now, not data_at"))?;
                }
                // From its seeded base (`seed.base`: seeded, and masked where it's masked, once),
                // or a masked resource from its parent's masked base (masked once, then
                // copy-on-write), where the product can and the data is as of now.
                let based = match seeded {
                    Some(base) => {
                        let made = b.branch_from(&res.parent, base, name, Mode::Branch).await.map_err(|e| anyhow::anyhow!("branching {key} from its seeded base: {e:#}"))?;
                        let made = made.ok_or_else(|| anyhow::anyhow!("{key} can't branch from its seeded base"))?;
                        self.store.log(&r.id, &format!("branched {key} from its seeded base"))?;
                        Some(made)
                    }
                    None if past.is_none() && at.is_none() => self.branch_from_mask_base(r, s, &key, &res, &b, name).await?,
                    None => None,
                };
                let from_base = based.is_some();
                let made = match past.or(based) {
                    Some(m) => m,
                    None => self.make_branch(&b, s, &key, &res.parent, name, res.mode).await?,
                };
                // Recorded at once (a crash mustn't lose it), Ready only once it's masked.
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| {
                    x.r#ref = Some(made.r#ref.clone());
                    x.kept = made.kept.clone();
                    x.state = ResourceState::Pending;
                    x.error = None;
                })?;
                self.store.set_base_schema(&r.id, res.kind, &res.parent, None)?;
                self.store.log(&r.id, &format!("branched {key} as {}", made.r#ref))?;
                self.store.set_seed_needed(&r.id, true)?;
                if from_base {
                    // Its base was masked by these rules (a seeded one made on its masked base, or
                    // on a parent that isn't masked): nothing to rewrite here.
                    self.store.set_mask_digest(&r.id, res.kind, &res.parent, &rules_digest(s, &key))?;
                } else {
                    // Masked, then settled (a subset), as every other branch of the project's is
                    // ([`Self::masked_branch`]); the preview's own bookkeeping after.
                    let masked = self.finish_branch(&b, &r.project_id, &key, &res.parent, &made, res.mode, s).await?;
                    self.said_masked(&r.id, &key, s, masked)?;
                }
                self.keep_base(&r.id, &b, &res, &made.r#ref, s).await?;
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| x.state = ResourceState::Ready)?;
            }
            Some(branch) if reset_due || asked.iter().any(|a| a == "*" || *a == key) => {
                // Earlier pushes' copies of the data being replaced go with it.
                self.drop_pinned_data(&r.id, |d| d.kind == res.kind && d.parent == res.parent).await?;
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| x.state = ResourceState::Resetting)?;
                let at = s.data_at.as_deref().filter(|_| res.mode == Mode::Branch).and_then(|a| crate::settings::data_at_secs(a, self.store.now_ms().unwrap_or(0) / 1000));
                let past = match at {
                    Some(at) => b.reset_at(&res.parent, branch, res.kept.as_deref(), name, res.mode, at).await.map_err(|e| anyhow::anyhow!("resetting {key} as of {at}: {e:#}"))?,
                    None => None,
                };
                let fresh = match past {
                    Some(f) => f,
                    None => b.reset(&res.parent, branch, res.kept.as_deref(), name, res.mode).await.map_err(|e| anyhow::anyhow!("resetting {key}: {e:#}"))?,
                };
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| {
                    x.r#ref = Some(fresh.r#ref.clone());
                    x.kept = fresh.kept.clone();
                    x.state = ResourceState::Resetting;
                    x.error = None;
                    x.bytes = 0;
                })?;
                // Restore points put back from the old branch's own history (Redis's reset is a
                // new database) can't go into this one: they go.
                if fresh.r#ref != *branch && b.points_need_their_branch() {
                    self.drop_points(&r.id, |d| d.kind == res.kind && d.parent == res.parent).await?;
                }
                self.store.set_base_schema(&r.id, res.kind, &res.parent, None)?;
                self.store.log(&r.id, &format!("reset {key} from its parent"))?;
                self.store.set_seed_needed(&r.id, true)?;
                self.mask(&r.id, &b, &key, &fresh.r#ref, s).await?;
                self.keep_base(&r.id, &b, &res, &fresh.r#ref, s).await?;
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| x.state = ResourceState::Ready)?;
                reset = true;
            }
            // Made (or reset) but not finished: masks again, then Ready. No base is kept here: a
            // branch masked again in place (changed rules, not Postgres) holds what the change's
            // seed and release wrote, and one made just before a crash has none (compared with
            // its parent alone). A masked Postgres one here is only ever `Pending`, just branched
            // (no code of the preview's has run in it): one left `Resetting` was branched again
            // before this.
            Some(branch) if res.state != ResourceState::Ready => {
                self.mask(&r.id, &b, &key, branch, s).await?;
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| {
                    x.state = ResourceState::Ready;
                    x.error = None;
                })?;
            }
            // Recorded without credentials (from before its product handed any out): get them,
            // so its services never need the product's own.
            Some(branch) if res.kept.is_none() => {
                if let Some(kept) = b.credentials(&res.parent, branch, name).await.map_err(|e| anyhow::anyhow!("credentials for {key}: {e:#}"))? {
                    self.store.set_resource(&r.id, res.kind, &res.parent, |x| x.kept = Some(kept.clone()))?;
                    self.store.log(&r.id, &format!("{key} has credentials of its own now"))?;
                }
            }
            Some(_) => {}
        }
        Ok((reset, None))
    }

    /// Bring one active preview to its desired state.
    /// What a preview's branches, its earlier pushes' copies and its roll apps services used, read
    /// again (step 2 of a converge, and a sleeping preview's pass between its converges).
    pub(super) async fn read_usage(&self, r: &Row, now: i64) -> anyhow::Result<()> {
        for res in self.store.resources(&r.id)? {
            let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { continue };
            match b.usage(&res.parent, branch).await {
                Ok(u) => self.store.set_resource(&r.id, res.kind, &res.parent, |x| {
                    x.bytes = u.bytes;
                    x.usd_month = u.storage_usd_month;
                    x.usd_hour = u.active_usd_hour;
                    x.spent_usd = u.month_to_date_usd;
                })?,
                Err(e) => warn!(preview = %r.id, kind = res.kind.as_str(), error = %e, "previews: reading usage"),
            }
        }
        // And the earlier pushes' copies, which count in its cost and size cap too.
        for d in self.store.pinned_data(&r.id)? {
            let Ok(b) = self.brancher(d.kind) else { continue };
            match b.usage(&d.parent, &d.r#ref).await {
                Ok(u) => self.store.set_pinned_usage(&r.id, &d, &u)?,
                Err(e) => warn!(preview = %r.id, kind = d.kind.as_str(), error = %e, "previews: reading an earlier push's copy's usage"),
            }
        }
        // And what roll apps billed its services there (their builds too).
        for svc in self.store.services(&r.id)? {
            if let Some(usd) = self.apps.spent_usd(&r.id, &svc.name).await {
                self.store.set_service_spend(&r.id, &svc.name, usd)?;
            }
        }
        self.usage_read.lock().insert(r.id.clone(), now);
        Ok(())
    }

    pub(super) async fn converge(&self, r: &Row) -> anyhow::Result<()> {
        // A fork's head waits for a writer's approval; nothing of it runs meanwhile.
        if let Some(change) = &r.change_id {
            let Some(c) = self.source.change(change).await? else {
                self.mark_deleted(&r.id, "the change was deleted")?;
                return Ok(());
            };
            // The change moved on since this pass read it: converge again on its new head (the
            // next pass records it), never deploying a head nobody checked.
            if c.head != r.head && c.open {
                self.store.update(&r.id, |row| row.next_at = 0)?;
                return Ok(());
            }
            if !c.may_run() {
                return self.await_approval(r).await;
            }
        } else if !self.git_head_may_run(r)? {
            return self.await_approval(r).await;
        }
        if r.state == State::Queued {
            self.store.update(&r.id, |row| row.next_at = if row.generation == r.generation { SETTLED } else { 0 })?;
            return Ok(());
        }
        // Never "no rules". Any other error (the database's) fails this round and is tried again,
        // as everywhere.
        let s = match self.store.settings(&r.project_id) {
            Err(e @ crate::Error::RulesUnread { .. }) => return self.rules_unread(r, &e).await,
            read => read?,
        };
        // A head that may run, under rules what runs it here can't keep (code held to roll's
        // products where no network can be closed: `egress` saved before it was refused at save,
        // or `egress_forks`' default for an approved fork): nothing of it starts. What can keep
        // them not being read is never a yes.
        if s.egress_for(r.trusted) == crate::settings::EgressRule::Roll {
            let can = self.apps.can(&r.project_id).await.map_err(|e| anyhow::anyhow!("reading what this server's runtime can keep: {e:#}"))?;
            if let Some(why) = s.unkept_at_start(r.trusted, &can) {
                return self.refuse_unkept(r, &why).await;
            }
            if !can.closed_products {
                let project = self.workspace.get(roll_workspace::Scope::All, &r.project_id)?;
                let kinds: Vec<Kind> = data_wanted(&project, &s, r.trusted).into_iter().map(|(k, _, _)| k).collect();
                if let Some(why) = s.unkept_products(r.trusted, &can, &kinds) {
                    return self.refuse_unkept(r, &why).await;
                }
            }
        }
        if self.store.runtime_fact::<String>(&r.id, UNKEPT)?.is_some() {
            self.store.set_runtime_fact::<String>(&r.id, UNKEPT, None)?;
        }
        if r.state == State::AwaitingApproval {
            self.store.update(&r.id, |row| row.state = State::Creating)?;
            self.store.log(&r.id, "approved: starting")?;
        }
        // A head that may run: where the project's `teardown` runs when the preview goes.
        if self.store.ran_head(&r.id)?.as_deref() != Some(r.build()) {
            self.store.set_ran_head(&r.id, Some(r.build()))?;
        }
        // How this head comes up: started now (once), each step marked as it first finishes.
        self.store.mark_step(&r.id, &r.head, "start")?;
        let project = self.workspace.get(roll_workspace::Scope::All, &r.project_id)?;
        let name = branch_name(&r.id);

        // 1. Data: a branch of every data resource of the project the rules don't skip.
        let wanted = data_wanted(&project, &s, r.trusted);
        // A resource whose rule changed (branch ↔ schema) is branched again in its new mode: a
        // project that moves to structure-only stops keeping full copies at once.
        let changed: Vec<ResourceRow> = self
            .store
            .resources(&r.id)?
            .into_iter()
            .filter(|x| wanted.iter().any(|(k, p, m)| *k == x.kind && *p == x.parent && *m != x.mode))
            .collect();
        for res in changed {
            // Its restore points were the other mode's copies: they go with it.
            self.drop_points(&r.id, |d| d.kind == res.kind && d.parent == res.parent).await?;
            self.delete_branch(&r.id, &res, &name).await?;
            self.store.drop_resource(&r.id, res.kind, &res.parent)?;
            self.store.log(&r.id, &format!("{}:{} moves to {} mode: branched again", res.kind.as_str(), res.parent, res.mode.as_str()))?;
        }
        // A search branch whose link was made with the branch's own login (before a preview got
        // only a data credential): made again, so that login stops working wherever it went.
        for res in self.store.resources(&r.id)? {
            if res.kind == Kind::Search && res.kept.as_deref().is_some_and(crate::names::search_link_holds_branch_login) {
                self.delete_branch(&r.id, &res, &name).await?;
                self.store.drop_resource(&r.id, res.kind, &res.parent)?;
                self.store.log(&r.id, &format!("search:{}: its link held the branch's own login: branched again, with a data-only credential", res.parent))?;
            }
        }
        for gone in self.store.want_resources(&r.id, &wanted)? {
            self.drop_points(&r.id, |d| d.kind == gone.kind && d.parent == gone.parent).await?;
            self.delete_branch(&r.id, &gone, &name).await?;
            self.store.drop_resource(&r.id, gone.kind, &gone.parent)?;
        }
        let now = self.store.now_ms()?;
        let reset_due = s.reset_every_hours > 0 && r.last_reset_at.unwrap_or(r.created_at) + s.reset_every_hours as i64 * 3_600_000 <= now;
        let asked: Vec<String> = r.reset_requested.clone().unwrap_or_default();
        let mut reset_any = false;
        let mut problems: Vec<String> = Vec::new();
        let reset_of = |x: &ResourceRow| x.r#ref.is_some() && (reset_due || asked.iter().any(|a| a == "*" || *a == format!("{}:{}", x.kind.as_str(), x.parent)));
        // A masked Postgres resource (or a subset: `rules_digest`) is reset, or masked with changed
        // rules, by branching it again
        // (a new endpoint, masked before any service is pointed at it), never rewritten in place:
        // anything still connected would read the unmasked rows until the mask commits, and the
        // preview's code may have left triggers or functions in it that a superuser's rewrite runs.
        // So is one a put-back left `Resetting` (a restore point that didn't finish going back):
        // its data is the preview's own, from now or a push before, and masking it again in place
        // would be that rewrite.
        let mut remask = false;
        // Under `seed.base`, a reset Postgres branch is branched again too, so it comes from its
        // seeded base rather than being seeded again (`seeds.rs`).
        let seeded_base = s.seed.as_ref().is_some_and(|x| x.base);
        for res in self.store.resources(&r.id)? {
            let masked = s.masks(res.kind, &res.parent, res.mode);
            let rules_moved = res.r#ref.is_some() && res.state == ResourceState::Ready && self.store.mask_digest(&r.id, res.kind, &res.parent)?.unwrap_or_default() != mask_digest(&s, &res);
            if rules_moved {
                // Restore points masked by the old rules go: never put back less masked than the
                // rules say.
                self.drop_points(&r.id, |d| d.kind == res.kind && d.parent == res.parent).await?;
            }
            let put_back_cut = res.r#ref.is_some() && res.state == ResourceState::Resetting;
            if res.kind == Kind::Postgres && ((masked && (reset_of(&res) || put_back_cut)) || (seeded_base && reset_of(&res)) || rules_moved) {
                // Earlier pushes' copies were masked by the old rules: they go too, never served
                // with less masked than the rules say.
                self.drop_pinned_data(&r.id, |d| d.kind == res.kind && d.parent == res.parent).await?;
                self.delete_branch(&r.id, &res, &name).await?;
                self.store.drop_resource(&r.id, res.kind, &res.parent)?;
                let what = if res.mode == Mode::Subset { "a subset" } else if masked || rules_moved { "masked" } else { "seeded from a base" };
                self.store.log(&r.id, &format!("postgres:{} is {what}: branched again", res.parent))?;
                reset_any = true;
                remask = true;
            } else if rules_moved {
                // Earlier pushes' copies carry the old policy: they go.
                self.drop_pinned_data(&r.id, |d| d.kind == res.kind && d.parent == res.parent).await?;
                // A read policy (NoSQL): changed in place, nothing serving meanwhile.
                self.store.set_resource(&r.id, res.kind, &res.parent, |x| x.state = ResourceState::Pending)?;
                self.store.log(&r.id, &format!("{}:{}: the masking rules changed: masking again", res.kind.as_str(), res.parent))?;
                remask = true;
            }
        }
        self.store.want_resources(&r.id, &wanted)?;
        // A restore point to put back (`point:<id>`, asked through `…/restore-points/{p}/restore`):
        // its branches, by resource. One deleted meanwhile puts nothing back.
        let points = match asked.iter().find_map(|a| a.strip_prefix("point:")) {
            Some(p) => {
                let data = self.store.point_data(&r.id, Some(p))?;
                if data.is_empty() {
                    self.store.log(&r.id, &format!("restore point {p} is gone: nothing put back"))?;
                }
                data
            }
            None => Vec::new(),
        };
        // Under `seed.base`, data that's all fresh comes from its seeded base, or this converge
        // makes that, or waits for the converge making it (`seeds.rs`).
        let mut plan = self.seed_plan(r, &s, !points.is_empty()).await?;
        if matches!(plan, super::seeds::SeedPlan::Wait) {
            return Ok(());
        }
        // Nothing serves data while it's replaced (and until its seed and masks have run again).
        let resetting = remask || !points.is_empty() || self.store.resources(&r.id)?.iter().any(reset_of);
        if resetting {
            for svc in self.store.services(&r.id)? {
                self.apps.sleep(&r.id, &svc.name).await;
                self.store.set_service(&r.id, &svc.name, ServiceState::Sleeping, None, None)?;
            }
        }
        // Every resource at once (a Postgres branch doesn't wait for the bucket's): each records its
        // own progress as it goes, and the first error is the converge's once all are done.
        // A resource being put back to a restore point is only that (no reset, no seed).
        let seeded_refs = match &plan {
            super::seeds::SeedPlan::From { refs, .. } => refs.clone(),
            _ => BTreeMap::new(),
        };
        let results = futures::future::join_all(self.store.resources(&r.id)?.into_iter().map(|res| {
            let point = points.iter().find(|d| d.kind == res.kind && d.parent == res.parent).filter(|_| res.r#ref.is_some());
            let seeded = seeded_refs.get(&format!("{}:{}", res.kind.as_str(), res.parent)).map(String::as_str);
            let (s, name, asked) = (&s, &name, &asked);
            async move {
                match point {
                    Some(p) => self.put_back(r, name, res, p).await.map(|said| (false, said)),
                    None => self.converge_resource(r, s, name, res, reset_due, asked, seeded).await,
                }
            }
        }))
        .await;
        let mut first_error = None;
        for result in results {
            match result {
                Ok((reset, problem)) => {
                    reset_any |= reset;
                    problems.extend(problem);
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        if let Some(e) = first_error {
            // Half of it from a seeded base (or branched for making one) goes, so the next
            // converge starts fresh rather than seeding over it.
            if !matches!(plan, super::seeds::SeedPlan::Own) {
                self.drop_fresh_data(r, &name).await;
            }
            return Err(e);
        }
        if let super::seeds::SeedPlan::From { name: base, .. } = &plan {
            // Seeded already: its seed doesn't run (its release does, on this fresh data).
            self.store.set_seed_needed(&r.id, false)?;
            self.store.log(&r.id, &format!("its data comes from the seeded base {base}: the seed didn't run again"))?;
            self.drop_old_seed_bases(Some(&r.project_id)).await;
        }
        self.store.mark_step(&r.id, &r.head, "data")?;
        // The data as the head the services ran left it, kept for that head's earlier push,
        // before this head's seed or release changes it: a step of its own when it takes any.
        if self.snapshot_for_earlier(r).await? {
            self.store.mark_step(&r.id, &r.head, "copies")?;
        }
        // The whole preview's data reset (asked for all of it, or the project's schedule): what
        // the backend holds for a service besides its branches goes too (roll apps' template
        // previews), before this head's seed, and its own first-deploy seed runs again after the
        // redeploy (docs/previews.md, "Seeds").
        if reset_due || asked.iter().any(|a| a == "*") {
            for svc in self.store.services(&r.id)? {
                match self.apps.reset_data(&r.id, &svc.name).await {
                    Ok(Some(emptied)) if !emptied.is_empty() => self.store.log(&r.id, &format!("{}: its own databases emptied too ({}), and its first-deploy seed runs again after the deploy", svc.name, emptied.join(", ")))?,
                    Ok(_) => {}
                    Err(e) => self.store.log(&r.id, &format!("{}: its own databases weren't emptied: {e:#}", svc.name))?,
                }
            }
        }
        if reset_any || reset_due || !asked.is_empty() {
            self.store.update(&r.id, |row| {
                // Only what this converge did: a reset asked for meanwhile stays asked.
                if row.reset_requested == r.reset_requested {
                    row.reset_requested = None;
                }
                if reset_any || reset_due {
                    row.last_reset_at = Some(now);
                }
            })?;
        }

        // 2. What the branches use (every `usage_every`), and the size cap.
        let usage_due = self.usage_read.lock().get(&r.id).is_none_or(|t| *t + self.cfg.usage_every.as_millis() as i64 <= now);
        if usage_due {
            self.read_usage(r, now).await?;
        }
        if let Some(bytes) = self.over_cap(&r.id, s.max_bytes)? {
            // Down, and kept down where a visit would wake it by itself (roll apps).
            self.store.set_runtime_fact(&r.id, "held_down", Some(&true))?;
            for svc in self.store.services(&r.id)? {
                self.apps.sleep(&r.id, &svc.name).await;
                if let Err(e) = self.apps.hold_down(&r.id, &svc.name, true).await {
                    warn!(preview = %r.id, service = %svc.name, error = %e, "previews: keeping a capped preview's service down (tried again next pass)");
                    self.store.update(&r.id, |row| row.next_at = 0)?;
                }
            }
            let msg = format!("its branches hold {bytes} bytes, over the project's max_bytes ({}): reset it to start again", s.max_bytes);
            let row = self.store.update(&r.id, |row| {
                row.state = State::Sleeping;
                row.error = Some(msg.clone());
                row.next_at = if row.generation == r.generation { SETTLED } else { 0 };
            })?;
            self.report(row).await;
            return Ok(());
        }
        // 2b. The month's budget, spent under `budget_action: "sleep"`: it goes to sleep, once a
        // hold, and the project's optional runs wait (`budget.rs`).
        let budget_spent = self.budget_converge(r).await?;
        // Under its cap again (a reset, a raised cap) and not asleep for the budget: what was
        // kept down may wake.
        if self.store.runtime_fact::<bool>(&r.id, "held_down")?.is_some() && !self.budget_asleep(&r.id)? {
            for svc in self.store.services(&r.id)? {
                self.apps.hold_down(&r.id, &svc.name, false).await.map_err(|e| anyhow::anyhow!("letting {} wake again: {e:#}", svc.name))?;
            }
            self.store.set_runtime_fact::<bool>(&r.id, "held_down", None)?;
        }

        // 3. The secrets environment: its base, the project's overrides, the branches' URLs.
        if is_production(&s.secrets.base) && (!s.secrets.allow_production || !r.trusted) {
            // Nothing keeps running with what it may no longer have.
            for svc in self.store.services(&r.id)? {
                self.apps.sleep(&r.id, &svc.name).await;
            }
            anyhow::bail!("this preview may not inherit the production environment {:?}", s.secrets.base);
        }
        let mut vars = self.preview_vars(r, &s).await?;
        let branches = self.branch_vars(&r.id).await?;
        // A link of the base to a parent the preview branched, under a name of its own
        // (`STAGING_PGPASS`): set from the branch as the environment's own key, so whoever
        // resolves it (roll apps too, which reads the environment itself) gets the branch's value,
        // never the parent's. Read from the base's list (links, no values): nothing resolved.
        // Unreadable: the converge fails (tried again) rather than let roll apps resolve a
        // renamed link to the parent.
        let links = self.secrets.links(&r.project_id, &s.secrets.base).await.map_err(|e| anyhow::anyhow!("secrets: reading the base's links: {e:#}"))?;
        for (key, kind, parent, field) in links {
            if vars.iter().any(|(k, _)| *k == key) {
                continue;
            }
            if let Some((_, _, own)) = branches.iter().find(|(k, p, _)| *k == kind && *p == parent) {
                vars.push((key, crate::names::follow(kind, &field, own.clone())));
            }
        }
        // Link access hands the backend the link's token; team access has it let in people
        // signed in to roll instead. The bypass goes with either.
        let access = self.store.access(&r.id)?;
        let access_token = access.as_ref().and_then(|a| a.link_token().map(str::to_string));
        let signed_in = access.as_ref().is_some_and(|a| a.mode == crate::settings::Access::Team);
        // Its maker asked about again, as at every use: a backend that checks the header against
        // its own copy of the hash (roll apps) isn't handed one whose maker may no longer. Where
        // that couldn't be read it's handed on as it was: every pass asks again
        // ([`Engine::tend_bypasses`]), and a no then takes it from there too.
        let recheck = crate::runtime::RuntimeConfig::default().visitor_recheck;
        let bypass = match access.filter(|a| a.bypass.is_some() && (access_token.is_some() || signed_in)) {
            Some(a) if crate::visit::bypass_visit(&self.store, Some(self), &r.project_id, a.bypass_maker.as_deref(), a.bypass_checked, recheck).await.unwrap_or(true) => a.bypass,
            _ => None,
        };
        // CI's issuers (`bypass_issuers`), for a backend whose own gate serves the service (roll
        // apps): each resolved for this preview as the runtime's gate resolves it (its subject, and
        // under GitHub's default the repo's and owner's ids as exact claims, which a rename never
        // hands on), never a fork's. A rule that opens nothing here isn't sent.
        let bypass_issuers: Vec<crate::settings::BypassIssuer> = if (access_token.is_some() || signed_in) && r.trusted && !s.bypass_issuers.is_empty() {
            let github = if s.bypass_issuers.iter().any(|b| b.subject.is_none()) { self.github_repo(&r.repo).await } else { None };
            s.bypass_issuers.iter().filter_map(|b| b.resolved(github.as_ref())).collect()
        } else {
            Vec::new()
        };
        // The key its services call each other with (`x-roll-preview-key`), for a backend whose own
        // gate serves them (roll apps): its hash, the same key the runtime's services get, so one
        // on each backend reach each other. None for a fork's under `egress_forks: "roll"`.
        let key_sha256 = self.store.service_key(&r.id)?.map(|k| crate::store::bypass_hash(&k));
        // Its webhook URLs, for a backend whose own gate serves the service (roll apps).
        let webhooks = if access_token.is_some() || signed_in { self.store.webhook_hashes(&r.id)? } else { Vec::new() };
        // Every converge (at least every few minutes, for usage) pushes its expiry out: only a
        // preview nobody converges any more lets it lapse.
        let trusted = self.secrets_trusted(r, &s).await?;
        let expires_at = self.store.now_ms()? + SECRETS_ENV_MARGIN_MS;
        // What it branched: roll secrets resolves nothing of those parents' (`followed`). An
        // outside provider's branch isn't a resource roll secrets links to: not named.
        let branched: Vec<(Kind, String)> = self.store.resources(&r.id)?.into_iter().filter(|x| x.kind != Kind::Neon).map(|x| (x.kind, x.parent)).collect();
        // The project's rules' references (checked when saved), where nothing overrode them, go to
        // roll secrets as references; everything else, whatever it looks like, as plain text.
        let own = self.store.vars(&r.id)?;
        let rule_refs: Vec<(String, String)> = project_env(&s, r.branch.as_deref()).into_iter().filter(|(k, v)| crate::settings::is_reference(v) && !own.contains_key(k)).collect();
        // A preview's own variable may be one too, its setter's (`set_vars_as`).
        let own_refs: Vec<(String, String)> = own.iter().filter(|(_, v)| crate::settings::is_reference(v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let refs: Vec<(String, String)> = vars.iter().filter(|kv| rule_refs.contains(kv) || own_refs.contains(kv)).cloned().collect();
        vars.retain(|kv| !refs.contains(kv));
        let refs = self.refs_still_chosen(r, &s, trusted, refs, &own_refs).await?;
        self.secrets.ensure(&r.project_id, &env_name(&r.id), &s.secrets.base, &vars, &refs, trusted, expires_at, &branched).await.map_err(|e| anyhow::anyhow!("secrets: {e:#}"))?;
        // Its logs' masks follow what it's given now: these values at once (roll apps' instances
        // get them without a start here), roll secrets' read again at the next logs read.
        let own: Vec<(String, String)> = project_env(&s, r.branch.as_deref()).into_iter().chain(self.store.vars(&r.id)?).collect();
        self.add_masks(&r.id, super::masks::secret_values(&[], &[], &own, &vars));
        self.stale_masks(&r.id);

        // 3b. The project's seed, once on fresh data, before anything serves it.
        if let Some(seed) = &s.seed
            && self.store.seed_needed(&r.id)?
        {
            if let super::seeds::SeedPlan::Make { claim, revision, branches } = &mut plan {
                // The seed runs once, on the seeded base; this preview's own branches were made
                // only for its environment and go, and its next converge branches from the base.
                let made = self.make_seed_base(r, &s, &vars, seed, claim, revision, branches).await;
                self.drop_fresh_data(r, &name).await;
                made?;
                self.store.update(&r.id, |row| row.next_at = 0)?;
                self.kick();
                return Ok(());
            }
            self.run_job(r, &s, &vars, "seed", seed).await?;
            self.store.set_seed_needed(&r.id, false)?;
            self.store.log(&r.id, "seeded")?;
        }
        // 3c. The release (migrations) at each new head, on this data, before services deploy.
        if let Some(release) = &s.release
            && self.store.released(&r.id)?.as_deref() != Some(r.build())
        {
            let started = std::time::Instant::now();
            // The locks it holds, sampled while it runs: what it would hold on production.
            let watched: Vec<(Arc<dyn Brancher>, String, String)> = self
                .store
                .resources(&r.id)?
                .into_iter()
                .filter(|x| x.kind == Kind::Postgres)
                .filter_map(|x| Some((self.brancher(x.kind).ok()?.clone(), x.parent.clone(), x.r#ref.clone()?)))
                .collect();
            let several = watched.len() > 1;
            let job = self.run_job(r, &s, &vars, "release", release);
            tokio::pin!(job);
            let mut seen: BTreeMap<String, (u8, String, std::time::Instant, std::time::Instant)> = BTreeMap::new();
            let ran = loop {
                for (b, parent, branch) in &watched {
                    let Ok(Ok(held)) = tokio::time::timeout(std::time::Duration::from_secs(2), b.locks(parent, branch)).await else { continue };
                    let now = std::time::Instant::now();
                    for (table, mode) in held {
                        let rank = lock_rank(&mode);
                        if rank < lock_rank("ShareLock") {
                            continue;
                        }
                        let key = if several { format!("{table} (postgres:{parent})") } else { table };
                        let e = seen.entry(key).or_insert((rank, mode.clone(), now, now));
                        if rank > e.0 {
                            (e.0, e.1) = (rank, mode);
                        }
                        e.3 = now;
                    }
                }
                tokio::select! {
                    ran = &mut job => break ran,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
                }
            };
            ran?;
            let mut locks: Vec<crate::ReleaseLock> = seen.into_iter().map(|(table, (_, mode, first, last))| crate::ReleaseLock { table, mode, ms: (last - first).as_millis() as i64 + 500 }).collect();
            locks.sort_by(|a, b| lock_rank(&b.mode).cmp(&lock_rank(&a.mode)).then(b.ms.cmp(&a.ms)));
            locks.truncate(10);
            self.store.set_runtime_fact(&r.id, "release_locks", Some(&crate::ReleaseLocksAt { head: r.build().to_string(), locks }))?;
            let ms = started.elapsed().as_millis() as i64;
            self.store.set_released(&r.id, r.build(), ms)?;
            self.store.log(&r.id, &format!("released in {:.1} s", ms as f64 / 1000.0))?;
        }
        // 3c'. A rehearsal asked for at this head: the release again on the parents as they are
        // now. Asked by roll at every head where the project checks its releases, else when the
        // change is queued to land, where the project wants that.
        let every_head = s.release_checks != crate::settings::ReleaseChecksRule::Off;
        if (s.rehearse_when_queued || every_head)
            && s.release.is_some()
            && let Some(change) = r.change_id.as_deref()
            && self.store.runtime_fact::<crate::Rehearsal>(&r.id, "rehearsal")?.is_none_or(|x| x.head != r.build())
            && (every_head || self.source.change(change).await.ok().flatten().is_some_and(|c| c.queued))
            && self.store.resources(&r.id)?.iter().any(|x| x.kind == Kind::Postgres && x.r#ref.is_some())
        {
            let asked = crate::Rehearsal { head: r.build().to_string(), by: "roll".into(), at: self.store.now_ms()?, ok: None, ms: None, error: None };
            self.store.set_runtime_fact(&r.id, "rehearsal", Some(&asked))?;
            self.store.log(&r.id, if every_head { "rehearsing its release on today's data at this head (the project checks its releases)" } else { "the change is queued to land: rehearsing its release on today's data" })?;
        }
        if let Some(release) = &s.release
            && let Some(asked) = self.store.runtime_fact::<crate::Rehearsal>(&r.id, "rehearsal")?.filter(|x| x.ok.is_none() && x.head == r.build())
        {
            self.rehearse_release(r, &s, &vars, release, asked).await?;
        }
        // 3d. What that did to the schema, once per head (best effort: a reviewer's aid). Only
        // after a seed or release could have changed it: reading the parent's starts its compute.
        if s.seed.is_none() && s.release.is_none() {
            self.store.clear_schema_changes(&r.id)?;
        } else if self.store.schema_head(&r.id)?.as_deref() != Some(r.build()) {
            self.read_schema(r).await;
        }
        self.store.mark_step(&r.id, &r.head, "setup")?;

        // 4. Services: the change's repo at its head, every other repo at the head of the change
        // it was paired with (`@roll preview with …`), else its branch of the same name, else its
        // default head.
        // From roll apps' catalog when the project has services there, else the repos'
        // `roll.toml`.
        // Only repos the project stands for (`Workspace::trusts`): they run with its secrets.
        let repos: Vec<String> = project.resources.iter().filter(|x| x.kind == roll_workspace::Kind::Repo && self.workspace.trusts(&project, x.kind, &x.r#ref)).map(|x| x.r#ref.clone()).collect();
        // (spec, repo, revision, whether roll apps runs it)
        let mut wanted: Vec<(ServiceSpec, String, String, bool)> = Vec::new();
        let head_of = |repo: String| async move {
            if repo == r.repo {
                Ok::<_, anyhow::Error>(Some(r.build().to_string()))
            } else if repo.starts_with("git:") {
                // Another Git URL service of the project: its own (production's) build.
                Ok(Some(String::new()))
            } else {
                // Another repo of the project: the change it was paired with, else its usual head.
                self.other_head(r, &repo, None).await
            }
        };
        match self.apps.catalog(&r.project_id).await.map_err(|e| anyhow::anyhow!("reading the project's services: {e:#}"))? {
            Some(catalog) if !catalog.is_empty() => {
                for c in catalog {
                    let rev = match &c.repo {
                        Some(repo) => match head_of(repo.clone()).await? {
                            Some(rev) => rev,
                            None => continue,
                        },
                        None => String::new(),
                    };
                    let spec = ServiceSpec { name: c.name.clone(), dir: None, image: String::new(), dockerfile: None, build: None, build_in_tree: false, build_for_project: false, run: String::new(), port: 0, worker: false, memory_mb: c.memory_mb, cpus: 0.0, env: Vec::new(), health: None, skew_protection: false, states: Vec::new(), pages: Vec::new(), hide: Vec::new(), watch: Vec::new() };
                    wanted.push((spec, c.repo.unwrap_or_default(), rev, true));
                }
            }
            _ => {
                for repo in &repos {
                    let Some(rev) = head_of(repo.clone()).await? else { continue };
                    for spec in self.source.services(repo, &rev).await.map_err(|e| anyhow::anyhow!("reading {repo}'s services: {e:#}"))? {
                        // A push that touched none of what it watches keeps the build it runs.
                        let rev = match self.kept_build(r, repo, &rev, &spec).await? {
                            Some(kept) => kept,
                            None => rev.clone(),
                        };
                        wanted.push((spec, repo.clone(), rev, false));
                    }
                }
                self.say_no_services(r, wanted.is_empty()).await?;
            }
        }
        let mut keep: Vec<String> = Vec::new();
        let mut still_deploying = false;
        let mut checks: Vec<(String, String, String)> = Vec::new();
        let mut deployed: Vec<String> = Vec::new();
        // Rebuilds a deploy hook asked for: each one is a deploy of every service, built afresh.
        let rebuilds = self.store.rebuilds(&r.id)?;
        let rebuilt = if rebuilds > 0 { format!("#r{rebuilds}") } else { String::new() };

        // (what's sent, its fingerprint, the revision, whether it's the change's own repo)
        let mut to_deploy: Vec<(Target, String, String, bool)> = Vec::new();

        // The project's own preview domain, when it has one (`Store::set_project_domain`).
        let domain = self.store.project_domain(&r.project_id)?;
        // Its interception CA, when its egress goes through the proxy: its services trust that
        // certificate, so a new one (its bound hosts changed) restarts them.
        let ca = match (s.egress_for(r.trusted) == crate::settings::EgressRule::Roll, self.intercepts.get().cloned()) {
            (true, Some(i)) => {
                let id = r.id.clone();
                tokio::task::spawn_blocking(move || i.of(&id)).await?.map_err(|e| anyhow::anyhow!("its interception: {e:#}"))?.map(|x| x.id)
            }
            _ => None,
        };
        // Who a closed preview's keys bound to hosts are used as on roll apps (it resolves them).
        let maker = if s.egress_for(r.trusted) == crate::settings::EgressRule::Roll { self.store.rules_maker(&r.project_id)? } else { None };
        for (spec, repo, rev, on_apps) in wanted {
            keep.push(spec.name.clone());
            if let Some(path) = &spec.health {
                checks.push((spec.name.clone(), rev.clone(), path.clone()));
            }
            // What it costs is what it runs with: a backend's preview size when it has one.
            let memory_mb = if on_apps { self.apps.memory_mb(&r.id, &spec.name).await.unwrap_or(spec.memory_mb) } else { spec.memory_mb };
            // A worker has a row (its state, its running time) and no URL.
            let svc = match spec.worker {
                true => self.store.want_worker(&r.id, &spec.name, &repo, &rev, memory_mb)?,
                false => self.store.want_service(&r.id, &spec.name, &repo, &rev, memory_mb, &|h| self.cfg.url_in(domain.as_ref(), h))?,
            };
            // A redeploy when the revision moved, or what it's deployed with did (its variables:
            // a reset's new URLs, changed overrides; on roll apps its access): the runtime
            // restarts it on its next request, roll apps redeploys it.
            // Access and the bypass only matter to a backend that checks access itself (roll
            // apps): the runtime's gate reads them on each request, so turning a project public or
            // private, or a rotation, restarts nothing there (nor cuts a screenshot short).
            // The feedback button: the runtime's proxy adds it per request; roll apps at deploy.
            let feedback = s.feedback && access_token.is_some();
            // Egress too: a service moves onto (or off) the preview's own network by restarting.
            let hooks: Vec<(String, String)> = webhooks.iter().filter(|(svc, _, _)| *svc == spec.name).map(|(_, p, h)| (p.clone(), h.clone())).collect();
            let fingerprint = config_fingerprint(&vars, (access_token.is_some() || signed_in) && on_apps, bypass.as_deref().filter(|_| on_apps), trusted, feedback && on_apps)
                // A webhook URL made or revoked: roll apps' gate is told again.
                + &if on_apps && !hooks.is_empty() { format!("w{}", hooks.iter().map(|(p, h)| format!("{p}={}", &h[..h.len().min(12)])).collect::<Vec<_>>().join(",")) } else { String::new() }
                + if signed_in && on_apps { "s" } else { "" }
                // CI's issuers changed: roll apps' gate is told again.
                + &if on_apps && !bypass_issuers.is_empty() { format!("b{}", config_fingerprint(&[("\0issuers".into(), serde_json::to_string(&bypass_issuers).unwrap_or_default())], false, None, false, false)) } else { String::new() }
                + &if s.egress_for(r.trusted) == crate::settings::EgressRule::Roll { format!("e{}", s.egress_hosts.join(",")) } else { String::new() }
                // Traces: a runtime service takes the OpenTelemetry variables when it starts;
                // roll apps' environment turns its own on and redeploys.
                + if s.traces { "o" } else { "" }
                + &ca.as_deref().filter(|_| !on_apps).map(|id| format!("i{id}")).unwrap_or_default()
                + &maker.as_deref().filter(|_| on_apps).map(|m| format!("m{m}")).unwrap_or_default()
                // Crons on their schedule or not: roll apps' environment is told again.
                + if s.crons && on_apps { "k" } else { "" }
                // Whether the code is a fork's: roll apps keeps it on the environment (what its
                // instances may ask roll's issuer for, a template's data), so a change that lost
                // its trust is deployed again saying so, whatever the project allows production.
                + if on_apps && !r.trusted { "u" } else { "" }
                + &rebuilt;
            let was = self.store.service_config(&r.id, &spec.name)?;
            let config_moved = was.as_deref() != Some(fingerprint.as_str());
            // Moved only by a rebuild (or with one): the same head built again, nothing cached.
            let fresh = rebuilds > 0 && was.as_deref().and_then(|w| w.rsplit_once("#r")).is_none_or(|(_, n)| n != rebuilds.to_string());
            // The head it ran stays reachable at a URL of its own (Vercel's per-push URLs): the
            // change's own services on the runtime, a trusted change's. Never a worker's: an
            // earlier push is a URL to visit, and it has none.
            if !on_apps
                && !spec.worker
                && repo == r.repo
                && r.trusted
                && let Some(old) = svc.deployed.as_deref().filter(|d| *d != rev && !d.is_empty())
            {
                let gone = self.store.pin(&r.id, &spec.name, old, &|h| self.cfg.url_in(domain.as_ref(), h))?;
                for gone in &gone {
                    self.apps.remove(&r.id, gone).await.map_err(|e| anyhow::anyhow!("removing {gone}: {e:#}"))?;
                }
                if !gone.is_empty() {
                    let still: std::collections::BTreeSet<String> = self.store.pinned(&r.id)?.into_iter().map(|p| p.revision).collect();
                    self.drop_pinned_data_or_say(&r.id, |d| !still.contains(&d.revision)).await?;
                }
            }
            // On roll apps, the head it ran stays reachable at that build's own URL (roll apps
            // keeps its last builds, each at a deployment URL): asked before the new head deploys,
            // and kept only while the running build is that head's commit (a later pass may find
            // the new one live already). roll apps prunes its own builds: nothing to remove.
            if on_apps
                && repo == r.repo
                && r.trusted
                && let Some(old) = svc.deployed.as_deref().filter(|d| *d != rev && !d.is_empty())
                && !self.store.pinned(&r.id)?.iter().any(|p| p.service == spec.name && p.revision == old)
            {
                let ran = if repo.starts_with("git:") { Some(old.to_string()) } else { self.source.git_commit(&repo, old).await.ok().flatten() };
                let live = self.apps.live_build(&r.id, &spec.name).await.filter(|l| ran.as_deref() == Some(l.revision.as_str()));
                if live.is_none() {
                    // Not kept (no URL of its own, or the new head is live already): its copies
                    // of the data go, nothing would use them.
                    let old = old.to_string();
                    self.drop_pinned_data_or_say(&r.id, |d| d.revision == old).await?;
                }
                if let Some(live) = live {
                    // On its own copy of the data where one was kept: the same build again,
                    // taking no traffic, pointed at the copy (roll apps' rollback with variables).
                    // Else, or if that fails, the build itself, on the preview's data (its copies
                    // then go: nothing uses them).
                    let has_copy = self.store.pinned_data(&r.id)?.iter().any(|d| d.revision == old);
                    let own = if has_copy {
                        let plain = self.resource_env_at(&r.id, Some(old)).await?;
                        let branches = self.branch_vars_at(&r.id, Some(old)).await?;
                        match self.apps.view_build(&r.id, &spec.name, &live.id, &plain, &branches).await {
                            Ok(url) => url,
                            Err(e) => {
                                self.store.log(&r.id, &format!("{}'s earlier push at {} shares the preview's data: its own copy couldn't be put behind it: {e:#}", spec.name, short(old)))?;
                                None
                            }
                        }
                    } else {
                        None
                    };
                    if own.is_none() && has_copy {
                        let old = old.to_string();
                        self.drop_pinned_data_or_say(&r.id, |d| d.revision == old).await?;
                    }
                    self.store.pin_build(&r.id, &spec.name, old, own.as_deref().unwrap_or(&live.url))?;
                }
            }
            // A deploy the backend is still on is asked about again (until it's live or fails).
            let in_flight = self.deploying_since.lock().contains_key(&(r.id.clone(), spec.name.clone()));
            if svc.deployed.as_deref() != Some(&rev) || reset_any || config_moved || in_flight {
                // A Git URL service's revision is its git commit already.
                let git = if repo.is_empty() || rev.is_empty() {
                    None
                } else if repo.starts_with("git:") {
                    Some(rev.clone())
                } else {
                    self.source.git_commit(&repo, &rev).await?
                };
                let t = Target {
                    project: r.project_id.clone(),
                    preview: r.id.clone(),
                    service: spec.name.clone(),
                    host: svc.host.clone(),
                    repo: repo.clone(),
                    revision: rev.clone(),
                    git,
                    spec: spec.clone(),
                    sleep_after: Duration::from_secs(s.sleep_after_s as u64),
                    environment: env_name(&r.id),
                    vars: vars.clone(),
                    branches: branches.clone(),
                    access_token: access_token.clone(),
                    signed_in,
                    bypass_sha256: bypass.clone(),
                    bypass_issuers: if on_apps { bypass_issuers.clone() } else { Vec::new() },
                    key_sha256: key_sha256.clone(),
                    untrusted: !r.trusted,
                    webhooks: if on_apps { hooks.clone() } else { Vec::new() },
                    feedback,
                    egress: s.egress_for(r.trusted),
                    egress_hosts: s.egress_hosts.clone(),
                    crons: s.crons,
                    maker: maker.clone(),
                    rebuild: fresh.then_some(rebuilds),
                    traces: s.traces,
                };
                self.store.set_service(&r.id, &spec.name, ServiceState::Deploying, None, None)?;
                to_deploy.push((t, fingerprint, rev.clone(), repo == r.repo));
            }
        }
        // Every deploy at once (on roll apps each waits for its rollout), their outcomes in order.
        let mut failed: Option<String> = None;
        let outcomes = futures::future::join_all(to_deploy.iter().map(|(t, ..)| self.apps.deploy(t))).await;
        for ((t, fingerprint, rev, own), outcome) in to_deploy.into_iter().zip(outcomes) {
            let spec = &t.spec;
            match outcome {
                Ok(url) => {
                    self.deploying_since.lock().remove(&(r.id.clone(), spec.name.clone()));
                    if let Some(url) = url {
                        self.store.set_service_url(&r.id, &spec.name, &url)?;
                    }
                    let state = self.apps.status(&r.id, &spec.name).unwrap_or(ServiceState::Sleeping);
                    self.store.set_service(&r.id, &spec.name, state, Some(&rev), None)?;
                    self.store.set_service_config(&r.id, &spec.name, &fingerprint)?;
                    self.store.set_service_skew(&r.id, &spec.name, spec.skew_protection)?;
                    // A new deploy is checked again, even at the same revision.
                    self.store.set_healthy(&r.id, &spec.name, "")?;
                    self.store.log(&r.id, &format!("deployed {} at {}", spec.name, short(&rev)))?;
                    if own {
                        deployed.push(spec.name.clone());
                    }
                }
                // Accepted, not live yet: no slot waits on a build; come back and ask again.
                Err(e) if e.downcast_ref::<crate::ports::StillDeploying>().is_some() => {
                    let now = self.store.now_ms()?;
                    let since = *self.deploying_since.lock().entry((r.id.clone(), spec.name.clone())).or_insert(now);
                    if now - since > DEPLOY_WAIT_MS {
                        self.deploying_since.lock().remove(&(r.id.clone(), spec.name.clone()));
                        let msg = format!("{e:#}, for over {} minutes", DEPLOY_WAIT_MS / 60_000);
                        self.store.set_service(&r.id, &spec.name, ServiceState::Failed, None, Some(&msg))?;
                        failed.get_or_insert(format!("deploying {}: {msg}", spec.name));
                        continue;
                    }
                    self.store.set_service(&r.id, &spec.name, ServiceState::Deploying, None, None)?;
                    // The backend has what this deploy sent (its variables): a change made
                    // meanwhile, even one back to how it was before, is sent again.
                    self.store.set_service_config(&r.id, &spec.name, &fingerprint)?;
                    still_deploying = true;
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    self.store.set_service(&r.id, &spec.name, ServiceState::Failed, None, Some(&msg))?;
                    failed.get_or_insert(format!("deploying {}: {msg}", spec.name));
                }
            }
        }
        // Every outcome is kept first: a failed deploy doesn't lose the others' (which would be
        // deployed again for nothing).
        if let Some(e) = failed {
            anyhow::bail!(e);
        }
        if still_deploying {
            let again = self.store.now_ms()? + DEPLOY_POLL_MS;
            self.store.update(&r.id, |row| row.next_at = if row.generation == r.generation { again } else { 0 })?;
            return Ok(());
        }
        self.store.mark_step(&r.id, &r.head, "deploy")?;
        for svc in self.store.services(&r.id)? {
            if !keep.contains(&svc.name) {
                self.apps.remove(&r.id, &svc.name).await.map_err(|e| anyhow::anyhow!("removing {}: {e:#}", svc.name))?;
                self.store.drop_service(&r.id, &svc.name)?;
                self.store.log(&r.id, &format!("removed service {}", svc.name))?;
            }
        }
        // 4a. Where its pages are served from, for the branches that answer browsers themselves
        // (roll search: a page that searches from the browser). Best effort: a branch that
        // couldn't be told is a problem on the preview, the pass goes on.
        let pinned = self.store.pinned(&r.id)?;
        let urls: Vec<String> = self.store.web_services(&r.id)?.into_iter().map(|s| s.url).chain(pinned.iter().map(|p| p.url.clone())).collect();
        for res in self.store.resources(&r.id)? {
            let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { continue };
            if let Err(e) = b.serve(&res.parent, branch, res.kept.as_deref(), &urls).await {
                problems.push(format!("the preview's pages can't reach the {} branch from the browser: {}", res.kind.as_str(), self.masked_error(&r.id, &e).await));
            }
        }
        // An earlier push with its own copy of the data: its pages, at its own URLs.
        for d in self.store.pinned_data(&r.id)? {
            let Ok(b) = self.brancher(d.kind) else { continue };
            let own: Vec<String> = pinned.iter().filter(|p| p.revision == d.revision).map(|p| p.url.clone()).collect();
            if let Err(e) = b.serve(&d.parent, &d.r#ref, d.kept.as_deref(), &own).await {
                problems.push(format!("an earlier push's pages can't reach its {} copy from the browser: {}", d.kind.as_str(), self.masked_error(&r.id, &e).await));
            }
        }
        // 4b. Health: a service with a `health` path counts once it answers 2xx/3xx there, asked
        // once per revision (Render's and Railway's checks). Anything else fails the preview, and
        // the retry asks again.
        // Asked all at once (a probe wakes a sleeping service: a cold start each), answered in order.
        let mut asked = Vec::new();
        for (name, rev, path) in checks {
            if self.store.healthy(&r.id, &name)?.as_deref() != Some(rev.as_str()) {
                asked.push((name, rev, path));
            }
        }
        let answers = futures::future::join_all(asked.iter().map(|(name, _, path)| self.apps.probe(&r.id, name, path))).await;
        for ((name, rev, path), answer) in asked.into_iter().zip(answers) {
            let answer = match answer {
                Ok(a) => a,
                // Its start was overtaken (slept, redeployed, pushed): converge again soon.
                Err(e) if e.downcast_ref::<crate::ports::StillDeploying>().is_some() => {
                    let now = self.store.now_ms()?;
                    let key = (r.id.clone(), format!("{name} health"));
                    let since = *self.deploying_since.lock().entry(key.clone()).or_insert(now);
                    if now - since > DEPLOY_WAIT_MS {
                        self.deploying_since.lock().remove(&key);
                        anyhow::bail!("{name} didn't answer {path} for over {} minutes ({e:#})", DEPLOY_WAIT_MS / 60_000);
                    }
                    let again = now + DEPLOY_POLL_MS;
                    self.store.update(&r.id, |row| row.next_at = if row.generation == r.generation { again } else { 0 })?;
                    return Ok(());
                }
                Err(e) => anyhow::bail!("{name} didn't answer {path}: {e:#}"),
            };
            self.deploying_since.lock().remove(&(r.id.clone(), format!("{name} health")));
            match answer {
                Some((status, _)) if (200..400).contains(&status) => {
                    self.store.set_healthy(&r.id, &name, &rev)?;
                    self.store.log(&r.id, &format!("{name} is healthy ({path}: {status})"))?;
                }
                // Its answer is its code's words, and becomes the preview's error (the pull
                // request's comment): masked as its logs are.
                Some((status, said)) => {
                    // Masked whole, then cut: a value the cut splits isn't left half shown.
                    let said: String = code_control::ci::mask(&said, &self.masks(&r.id).await?).chars().take(200).collect();
                    anyhow::bail!("{name} answered {status} on {path}: {said}")
                }
                None => {}
            }
        }

        // 4c. Main's code on a copy of this head's migrated data, once (its live builds, taking
        // no traffic): what the version still serving while the change deploys would answer.
        if problems.is_empty() && self.main_on_change_due(r, &s)? {
            self.main_on_change(r, &s).await?;
        }
        self.store.mark_step(&r.id, &r.head, "checks")?;

        // 4d. The team's snapshots sent since the last converge: compared once for them all (a
        // change's with main's; main's kept by head, then the changes waiting on it compared).
        if self.store.runtime_fact::<bool>(&r.id, "snapshots_due")?.unwrap_or(false) {
            self.store.set_runtime_fact::<bool>(&r.id, "snapshots_due", None)?;
            if r.change_id.is_some() {
                self.compare_with_default_branch(r).await;
                let threshold = self.store.settings(&r.project_id).map_or(0.0, |s| s.checks.visual_threshold);
                let _ = self.store.carry_acceptance(&r.id, threshold);
                self.compare_waiting(r).await;
            } else {
                self.store.keep_base_history(&r.id, r.build())?;
                self.compare_waiting(r).await;
            }
        }
        // 5. Settled.
        let running = crate::awake(&self.store.services(&r.id)?);
        let error = (!problems.is_empty()).then(|| problems.join("; "));
        let was = r.state;
        let row = self.store.update(&r.id, |row| {
            row.state = if running || row.state != State::Sleeping { State::Ready } else { State::Sleeping };
            row.error = error.clone();
            row.attempts = 0;
            row.next_at = if row.generation == r.generation { SETTLED } else { 0 };
        })?;
        if was != row.state || was == State::Creating || was == State::Updating {
            self.store.log(&r.id, row.state.as_str())?;
        }
        let ready = row.state == State::Ready;
        self.converged_at.lock().insert(r.id.clone(), self.store.now_ms()?);
        self.store.mark_step(&r.id, &r.head, "ready")?;
        self.report(row).await;
        // 5b. Warm: the change's own services just deployed are woken after the pass, so the first
        // visit after a push doesn't wait for a cold start.
        if ready && s.warm && r.change_id.is_some() && !r.asleep && !budget_spent {
            self.warm_wanted.lock().extend(deployed.into_iter().map(|svc| (r.id.clone(), svc)));
        }
        // 6. A screenshot of the first service, once per head (best effort; it wakes the service):
        // taken after the pass, never in a converge slot. A default branch's again at its head
        // for the stories the open changes took and it hasn't.
        if ready && s.checks.screenshot && self.shot_due(r).await {
            self.shots_wanted.lock().insert(r.id.clone());
        }
        Ok(())
    }

    /// The project's column masks for a fresh branch, if it has any for this resource.
    /// The rules' references to an environment other than the one the previews follow, each kept
    /// only while its writer may still choose it for this preview (roll secrets reads it as them:
    /// `Reveal::still`); the rest are left out, said once in the activity. A reference to the base
    /// reads what the preview reads anyway.
    async fn refs_still_chosen(&self, r: &Row, s: &crate::settings::Settings, trusted: bool, refs: Vec<(String, String)>, own: &[(String, String)]) -> anyhow::Result<Vec<(String, String)>> {
        let (kept, dropped) = self.check_refs(r, s, trusted, refs, own).await?;
        let new = self.refs_told.lock().insert(r.id.clone(), dropped.clone()).is_none_or(|before| before != dropped);
        if new && !dropped.is_empty() {
            self.store.log(&r.id, &format!("references left out (who chose them can't now): {}", dropped.join("; ")))?;
        }
        Ok(kept)
    }

    /// Whether a start may go on: no reference its preview's environment still holds has lost its
    /// writer since the last converge (that converge leaves it out; the start waits for it, so a
    /// writer who lost access never reaches the service through a start in between).
    pub(super) async fn refs_still_allowed(&self, r: &Row, s: &crate::settings::Settings, trusted: bool) -> anyhow::Result<()> {
        let own = self.store.vars(&r.id)?;
        let own_refs: Vec<(String, String)> = own.iter().filter(|(_, v)| crate::settings::is_reference(v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut refs: Vec<(String, String)> = project_env(s, r.branch.as_deref()).into_iter().filter(|(k, v)| crate::settings::is_reference(v) && !own.contains_key(k)).collect();
        refs.extend(own_refs.iter().cloned());
        let (_, dropped) = self.check_refs(r, s, trusted, refs, &own_refs).await?;
        let told: Vec<String> = self.refs_told.lock().get(&r.id).cloned().unwrap_or_default();
        let key = |d: &String| d.split_once(": ").map_or(d.clone(), |(k, _)| k.to_string());
        let told: Vec<String> = told.iter().map(key).collect();
        if let Some(d) = dropped.iter().find(|d| !told.contains(&key(d))) {
            self.store.update(&r.id, |row| row.next_at = 0)?;
            self.kick();
            anyhow::bail!("a reference's writer can't choose it any more ({d}): the preview converges without it first");
        }
        Ok(())
    }

    /// The references kept and the ones left out (`KEY: why`), each read as its writer.
    async fn check_refs(&self, r: &Row, s: &crate::settings::Settings, trusted: bool, refs: Vec<(String, String)>, own: &[(String, String)]) -> anyhow::Result<(Vec<(String, String)>, Vec<String>)> {
        if refs.is_empty() {
            return Ok((refs, Vec::new()));
        }
        let Some(reveal) = self.reveal.get().cloned() else { anyhow::bail!("roll:// references need roll secrets on this node") };
        let writers = self.store.env_ref_writers(&r.project_id)?;
        let mine = format!("preview:{}", r.id);
        let own = own.to_vec();
        let (project, repo, base) = (r.project_id.clone(), r.repo.clone(), s.secrets.base.clone());
        let (kept, dropped) = tokio::task::spawn_blocking(move || {
            let (mut kept, mut dropped) = (Vec::new(), Vec::new());
            for (k, v) in refs {
                let why = match reveal.place(&v) {
                    Ok((env, _)) if env == base => None,
                    // The preview's own variable's setter, else the rule's writer.
                    Ok(_) => {
                        let is_own = own.iter().any(|(n, x)| *n == k && *x == v);
                        match writers.iter().find(|(scope, n, reference, _)| *n == k && *reference == v && (*scope == mine) == is_own && (is_own || !scope.starts_with("preview:"))) {
                            Some((_, _, _, by)) => reveal.still(&project, crate::canvas_resource(&repo), !trusted, &v, by).err(),
                            None => Some(if is_own { "no setter is kept for it: set it again".into() } else { "no writer is kept for it: save the rules again".into() }),
                        }
                    }
                    Err(e) => Some(e),
                };
                match why {
                    None => kept.push((k, v)),
                    Some(why) => dropped.push(format!("{k}: {why}")),
                }
            }
            (kept, dropped)
        })
        .await?;
        Ok((kept, dropped))
    }

    /// A preview of a project with no roll apps services whose repos' `roll.toml` name no service
    /// at its head says so, once a head: in its activity and on the record (`no_services`, with
    /// the `[preview]` roll suggests for its repo), instead of a bare `ready` with its data only
    /// (which stays a valid state). One that has services again drops it.
    async fn say_no_services(&self, r: &Row, none: bool) -> anyhow::Result<()> {
        if !none {
            self.store.set_runtime_fact::<crate::NoServices>(&r.id, "no_services", None)?;
            return Ok(());
        }
        if self.store.runtime_fact::<crate::NoServices>(&r.id, "no_services")?.is_some_and(|f| f.head == r.head) {
            return Ok(());
        }
        let suggestion = match self.source.suggest(&r.repo).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(preview = %r.id, error = %e, "previews: suggesting a [preview] section");
                None
            }
        };
        let fact = crate::NoServices {
            head: r.head.clone(),
            why: crate::NO_SERVICES.into(),
            suggestion: suggestion.as_ref().and_then(|s| s.toml.clone()),
            suggestion_why: suggestion.map(|s| s.why),
        };
        if self.store.set_runtime_fact(&r.id, "no_services", Some(&fact))? {
            let said = match (&fact.suggestion, &fact.suggestion_why) {
                (Some(_), Some(why)) => format!("{}: roll suggests one for {} ({why})", fact.why, r.repo),
                (None, Some(why)) => format!("{}: nothing to suggest for {} ({why})", fact.why, r.repo),
                _ => fact.why.clone(),
            };
            self.store.log(&r.id, &said)?;
        }
        Ok(())
    }

    /// The build a service of the change's own repo keeps at `head` (`roll.toml` `watch`): the
    /// revision it runs, when the push since touched none of its watched paths (nor `roll.toml`,
    /// nor a path that can't be read). Only for a trusted change (a fork's approval is for one
    /// head) and never on a rebuild. Recorded for that head, so a start of it at the head goes on.
    async fn kept_build(&self, r: &Row, repo: &str, head: &str, spec: &ServiceSpec) -> anyhow::Result<Option<String>> {
        use code_control::review::pattern::{any_match, Pattern};
        let kind = format!("kept:{}", spec.name);
        if spec.watch.is_empty() || repo != r.repo || !r.trusted || self.store.rebuilds(&r.id)? > 0 {
            self.store.set_runtime_fact::<KeptBuild>(&r.id, &kind, None)?;
            return Ok(None);
        }
        let Some(running) = self.store.services(&r.id)?.into_iter().find(|x| x.name == spec.name).and_then(|x| x.revision) else { return Ok(None) };
        if running == head {
            return Ok(None);
        }
        let patterns: Option<Vec<Pattern>> = spec.watch.iter().map(|p| Pattern::new(p)).collect();
        let keep = match (patterns, self.source.paths_between(repo, &running, head).await?) {
            (Some(watch), Some(paths)) => paths.iter().all(|p| p != "roll.toml" && !any_match(&watch, p)),
            _ => false,
        };
        if !keep {
            self.store.set_runtime_fact::<KeptBuild>(&r.id, &kind, None)?;
            return Ok(None);
        }
        let fact = KeptBuild { head: head.to_string(), revision: running.clone() };
        if self.store.set_runtime_fact(&r.id, &kind, Some(&fact))? {
            self.store.log(&r.id, &format!("kept {}'s build at {}: the push to {} touched none of what it watches", spec.name, short(&running), short(head)))?;
        }
        Ok(Some(running))
    }

    /// The first service's screenshot at `r`'s head: `true` when one was kept. Not taken (a
    /// backend that can't, a failure) is remembered for the head, and the last one taken stays.
    pub(super) async fn take_screenshot(&self, r: &Row) -> bool {
        // A page said since the last run asked for this one: asked for now, whatever comes of it.
        let _ = self.store.set_runtime_fact::<String>(&r.id, super::PAGE_RETAKE, None);
        // The first service that answers: a worker has no page.
        let Ok(Some(first)) = self.store.web_services(&r.id).map(|v| v.into_iter().next()) else { return false };
        // Where no browser runs beside a preview nothing is asked for: said, then remembered for
        // the head as any run that took nothing is.
        let can = match self.apps.can(&r.project_id).await {
            Ok(can) => can,
            // Not read yet (a node that hasn't heard whether a browser runs here, a catalog that
            // didn't answer): no answer, so nothing is taken and nothing is recorded as tried.
            // Asked again after the next pass.
            Err(e) => {
                warn!(preview = %r.id, error = %e, "previews: reading whether a browser runs here (its screenshot waits)");
                self.shots_wanted.lock().insert(r.id.clone());
                return false;
            }
        };
        // The project's rules, read once: what isn't known (whether its code is held, what its
        // screenshots hide) is never taken for the defaults. Asked again after the next pass.
        let rules = match self.store.settings(&r.project_id) {
            Ok(s) => s,
            Err(e) => {
                warn!(preview = %r.id, error = %e, "previews: reading the project's rules (its screenshot waits)");
                self.shots_wanted.lock().insert(r.id.clone());
                return false;
            }
        };
        // A browser task of its own never loads the pages of code held to roll's products.
        let held = can.browser && !rules.browser_for(&can, r.trusted);
        if !can.browser || held {
            self.say_no_browser(r, &can, held);
            let _ = self.store.set_screenshot_tried(&r.id, r.build());
            return false;
        }
        // A browser that's a task of its own takes Chromium's run only (below).
        let apart = Some(&can).filter(|c| !c.browser_beside);
        // In Chromium, and in each other engine the project asks for (`checks.flow_browsers`).
        let engines = super::flows::flow_engines(&rules);
        let c = rules.checks;
        let (mut entries, mut hide, widths, openapi, endpoints, mut states, browsers, storybook, modes) = (c.pages, c.hide, c.widths, c.openapi, c.endpoints, c.states, c.browsers, c.storybook, c.modes);
        // The month's budget spent under `budget_action: "sleep"`: the other browsers' runs and
        // the flows' replays wait (the run in Chromium is what its reviews and checks read).
        let budget_spent = self.budget_spent(&r.project_id);
        let other_browsers = !browsers.is_empty();
        let browsers = if budget_spent { Vec::new() } else { browsers };
        // Its Storybook's service and where it serves it (`checks.storybook`).
        let storybook: Option<(String, String)> = storybook.as_deref().and_then(crate::settings::storybook_entry).map(|(s, p)| (s.to_string(), p.to_string()));
        let (asks_browsers, asks_stories) = (other_browsers, storybook.is_some());
        let (browsers, storybook) = if apart.is_some() { (Vec::new(), None) } else { (browsers, storybook) };
        let other_browsers = other_browsers && apart.is_none();
        // What the first service's own repo says its screenshots take, at the revision it runs
        // (versioned with the code it names), joined with the project's (a state name the
        // project has wins): a service on roll apps from its `[app.previews.screenshots]` (roll
        // apps describes it), else its `[preview]`.
        let on_apps = self.apps.catalog(&r.project_id).await.ok().flatten().and_then(|c| c.into_iter().find(|s| s.name == first.name));
        let from_repo = match (first.revision.as_deref(), on_apps) {
            (Some(rev), Some(svc)) => match svc.repo.as_deref() {
                Some(repo) => match self.source.screenshots(repo, rev, &svc.root).await {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = self.store.log(&r.id, &format!("its roll.toml's [app.previews.screenshots] wasn't read: {e:#}"));
                        None
                    }
                },
                None => None,
            },
            (Some(rev), None) => self
                .source
                .services(&first.repo, rev)
                .await
                .ok()
                .and_then(|specs| specs.into_iter().find(|s| s.name == first.name))
                .map(|s| code_preview::config::Screenshots { pages: s.pages, hide: s.hide, states: s.states }),
            (None, _) => None,
        };
        if let Some(more) = from_repo {
            for st in more.states {
                if !states.iter().any(|s| s.name == st.name) {
                    states.push(st);
                }
            }
            for p in more.pages {
                if !entries.contains(&p) {
                    entries.push(p);
                }
            }
            for h in more.hide {
                if !hide.contains(&h) {
                    hide.push(h);
                }
            }
        }
        // The first page at the project's other widths: entries of their own (`@768`).
        // And in the project's other modes (`mode:dark`), the same way.
        let width_keys: Vec<String> = widths.iter().map(|w| format!("@{w}")).chain(modes.iter().map(|m| format!("mode:{}", m.name))).collect();
        // The first service's own pages go in its run; another service's in a run of its own.
        let mine = |svc: Option<&str>| svc.is_none_or(|s| s == first.name);
        // The page the change is about leads them all, listed or not: taken first, so a run's ten
        // never leave it out.
        let about = self.store.page(&r.id).ok().and_then(|(page, _)| page);
        if let Some(page) = &about {
            let listed = entries.iter().position(|e| crate::page::is(e, page, Some(&first.name)));
            let entry = listed.map_or_else(|| page.clone(), |i| entries.remove(i));
            entries.insert(0, entry);
        }
        // Main's preview takes the pages its open changes are about too, after its own: what
        // each of theirs is compared with.
        let asked_pages = if self.is_main(r).await { self.pages_wanted(r) } else { Vec::new() };
        if !asked_pages.is_empty() {
            let _ = self.store.set_runtime_fact(&r.id, "pages_wanted", Some(&StoriesWanted { head: r.build().to_string(), ids: asked_pages.clone() }));
        }
        for page in &asked_pages {
            if !entries.iter().any(|e| crate::page::is(e, page, Some(&first.name))) {
                entries.push(page.clone());
            }
        }
        let mut first_paths: Vec<String> = about.iter().cloned().chain(width_keys.iter().cloned()).collect();
        first_paths.extend(entries.iter().filter_map(|e| crate::settings::page_entry(e)).filter(|(s, p)| mine(*s) && *p != "/" && Some(*p) != about.as_deref()).map(|(_, p)| p.to_string()));
        // The project's page states (in the first service's run) and other browsers (a run of
        // their own), each a page of its own.
        let own_keys: Vec<String> = states.iter().map(|s| format!("state:{}", s.name)).chain(browsers.iter().map(|b| format!("browser:{b}"))).collect();
        first_paths.extend(own_keys.iter().filter(|k| k.starts_with("state:")).cloned());
        // The project's flows: each checkpoint a page of its own (none on a fork's preview at a
        // head nobody approved), taken in a run of their own on a copy of the data (below).
        let flows = self.flows_for_run(r).unwrap_or_else(|e| {
            warn!(preview = %r.id, error = %e, "previews: reading the project's flows");
            Vec::new()
        });
        let flows = match apart {
            Some(can) => {
                self.say_browser_apart(r, can, !flows.is_empty(), asks_browsers, asks_stories);
                Vec::new()
            }
            None => flows,
        };
        let flows = if budget_spent {
            // What this head's run leaves out is taken once the budget holds no longer.
            if (other_browsers || !flows.is_empty()) && self.store.set_runtime_fact(&r.id, super::budget::SKIPPED, Some(&r.build().to_string())).unwrap_or(false) {
                let _ = self.store.log(&r.id, "its flows and other browsers' runs wait at this head: the project's preview budget is spent (budget_action sleep)");
            }
            Vec::new()
        } else {
            let _ = self.store.set_runtime_fact::<String>(&r.id, super::budget::SKIPPED, None);
            flows
        };
        let flow_keys: Vec<String> = flows.iter().flat_map(|f| std::iter::once(None).chain(engines.iter().map(|e| Some(e.as_str()))).flat_map(|e| f.pages_in(e))).collect();
        let own_keys: Vec<String> = own_keys.into_iter().chain(flow_keys.iter().cloned()).collect();
        let ran_flows = flows.clone();
        // Asked for, whatever comes of it: a run that fails or takes nothing doesn't start again
        // at every converge (a failure is tried once more below, as any screenshot is, and then
        // waits for the flows or the head to change).
        let _ = self.store.set_runtime_fact(&r.id, super::flows::FLOWS_RAN, Some(&ran_flows));
        // And in which engines, at this head: one asked once already is on its last try.
        let before = self.store.runtime_fact(&r.id, super::flows::FLOWS_ENGINES).ok().flatten();
        let mut engines_ran = super::flows::EnginesRan::start(before, r.build(), &ran_flows, &engines);
        let _ = self.store.set_runtime_fact(&r.id, super::flows::FLOWS_ENGINES, Some(&engines_ran));
        // The open notes' elements not cropped yet, on the first service's pages (a note's link
        // is the preview's first URL and its path): what each note is about, as a picture.
        let crops = self.crops_wanted(r).await;
        let stories = storybook.as_ref().filter(|(svc, _)| *svc == first.name).map(|(_, at)| at.clone());
        // The paths the change touched, so the stories it touched are taken first (its own
        // repo's; another repo's service takes them in the index's order).
        let changed = match (&stories, first.repo == r.repo, r.change_id.is_some()) {
            (Some(_), true, true) => self.source.paths(&r.repo, r.build()).await.ok().flatten().unwrap_or_default(),
            _ => Vec::new(),
        };
        let opts_crops = crops.clone();
        // The app's sign-in first, a trusted preview's only (`checks.login`).
        let (login, why_not) = self.run_login(r).await;
        if let Some(why) = why_not {
            let _ = self.store.log(&r.id, &format!("screenshots taken signed out: {why}"));
        }
        let signs_in = login.is_some();
        // A default branch's preview takes first the stories the open changes took and it hasn't
        // (whichever of its services serves the Storybook; recorded once its run is kept).
        let asked_first = if storybook.is_some() && r.change_id.is_none() { self.stories_wanted(r) } else { Vec::new() };
        let stories_first = if stories.is_some() { asked_first.clone() } else { Vec::new() };
        let story_runs = self.story_runs(r);
        let started = std::time::Instant::now();
        // The flows first, in browser runs of their own: on a copy of the data, run by the service
        // each was recorded on again (engine/flows.rs), so what they write never reaches what the
        // preview serves; a failure there is the run's.
        let flows_base = crate::ports::ShotOptions { hide: hide.clone(), login: login.clone(), ..Default::default() };
        let flows_shot = if ran_flows.is_empty() { Ok(None) } else { self.flows_shot(r, &flows, &flows_base, &engines).await.map(Some) };
        // What each service's flows ran on; the checkpoints kept from an earlier head (their
        // runs not replayed: nothing they start from changed), the runs that passed whole, and
        // the other engines one of whose runs didn't come back.
        let (flows_data, flows_kept, flows_passed, engines_failed, engines_missed, not_its_code, replayed) = match &flows_shot {
            Ok(Some(f)) => (f.data.clone(), f.kept.clone(), f.inputs.clone(), f.failed.clone(), f.missed.clone(), f.not_its_code.clone(), f.replayed.clone()),
            _ => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        };
        let data_of = |f: &crate::flows::FlowRun| -> (bool, Option<String>) {
            let svc = f.service.as_deref().unwrap_or(&first.name);
            flows_data.iter().find(|(s, ..)| s == svc).map(|(_, c, why)| (*c, why.clone())).unwrap_or((false, None))
        };
        let opts = crate::ports::ShotOptions { pages: first_paths, hide: hide.clone(), openapi, endpoints, states, flows: Vec::new(), browsers, crops, stories, modes, login, changed, stories_first, story_runs, pages_only: false, engine: None, within_ms: None, coverage: false, record: false, view: None };
        // The page's words are its code's: what it was given is masked before they're kept (and
        // reach the pull request's comment); a run whose masks can't be read fails as a run.
        // Its failed flows' recordings, where its Chromium runs kept them (never main's).
        let mut flow_takes: Vec<crate::recording::FlowTake> = Vec::new();
        let taken = match flows_shot {
            Err(e) => Err(e),
            Ok(flows_shot) => match self.apps.screenshot(&r.id, &first.name, &opts).await {
                Ok(Some(mut shot)) => {
                    // The flows' checkpoints join the run's pages, with what that run said; the time
                    // of another engine's run that broke is charged too.
                    if let Some(taken) = flows_shot {
                        shot.container_ms += taken.failed_ms;
                        if let Some(f) = taken.shot {
                            shot.pages.extend(f.pages.into_iter().filter(|p| flow_keys.contains(&p.path)));
                            shot.skipped.pages.extend(f.skipped.pages);
                            shot.bodies.extend(f.bodies);
                            shot.container_ms += f.container_ms;
                            flow_takes = f.recordings;
                        }
                    }
                    self.mask_shot(&r.id, &mut shot).await.map(|()| Some(shot)).map_err(|e| anyhow::anyhow!("reading what its page mustn't show: {e}"))
                }
                other => other,
            },
        };
        // What its browsers' containers ran for (the whole run's time where it didn't finish).
        let ran_ms = match &taken {
            Ok(Some(shot)) => shot.container_ms,
            _ => started.elapsed().as_millis() as u64,
        };
        if let Err(e) = self.store.add_run_usage(&r.id, crate::runtime::BROWSER_GIB, ran_ms as i64) {
            warn!(preview = %r.id, error = %e, "previews: a screenshot run's cost");
        }
        if signs_in && let Ok(Some(shot)) = &taken {
            let said = shot.login.as_deref().unwrap_or("its sign-in said nothing");
            let _ = self.store.log(&r.id, &format!("screenshots: {said}"));
        }
        match taken {
            Ok(Some(mut shot)) => {
                self.check_served(r, &mut shot).await;
                // What it left out, for this head (none clears what an earlier one said).
                let _ = self.store.set_runtime_fact(&r.id, "skipped", Some(&crate::SkippedAt { head: r.build().to_string(), skipped: shot.skipped.clone() }));
                // Kept under the entry that asked for each (`/pricing`, or `web:/pricing`).
                let mut pages: Vec<crate::ports::PageShot> = shot
                    .pages
                    .iter()
                    .filter_map(|p| {
                        if width_keys.contains(&p.path) || own_keys.contains(&p.path) || p.path.starts_with("story:") {
                            return Some(p.clone());
                        }
                        let entry = entries.iter().find(|e| crate::settings::page_entry(e).is_some_and(|(s, path)| mine(s) && path == p.path))?;
                        Some(crate::ports::PageShot { path: entry.clone(), ..p.clone() })
                    })
                    .collect();
                // `<first>:/` is the screenshot itself (which service is first isn't the person's to know).
                if let Some(e) = entries.iter().find(|e| crate::settings::page_entry(e) == Some((Some(first.name.as_str()), "/"))) {
                    let errors = shot.health.as_ref().map_or(0, |h| h.errors + h.failed);
                    let report = crate::PageReport { a11y: shot.a11y.clone(), links: shot.links.clone(), text: shot.text.clone(), unstable: shot.health.as_ref().is_some_and(|h| h.unstable), step: None, step_at: None, timing: false, retried: None, sent_elsewhere: Vec::new(), signin: false, step_ms: None, play: None, play_error: None, play_step: None, flow: None };
                    pages.push(crate::ports::PageShot { path: e.clone(), png: shot.png.clone(), errors, report });
                }
                pages.extend(self.other_services_pages(r, &first.name, &entries, &hide, storybook.as_ref()).await);
                // Keeping it compares PNGs (with the push before, every page): CPU work, off the
                // runtime's workers.
                // Another browser's page, or a flow's checkpoint, only when this run took it: a
                // failed browsers' or flows' run leaves no older picture behind to be compared and
                // reviewed as this head's.
                let took = |k: &String| !(k.starts_with("browser:") || k.starts_with("flow:")) || pages.iter().any(|p| p.path == *k) || flows_kept.contains(k);
                // The stories this run took (or kept): a story gone from Storybook goes.
                let stories: Vec<String> = pages.iter().filter(|p| p.path.starts_with("story:")).map(|p| p.path.clone()).collect();
                let wanted: Vec<String> = entries.iter().cloned().chain(width_keys.iter().cloned()).chain(own_keys.iter().filter(|k| took(k)).cloned()).chain(stories).collect();
                for (note, png) in &shot.crops {
                    // How it was taken: as its reviewer saw it, when the note said.
                    let seen = opts_crops.iter().find(|c| c.note == *note).and_then(|c| crate::notes::Seen { width: c.width, height: c.height, steps: c.steps.clone(), browser: c.browser.clone() }.label());
                    if let Err(e) = self.store.set_note_crop(&r.id, note, png, seen.as_deref()) {
                        warn!(preview = %r.id, error = %e, "previews: keeping a note's crop");
                    }
                }
                // Each checkpoint with what it shows (its flow's steps up to it, the flows before it
                // and the data it ran on), so it's compared only with main's that started the same
                // way; and each flow's run: whether it failed and where, what its checkpoints said.
                // The flows before it are its run's (one share of its service's), in the engine's run.
                for p in pages.iter_mut() {
                    if let Some(key) = crate::flows::flow_key(&p.path)
                        && let Some(i) = ran_flows.iter().position(|f| f.name == key.name)
                    {
                        let f = &ran_flows[i];
                        p.report.flow = Some(f.digest(key.k, &crate::flows::before_in_run(&ran_flows, i), data_of(f).0, key.engine));
                    }
                }
                let at = self.store.now_ms().unwrap_or_default();
                let main = self.is_main(r).await;
                // What a failed flow's recording mustn't show: the preview's values, as a session's.
                let flow_masks = if flow_takes.is_empty() || main { None } else { self.masks(&r.id).await.ok() };
                // A flow not replayed keeps its last run, as its checkpoints are kept.
                for f in ran_flows.iter().filter(|f| !f.pages().iter().any(|k| flows_kept.contains(k))) {
                    let checkpoints = f.pages().into_iter().map(|page| crate::flows::CheckpointRun { step: pages.iter().find(|p| p.path == page).and_then(|p| p.report.step.clone()), page }).collect();
                    let failed = crate::flows::LastRun::failure(&pages, f, None);
                    // Replayed once more after its first try failed on timing: how that went.
                    let retried_in = |engine: Option<&str>| {
                        let pages_of = f.pages_in(engine);
                        pages.iter().filter(|p| pages_of.contains(&p.path)).find_map(|p| p.report.retried.clone())
                    };
                    // How it went in each other engine it replayed in.
                    let in_engines = engines
                        .iter()
                        .filter(|e| f.pages_in(Some(e.as_str())).iter().any(|k| pages.iter().any(|p| p.path == *k)))
                        .map(|e| crate::flows::EngineRun { engine: e.clone(), failed: crate::flows::LastRun::failure(&pages, f, Some(e.as_str())), retried: retried_in(Some(e.as_str())) })
                        .collect();
                    let (on_copy, own_data) = data_of(f);
                    // Its failure met a sign-in on a run that wasn't signed in.
                    let needs_sign_in = failed.is_some() && f.pages().iter().any(|k| pages.iter().any(|p| p.path == *k && p.report.signin && p.report.step_at.is_some()));
                    let run = crate::flows::LastRun {
                        preview: r.id.clone(),
                        head: r.build().to_string(),
                        at,
                        failed,
                        checkpoints,
                        on_copy,
                        own_data,
                        retried: retried_in(None),
                        recent: Vec::new(),
                        recent_changes: Vec::new(),
                        engines: in_engines,
                        engine_recent: Vec::new(),
                        version: f.version,
                        needs_sign_in,
                        recording: false,
                    };
                    // A failed run's recording (docs/previews.md, "A failed flow's run as a replay"):
                    // Chromium's, where its run handed one back, cleaned and masked as a session's.
                    let recording = match (&run.failed, flow_takes.iter().find(|t| t.flow == f.name)) {
                        (Some(failed), Some(take)) if !main => {
                            let (take, failed, masks) = (take.clone(), failed.clone(), flow_masks.clone());
                            match tokio::task::spawn_blocking(move || crate::recording::flow_run(&take, &failed, masks.as_deref())).await {
                                Ok(Ok(json)) => Some(json),
                                Ok(Err(e)) => {
                                    warn!(preview = %r.id, flow = %f.name, error = %e, "previews: a failed flow's recording");
                                    None
                                }
                                Err(_) => None,
                            }
                        }
                        _ => None,
                    };
                    if let Err(e) = self.store.set_flow_run(&r.project_id, &f.name, &run, main, recording.as_deref()) {
                        warn!(preview = %r.id, error = %e, "previews: a flow's run");
                    }
                }
                let (store, id, head) = (self.store.clone(), r.id.clone(), r.build().to_string());
                // Which runs passed whole: never naming checkpoints this run replaces (cleared
                // first, so a crash between leaves every run to replay at the next head).
                let _ = self.store.set_runtime_fact::<Vec<super::flows::FlowsPassed>>(&r.id, super::flows::FLOWS_PASSED, None);
                // One transaction: a comparison never sees the picture without its checks and pages.
                let kept = tokio::task::spawn_blocking(move || store.keep_shot(&id, &head, &shot, &pages, &wanted).is_ok())
                .await
                .unwrap_or(false);
                if kept && r.change_id.is_some() && !flows_passed.is_empty() {
                    let _ = self.store.set_runtime_fact(&r.id, super::flows::FLOWS_PASSED, Some(&flows_passed));
                }
                // The other engines that didn't replay the flows at this head: on the change.
                if kept {
                    let _ = self.store.set_runtime_fact(&r.id, crate::FLOWS_MISSED, Some(&crate::FlowsMissed { head: r.build().to_string(), missed: engines_missed }));
                    // And the flows it didn't replay because none of their code is in the push.
                    let _ = self.store.set_runtime_fact(&r.id, crate::FLOWS_KEPT, Some(&crate::FlowsKept { head: r.build().to_string(), not_its_code, replayed: replayed.into_iter().collect() }));
                }
                if kept && r.change_id.is_some() {
                    self.compare_with_default_branch(r).await;
                    // Stories main's preview hasn't, or the page this change is about: it takes
                    // them (once per set at its head).
                    if let Some(base) = self.default_branch_preview(r).await
                        && (self.stories_due(&base).await || self.pages_due(&base).await)
                    {
                        self.shots_wanted.lock().insert(base.id.clone());
                    }
                    let threshold = self.store.settings(&r.project_id).map_or(0.0, |s| s.checks.visual_threshold);
                    if self.store.carry_acceptance(&r.id, threshold).unwrap_or(false) {
                        let _ = self.store.log(&r.id, "its pages look exactly as when they were accepted: the acceptance carries over");
                    }
                    // The changes into its branch (a stack's upper ones) are compared with it.
                    self.compare_waiting(r).await;
                } else if kept {
                    if !asked_first.is_empty() {
                        // Everything asked for at this head so far, this run's with it.
                        let mut ids = self.store.runtime_fact::<StoriesWanted>(&r.id, "stories_wanted").ok().flatten().filter(|f| f.head == r.build()).map(|f| f.ids).unwrap_or_default();
                        ids.extend(asked_first.iter().filter(|i| !ids.contains(i)).cloned().collect::<Vec<_>>());
                        let _ = self.store.set_runtime_fact(&r.id, "stories_wanted", Some(&StoriesWanted { head: r.build().to_string(), ids }));
                    }
                    // A branch's preview may be a baseline: its screenshots are kept by head.
                    if let Err(e) = self.store.keep_base_history(&r.id, r.build()) {
                        warn!(preview = %r.id, error = %e, "previews: keeping the screenshot's history");
                    }
                    self.compare_waiting(r).await;
                }
                if kept {
                    Counters::add(&self.counters.screenshots);
                    self.shots_failed.lock().retain(|(p, _)| *p != r.id);
                    // An engine whose run broke on its first try at this head: main asks it once
                    // more ([`Engine::flows_due`]), so its changes have main's to compare with.
                    if !ran_flows.is_empty() && !engines.is_empty() {
                        let again = engines_ran.finish(&engines_failed);
                        let _ = self.store.set_runtime_fact(&r.id, super::flows::FLOWS_ENGINES, Some(&engines_ran));
                        if !again.is_empty() && main {
                            let named: Vec<String> = again.iter().map(|e| crate::flows::in_engine(Some(e.as_str())).trim_start_matches(" in ").to_string()).collect();
                            let _ = self.store.log(&r.id, &format!("its flows are replayed once more in {} at this head: the run there didn't come back", named.join(" and ")));
                            self.shots_wanted.lock().insert(r.id.clone());
                        }
                    }
                    let _ = self.store.log(&r.id, &format!("took a screenshot of {} in {:.1} s", first.name, started.elapsed().as_secs_f64()));
                }
                kept
            }
            Ok(None) => {
                let _ = self.store.set_screenshot_tried(&r.id, r.build());
                false
            }
            Err(e) => {
                Counters::add(&self.counters.screenshot_failures);
                let first_try = self.shots_failed.lock().insert((r.id.clone(), r.build().to_string()));
                let again = if first_try { " (trying again)" } else { "" };
                let _ = self.store.log(&r.id, &format!("couldn't take a screenshot of {}{again}: {e:#}", first.name));
                if first_try {
                    // Its flows are still to replay on the one more try.
                    let _ = self.store.set_runtime_fact::<Vec<crate::flows::FlowRun>>(&r.id, super::flows::FLOWS_RAN, None);
                    self.shots_wanted.lock().insert(r.id.clone());
                } else {
                    let _ = self.store.set_screenshot_tried(&r.id, r.build());
                }
                false
            }
        }
    }

    /// The open notes of a preview without a crop, whose page and selector pass roll's checks
    /// (they come from the preview's code), at most [`crate::store::CROPS_PER_RUN`].
    async fn crops_wanted(&self, r: &Row) -> Vec<crate::ports::CropAsk> {
        let notes = match self.open_notes(&r.id).await {
            Ok(n) => n,
            Err(e) => {
                warn!(preview = %r.id, error = %e, "previews: reading the notes to crop");
                return Vec::new();
            }
        };
        notes
            .into_iter()
            .filter(|n| !n.crop && crate::settings::page_path_ok(&n.path) && crate::settings::selector_ok(&n.selector))
            .take(crate::store::CROPS_PER_RUN)
            .map(|n| crate::ports::CropAsk { note: n.id, path: n.path, selector: n.selector, width: n.seen.width, height: n.seen.height, steps: n.seen.steps, browser: n.seen.browser })
            .collect()
    }

    /// The pages `checks.pages` names on the preview's other services (`admin:/`, `admin:/users`),
    /// and the stories of a Storybook another service serves (`checks.storybook`), a screenshot
    /// run per service in that service's own network. Best effort: a service that can't be taken
    /// is logged and its pages wait for the next head.
    async fn other_services_pages(&self, r: &Row, first: &str, entries: &[String], hide: &[String], storybook: Option<&(String, String)>) -> Vec<crate::ports::PageShot> {
        let mut by_service: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (svc, path) in entries.iter().filter_map(|e| crate::settings::page_entry(e)) {
            if let Some(svc) = svc.filter(|s| *s != first) {
                by_service.entry(svc).or_default().push(path);
            }
        }
        let stories_of = storybook.filter(|(svc, _)| svc != first);
        if let Some((svc, _)) = stories_of {
            by_service.entry(svc.as_str()).or_default();
        }
        let services = self.store.services(&r.id).unwrap_or_default();
        let mut out = Vec::new();
        for (svc, paths) in by_service {
            let Some(service) = services.iter().find(|s| s.name == svc) else { continue };
            // Only the pages a push can change are taken again (Chromatic's TurboSnap): a service
            // that runs what it ran last time (its revision, what it's deployed with, the same
            // data) keeps its pages, checks and all, without a browser run.
            // Its stories, when it serves the Storybook: where, in the key too (turning them on
            // takes them at once).
            let stories = stories_of.filter(|(s, _)| s == svc).map(|(_, at)| at.clone());
            // As the first service's: the change's paths when it's the change's own repo, and a
            // default branch's the open changes' stories first (in the key too, so they're taken).
            let changed = match (&stories, service.repo == r.repo, r.change_id.is_some()) {
                (Some(_), true, true) => self.source.paths(&r.repo, r.build()).await.ok().flatten().unwrap_or_default(),
                _ => Vec::new(),
            };
            let stories_first = if stories.is_some() && r.change_id.is_none() { self.stories_wanted(r) } else { Vec::new() };
            let key = service.deployed.as_ref().map(|rev| format!("{rev}:{}:{}:{}:{}", self.store.service_config(&r.id, svc).ok().flatten().unwrap_or_default(), r.last_reset_at.unwrap_or(0), stories.as_deref().unwrap_or(""), stories_first.join(",")));
            if let Some(key) = &key
                && self.store.service_shot_key(&r.id, svc).ok().flatten().as_deref() == Some(key.as_str())
                && let Some(kept) = paths.iter().map(|p| self.store.kept_page(&r.id, &format!("{svc}:{p}")).ok().flatten()).collect::<Option<Vec<_>>>()
                && let Ok(kept_stories) = if stories.is_some() { self.store.kept_story_pages(&r.id) } else { Ok(Vec::new()) }
            {
                let _ = self.store.log(&r.id, &format!("kept {svc}'s pages: it runs what it ran at the push before"));
                out.extend(kept);
                out.extend(kept_stories);
                continue;
            }
            let opts = crate::ports::ShotOptions { pages: paths.iter().filter(|p| **p != "/").map(|p| p.to_string()).collect(), hide: hide.to_vec(), stories, changed, stories_first, story_runs: self.story_runs(r), ..Default::default() };
            match self.apps.screenshot(&r.id, svc, &opts).await {
                Ok(Some(mut shot)) => {
                    let _ = self.store.add_run_usage(&r.id, crate::runtime::BROWSER_GIB, shot.container_ms as i64);
                    if let Err(e) = self.mask_shot(&r.id, &mut shot).await {
                        let _ = self.store.log(&r.id, &format!("{svc}'s pages weren't kept: {e}"));
                        continue;
                    }
                    if let Some(key) = &key {
                        let _ = self.store.set_service_shot_key(&r.id, svc, key);
                    }
                    if paths.contains(&"/") {
                        let errors = shot.health.as_ref().map_or(0, |h| h.errors + h.failed);
                        let report = crate::PageReport { a11y: shot.a11y.clone(), links: shot.links.clone(), text: shot.text.clone(), unstable: shot.health.as_ref().is_some_and(|h| h.unstable), step: None, step_at: None, timing: false, retried: None, sent_elsewhere: Vec::new(), signin: false, step_ms: None, play: None, play_error: None, play_step: None, flow: None };
                        out.push(crate::ports::PageShot { path: format!("{svc}:/"), png: shot.png.clone(), errors, report });
                    }
                    // A story is a story whichever service serves it (`story:<id>`).
                    out.extend(shot.pages.into_iter().map(|p| if p.path.starts_with("story:") { p } else { crate::ports::PageShot { path: format!("{svc}:{}", p.path), ..p } }));
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = self.store.log(&r.id, &format!("couldn't take {svc}'s pages: {e:#}"));
                }
            }
        }
        out
    }

    /// A change's screenshot against the project's preview of its repo's default branch, when it
    /// has one with a screenshot (best effort).
    /// The preview a change's pages are compared with: its repo's default branch's, else the
    /// project's baseline (of another of its repos).
    async fn default_branch_preview(&self, r: &Row) -> Option<Row> {
        let default = self.source.default_branch(&r.repo).await.ok().flatten()?;
        let rows: Vec<Row> = self.store.rows(Some(&r.project_id)).ok()?.into_iter().filter(|x| x.change_id.is_none() && x.desired == Desired::Active).collect();
        let own = rows.iter().find(|x| x.repo == r.repo && x.branch.as_deref() == Some(default.as_str())).cloned();
        own.or_else(|| rows.into_iter().find(|x| x.is_baseline()))
    }

    /// The stories the project's open changes keep that `base` (a default branch's preview)
    /// doesn't, in Chromium or another browser, by id, at most [`crate::settings::MAX_STORIES`]:
    /// what its next run takes first, so each change's has main's to be compared with (a baseline
    /// on demand: main's own run takes its first in the index's order).
    pub(super) fn stories_wanted(&self, base: &Row) -> Vec<String> {
        let Ok(rows) = self.store.rows(Some(&base.project_id)) else { return Vec::new() };
        let have: std::collections::HashSet<String> = self.store.story_keys(&base.id).unwrap_or_default().into_iter().collect();
        let mut want = std::collections::BTreeSet::new();
        for r in rows.iter().filter(|x| x.change_id.is_some() && x.desired == Desired::Active) {
            for key in self.store.story_keys(&r.id).unwrap_or_default() {
                if have.contains(&key) {
                    continue;
                }
                if let Some(id) = key.strip_prefix("story:").and_then(|k| k.split('@').next()).filter(|id| crate::settings::story_id_ok(id)) {
                    want.insert(id.to_string());
                }
            }
        }
        want.into_iter().take(crate::settings::MAX_STORIES * self.story_runs(base)).collect()
    }

    /// The pages the project's open changes are about (`page.rs`), at most
    /// [`crate::settings::MAX_PAGES`]: what main's preview takes beside its own, so each change's
    /// page has main's to be compared with. Never the page of a change from outside the repo,
    /// approved or not: main's preview is signed in (`checks.login`) on the project's own data,
    /// and which of its pages are pictured isn't a fork's to choose.
    pub(super) fn pages_wanted(&self, base: &Row) -> Vec<String> {
        let Ok(rows) = self.store.rows(Some(&base.project_id)) else { return Vec::new() };
        let mut want = std::collections::BTreeSet::new();
        for r in rows.iter().filter(|x| x.change_id.is_some() && x.trusted && x.desired == Desired::Active && (x.repo == base.repo || base.is_baseline())) {
            if let Ok((Some(page), _)) = self.store.page(&r.id) {
                want.insert(page);
            }
        }
        want.into_iter().take(crate::settings::MAX_PAGES).collect()
    }

    /// Whether `r`, main's preview, takes its screenshots again at its head: an open change is
    /// about a page it wasn't asked for there (asked once a head, whatever came of it).
    pub(super) async fn pages_due(&self, r: &Row) -> bool {
        if !self.is_main(r).await {
            return false;
        }
        let want = self.pages_wanted(r);
        if want.is_empty() {
            return false;
        }
        let asked = self.store.runtime_fact::<StoriesWanted>(&r.id, "pages_wanted").ok().flatten().filter(|f| f.head == r.build()).map(|f| f.ids).unwrap_or_default();
        let has: Vec<String> = self.store.page_checks(&r.id).map(|p| p.into_iter().map(|p| p.path).collect()).unwrap_or_default();
        let first = self.store.web_services(&r.id).ok().and_then(|v| v.into_iter().next()).map(|s| s.name);
        want.iter().any(|page| !asked.contains(page) && !has.iter().any(|e| crate::page::is(e, page, first.as_deref())))
    }

    /// How many containers take `r`'s stories side by side (`checks.story_runs`).
    fn story_runs(&self, r: &Row) -> usize {
        self.store.settings(&r.project_id).map_or(1, |s| s.checks.story_runs as usize).clamp(1, crate::settings::MAX_STORY_RUNS)
    }

    /// Whether `r`, a default branch's or the baseline's preview, takes its stories again at its
    /// head: the open changes keep ones it hasn't, and one of them it hasn't been asked for at it
    /// (a story main's Storybook doesn't have, one the change added, is asked for once).
    pub(super) async fn stories_due(&self, r: &Row) -> bool {
        if !self.is_main(r).await {
            return false;
        }
        let want = self.stories_wanted(r);
        let asked = self.store.runtime_fact::<StoriesWanted>(&r.id, "stories_wanted").ok().flatten().filter(|f| f.head == r.build()).map(|f| f.ids).unwrap_or_default();
        want.iter().any(|id| !asked.contains(id))
    }

    /// Whether `r` is main's preview: its repo's default branch's, or the project's baseline.
    /// What a change's pages are compared with, so what takes stories and flows for them.
    pub(super) async fn is_main(&self, r: &Row) -> bool {
        if r.change_id.is_some() {
            return false;
        }
        let default = self.source.default_branch(&r.repo).await.ok().flatten();
        r.is_baseline() || (default.is_some() && r.branch == default)
    }

    /// Compare change preview `r`'s pages with the preview it's compared with
    /// ([`Engine::compared_with`]): the branch its change is into when the project previews it
    /// (a stack's lower change, a release branch), else the repo's own default branch's, else
    /// the project's baseline (of another of its repos).
    pub(super) async fn compare_with_default_branch(&self, r: &Row) {
        let Ok(Some(base)) = self.compared_with(r).await else { return };
        let Some(branch) = base.branch.as_deref() else { return };
        // Where the change left the branch (Chromatic's ancestor build), when roll code knows:
        // the branch it's into when that's what it's compared with, else the default branch.
        let into = self.base_branch(r).ok().flatten().filter(|b| b == branch && base.repo == r.repo);
        let at = match &into {
            Some(b) => self.source.merge_base_on(&r.repo, r.build(), b).await.ok().flatten(),
            None => self.source.merge_base(&r.repo, r.build()).await.ok().flatten(),
        };
        // Decoding and comparing PNGs: off the runtime's workers.
        let (store, id, base_id, branch) = (self.store.clone(), r.id.clone(), base.id.clone(), branch.to_string());
        match tokio::task::spawn_blocking(move || store.compare_with_base(&id, &base_id, &branch, at.as_deref())).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => warn!(preview = %r.id, error = %e, "previews: comparing with the default branch's"),
            Err(e) => warn!(preview = %r.id, error = %e, "previews: comparing with the default branch's"),
        }
    }

    /// After branch preview `b`'s screenshot: the project's changes not compared with the default
    /// branch yet (their screenshots came first, as a new baseline's does) are now, and say so.
    /// After a change's own screenshot (`b` a change's preview): only the changes compared with
    /// it, the ones into its branch (a stack's upper changes).
    pub(super) async fn compare_waiting(&self, b: &Row) {
        let Ok(rows) = self.store.rows(Some(&b.project_id)) else { return };
        // Every change again, not only those not compared yet: a change's screenshot run may
        // have compared it while this baseline's was half kept (its first page in, its other
        // pages not yet: screenshots run side by side), leaving pages uncompared for good. At the
        // same merge base the answer is the same, so only a change whose comparison moved is
        // reported.
        let compared = |id: &str| {
            self.store.row(id).and_then(|r| self.store.view(r)).ok().map(|p| {
                let pages: Vec<(String, Option<f64>)> = p.pages.iter().map(|x| (x.path.clone(), x.base_percent)).collect();
                serde_json::to_string(&(&p.base_change, pages)).unwrap_or_default()
            })
        };
        for r in rows.into_iter().filter(|x| x.change_id.is_some() && x.desired == Desired::Active && x.id != b.id) {
            // After a change's: only one into its branch, when that's what it's compared with (the
            // branch's own preview comes first).
            if b.change_id.is_some() {
                let into = b.branch.is_some() && r.repo == b.repo && self.base_branch(&r).ok().flatten() == b.branch;
                if !into || !self.compared_with(&r).await.ok().flatten().is_some_and(|base| base.id == b.id) {
                    continue;
                }
            }
            let before = compared(&r.id);
            self.compare_with_default_branch(&r).await;
            if compared(&r.id) != before {
                self.report(r).await;
            }
        }
    }

    /// Run the project's seed or release to its end on the preview's tree: its secrets
    /// environment (as services get it: untrusted unless the project allows production and the
    /// change is trusted), the branches and overrides on top.
    /// What the preview's secrets environment and jobs get: the project's `env`, the preview's own
    /// variables, the mail catcher's settings, and the branches' URLs over them all.
    async fn preview_vars(&self, r: &Row, s: &Settings) -> anyhow::Result<Vec<(String, String)>> {
        let urls = self.resource_env(&r.id).await?;
        let mut vars: Vec<(String, String)> = project_env(s, r.branch.as_deref());
        for (k, v) in self.store.vars(&r.id)? {
            set(&mut vars, &k, v);
        }
        // A deploy elsewhere (roll apps) never emails real people either.
        if s.mail == crate::settings::MailRule::Catch {
            self.catch_mail_vars(&r.id, &mut vars)?;
        }
        for (k, v) in urls {
            set(&mut vars, &k, v);
        }
        // The key its services call each other with (`x-roll-preview-key`), as the runtime's
        // services get it (`engine/env.rs`): roll apps' too, over any of that name the repo
        // or the rules chose, and out of what the preview shows.
        vars.retain(|(k, _)| k != "ROLL_PREVIEW_KEY");
        if let Some(key) = self.store.service_key(&r.id)? {
            self.add_masks(&r.id, vec![key.clone()]);
            set(&mut vars, "ROLL_PREVIEW_KEY", key);
        }
        // The project's stable OAuth callback, as the runtime's web services get it
        // (`engine/env.rs`): a trusted preview's only, over any of that name the rules chose.
        vars.retain(|(k, _)| k != "ROLL_OAUTH_REDIRECT_URI");
        if r.trusted {
            set(&mut vars, "ROLL_OAUTH_REDIRECT_URI", self.oauth_redirect_uri(&r.project_id));
        }
        Ok(vars)
    }

    /// The release once more, on fresh branches of the preview's Postgres parents as they are now
    /// (masked by the project's rules and by default before anything connects), in place of its own branches'
    /// variables; the branches go after, whatever happened. Its outcome is recorded (a failed
    /// release is said, never the converge's failure).
    async fn rehearse_release(&self, r: &Row, s: &Settings, vars: &[(String, String)], release: &crate::settings::Seed, asked: crate::Rehearsal) -> anyhow::Result<()> {
        let name = format!("{}-r", branch_name(&r.id));
        let mut made: Vec<(Arc<dyn Brancher>, String, String)> = Vec::new();
        let prepared = async {
            let mut vars = vars.to_vec();
            for res in self.store.resources(&r.id)?.into_iter().filter(|x| x.kind == Kind::Postgres && x.mode == Mode::Branch) {
                let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { continue };
                let b = b.clone();
                // One a crash left (named so) holds a half-run release's data: gone first.
                if let Ok(Some(left)) = b.find(&res.parent, &name).await {
                    b.delete(&res.parent, &left, &name).await?;
                }
                let fresh = b.branch(&res.parent, &name, Mode::Branch).await?;
                made.push((b.clone(), res.parent.clone(), fresh.r#ref.clone()));
                let key = format!("{}:{}", res.kind.as_str(), res.parent);
                self.mask_branch(&b, &r.project_id, &key, &res.parent, &fresh, Mode::Branch, s).await?;
                // Its variables in place of the preview's branch's: the same names, wherever their
                // values went (a suffixed name too), by value (a branch's URL holds its own role's
                // password, so it's that branch's alone), and the ones roll makes from them
                // (`PGHOST`, `PGUSER`, `PGPASSWORD`, `PGOPTIONS`…), so a release that reads those
                // never runs on the preview's own branch.
                let old = crate::names::with_standard(res.kind, b.connect(&res.parent, branch, res.kept.as_deref()).await?);
                let new = crate::names::with_standard(res.kind, b.connect(&res.parent, &fresh.r#ref, fresh.kept.as_deref()).await?);
                for (k, v) in &old {
                    if let Some((_, nv)) = new.iter().find(|(nk, _)| nk == k) {
                        for kv in vars.iter_mut().filter(|(_, vv)| vv == v) {
                            kv.1 = nv.clone();
                        }
                    }
                }
            }
            anyhow::Ok(vars)
        }
        .await;
        let started = std::time::Instant::now();
        let ran = match prepared {
            Ok(vars) => self.run_job(r, s, &vars, "rehearsal", release).await,
            Err(e) => Err(anyhow::anyhow!("branching today's data: {e:#}")),
        };
        let ms = started.elapsed().as_millis() as i64;
        for (b, parent, branch) in made {
            if let Err(e) = b.delete(&parent, &branch, &name).await {
                warn!(preview = %r.id, error = %e, "previews: deleting a rehearsal's branch");
            }
        }
        let error = match &ran {
            Ok(()) => None,
            Err(e) => Some(self.mask_text(&r.id, &format!("{e:#}").lines().next().unwrap_or("").chars().take(300).collect::<String>()).await?),
        };
        let done = crate::Rehearsal { ok: Some(ran.is_ok()), ms: Some(ms), error, ..asked };
        self.store.set_runtime_fact(&r.id, "rehearsal", Some(&done))?;
        self.store.log(&r.id, &format!("rehearsed the release on today's data: {} in {:.1} s", if ran.is_ok() { "it passed" } else { "it failed" }, ms as f64 / 1000.0))?;
        Ok(())
    }

    async fn run_job(&self, r: &Row, s: &Settings, vars: &[(String, String)], what: &str, job: &crate::settings::Seed) -> anyhow::Result<()> {
        self.run_job_on(r, s, vars, what, job, None).await
    }

    /// [`Self::run_job`], or with `on`, at another revision (a seeded base's, the default
    /// branch's head) with each of the preview's branch values in its environment swapped for
    /// another branch's (`(old, new)`): refused if any of the old ones is still in it.
    pub(super) async fn run_job_on(&self, r: &Row, s: &Settings, vars: &[(String, String)], what: &str, job: &crate::settings::Seed, on: Option<(&str, &[(String, String)])>) -> anyhow::Result<()> {
        let revision = on.map_or(r.build(), |(rev, _)| rev).to_string();
        let swap = on.map_or(&[][..], |(_, swap)| swap);
        let untrusted = !self.secrets_trusted(r, s).await?;
        // Its dynamic credentials last as long as the job does.
        let (mut env, leases, plain) = self.resolve_secrets(r, untrusted, true, what).await?;
        // Its output becomes the preview's error (a teardown's, the pull request's comment): what
        // it was given is masked there, as checks' output is.
        let own: Vec<(String, String)> = project_env(s, r.branch.as_deref()).into_iter().chain(self.store.vars(&r.id)?).collect();
        let mut hide = super::masks::secret_values(&env, &plain, &own, vars);
        hide.extend(swap.iter().map(|(_, new)| new.clone()));
        self.add_masks(&r.id, hide.clone());
        // A reference is resolved in `env` already (roll secrets'): never set as its text.
        for (k, v) in vars.iter().filter(|(_, v)| !crate::settings::is_reference(v)) {
            set(&mut env, k, v.clone());
        }
        for (old, new) in swap {
            for kv in env.iter_mut().filter(|(_, v)| v == old) {
                kv.1 = new.clone();
            }
        }
        // Nothing of the preview's own branches left, whole or inside another value.
        if env.iter().any(|(_, v)| swap.iter().any(|(old, _)| old.len() >= 8 && v.contains(old.as_str()))) {
            anyhow::bail!("the {what}'s variables still reach this preview's own branches, so it doesn't run elsewhere");
        }
        set(&mut env, "ROLL_PREVIEW", r.id.clone());
        set(&mut env, "ROLL_REPO", r.repo.clone());
        set(&mut env, "ROLL_CHANGESET", revision.clone());
        self.store.log(&r.id, &format!("{what}: {}", job.run.lines().next().unwrap_or("")))?;
        // Followed while it runs and kept once it ends (`kept.rs`), masked as logs are.
        let (live, watch) = self.job_started(&r.id, what);
        let run = crate::ports::SeedJob {
            preview: r.id.clone(),
            repo: r.repo.clone(),
            revision,
            seed: job.clone(),
            env,
            egress: s.egress_for(r.trusted),
            egress_hosts: s.egress_hosts.clone(),
            watch: Some(watch),
        };
        let started = std::time::Instant::now();
        let ran = self.apps.seed(&run).await;
        drop(run);
        match &ran {
            Ok((code, tail)) => self.job_ended(r, what, &live, *code == 0, tail).await,
            Err(e) => self.job_ended(r, what, &live, false, &format!("{e:#}")).await,
        }
        // Its container's time, at its memory: the preview's cost (`max_usd_month` caps it).
        if let Err(e) = self.store.add_run_usage(&r.id, job.memory_mb as f64 / 1024.0, started.elapsed().as_millis() as i64) {
            warn!(preview = %r.id, error = %e, "previews: a job's cost");
        }
        for l in &leases {
            if let Err(e) = self.secrets.revoke(&r.project_id, l).await {
                warn!(preview = %r.id, lease = %l, error = %e, "previews: revoking a job's dynamic credential (it expires by itself)");
            }
        }
        let (code, tail) = ran.map_err(|e| anyhow::anyhow!("{what}: {}", code_control::ci::mask(&format!("{e:#}"), &hide)))?;
        self.drain_job(&r.project_id, &r.id, what, &code_control::ci::mask(&tail, &hide)).await;
        if code != 0 {
            anyhow::bail!("the {what} command failed with exit code {code}\n\n{}", code_control::ci::mask(tail.trim_end(), &hide));
        }
        Ok(())
    }

    /// A branch's own schema as it was made (masked, before any seed or release ran), so its
    /// schema changes later name what the change did, not what production did since
    /// (`schema::diff_since`). Only where a seed or release runs: nothing reads it otherwise. A
    /// failed read keeps none (said): its changes are compared with the parent alone, as before.
    async fn keep_base(&self, id: &str, b: &Arc<dyn Brancher>, res: &ResourceRow, branch: &str, s: &Settings) -> anyhow::Result<()> {
        if !matches!(res.kind, Kind::Postgres | Kind::Search) || (s.seed.is_none() && s.release.is_none()) {
            return Ok(());
        }
        let lines = match b.branch_schema(&res.parent, branch).await {
            Ok(l) => l,
            Err(e) => {
                self.store.log(id, &format!("couldn't read {}:{}'s schema as it was made: its changes are compared with the parent alone: {e:#}", res.kind.as_str(), res.parent))?;
                None
            }
        };
        self.store.set_base_schema(id, res.kind, &res.parent, lines.as_deref())?;
        Ok(())
    }

    /// The Postgres branches' schema, and the search branches' mappings, against their parents'
    /// (`schema::diff_since`: only what the change made), kept for `head`. A failure is logged and
    /// read again on the next converge.
    async fn read_schema(&self, r: &Row) {
        let read = async {
            let mut all: Option<Vec<String>> = None;
            // Every line, uncapped, for the risks: the shown lines stop at 200.
            let mut every: Vec<String> = Vec::new();
            let resources = self.store.resources(&r.id)?;
            let has_schema = |k: Kind| matches!(k, Kind::Postgres | Kind::Search);
            let several = resources.iter().filter(|x| has_schema(x.kind)).count() > 1;
            for res in resources.iter().filter(|x| has_schema(x.kind)) {
                let Some(branch) = &res.r#ref else { continue };
                let Some((parent, mine)) = self.brancher(res.kind)?.schema(&res.parent, branch).await? else { continue };
                let base = self.store.base_schema(&r.id, res.kind, &res.parent)?;
                let lines = crate::schema::diff_since(&parent, base.as_deref(), &mine);
                let header = format!("# {}:{}", res.kind.as_str(), res.parent);
                if several && !lines.is_empty() {
                    every.push(header.clone());
                }
                every.extend(lines.iter().cloned());
                let out = all.get_or_insert_with(Vec::new);
                if several && !lines.is_empty() {
                    out.push(header);
                }
                out.extend(crate::schema::cap(lines));
            }
            anyhow::Ok((all.map(crate::schema::cap), crate::schema::risks(&every)))
        };
        match read.await {
            Ok((changes, risks)) => {
                if let Err(e) = self.store.set_schema_changes(&r.id, r.build(), changes.as_deref(), &risks) {
                    warn!(preview = %r.id, error = %e, "previews: keeping the schema's changes");
                }
            }
            Err(e) => {
                // An older head's changes aren't this one's: none shown until a read works.
                let _ = self.store.clear_schema_changes(&r.id);
                let _ = self.store.log(&r.id, &format!("couldn't read the schema's changes: {e:#}"));
            }
        }
    }

    /// A branch named `name` of `res`'s parent's masked base for its rules (Neon's anonymized
    /// branches): the base is a branch of the parent masked once (the newest made within
    /// `mask_base_for`), made now when there's none, and each preview's branch is a copy-on-write
    /// branch of it, so a masked table is one rewrite per rules and day, not one per preview and
    /// reset. `None` (the caller branches the parent and masks that) when the resource isn't
    /// masked, the product can't, bases are off, or another converge is making the base; a base
    /// that couldn't be made is said and left to the next converge.
    async fn branch_from_mask_base(&self, r: &Row, s: &Settings, key: &str, res: &ResourceRow, b: &Arc<dyn Brancher>, name: &str) -> anyhow::Result<Option<crate::ports::Branched>> {
        let Some(base) = self.mask_base(r, s, key, res, b).await? else { return Ok(None) };
        let made = b.branch_from(&res.parent, &base, name, Mode::Branch).await.map_err(|e| anyhow::anyhow!("branching {key} from its masked base: {e:#}"))?;
        if made.is_some() {
            self.store.log(&r.id, &format!("branched {key} from its masked base"))?;
            self.drop_old_mask_bases(b, res.kind, &res.parent).await;
        }
        Ok(made)
    }

    /// The ref of `res`'s parent's masked base for its rules, made now when there's none (see
    /// [`Self::branch_from_mask_base`]). `None` when the resource isn't masked, the product
    /// can't, bases are off, another converge is still making it, or it couldn't be made.
    pub(super) async fn mask_base(&self, r: &Row, s: &Settings, key: &str, res: &ResourceRow, b: &Arc<dyn Brancher>) -> anyhow::Result<Option<String>> {
        if !s.masks(res.kind, &res.parent, res.mode) || !b.branches_from_base() || res.mode != Mode::Branch || self.cfg.mask_base_for.is_zero() {
            return Ok(None);
        }
        // No rules is masked too (what's masked by default): its base is keyed by the project.
        let rules = &s.masking.get(key).cloned().unwrap_or_default();
        let digest = super::mask_base_digest(&r.project_id, rules, s.relations_of(key));
        let fresh_since = self.store.now_ms()? - self.cfg.mask_base_for.as_millis() as i64;
        // Another converge making it: waited for (as long as masking a copy would take), then
        // this branch masks its own.
        let mut claim = self.store.claim_mask_base(res.kind, &res.parent, &digest, fresh_since, MASK_BASE_HOLD_MS)?;
        let waited = std::time::Instant::now();
        while claim == crate::store::BaseClaim::Busy && waited.elapsed() < MASK_BASE_WAIT {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            claim = self.store.claim_mask_base(res.kind, &res.parent, &digest, fresh_since, MASK_BASE_HOLD_MS)?;
        }
        let base = match claim {
            crate::store::BaseClaim::Ready { r#ref, .. } => {
                // What it was masked with by default, said on this preview too (best effort: the
                // base is masked either way).
                match self.effective_masks(b, res.kind, &res.parent, (&r#ref, None), rules).await {
                    Ok((_, by_default)) => self.said_masked_by_default(&r.id, key, by_default)?,
                    Err(e) => warn!(preview = %r.id, error = %e, "previews: reading what a masked base masks by default"),
                }
                r#ref
            }
            crate::store::BaseClaim::Busy => return Ok(None),
            crate::store::BaseClaim::Make { name: base } => {
                // Masked with what's masked by default too, as its columns are when it's made
                // (read on the base itself, so a parent that sleeps isn't woken), keyed by the
                // rules: a column production gains later isn't in its data at all. A base whose
                // columns can't be read isn't made.
                let made = async {
                    let made = b.make_base(&res.parent, &base).await?;
                    let masked = self.mask_branch(b, &r.project_id, key, &res.parent, &made, res.mode, s).await?.unwrap_or_default();
                    anyhow::Ok((made, masked.columns.len(), masked.by_default))
                }
                .await;
                match made {
                    Ok((made, masked, by_default)) => {
                        self.said_masked_by_default(&r.id, key, by_default)?;
                        self.store.mask_base_ready(res.kind, &res.parent, &base, &made.r#ref)?;
                        self.store.log(&r.id, &format!("made {key}'s masked base {base}: {masked} column(s) masked once, for every preview masked so"))?;
                        made.r#ref
                    }
                    Err(e) => {
                        // Its half-made branch is found again by name next time, and masked
                        // again; meanwhile nobody waits on the claim.
                        self.store.release_mask_base(res.kind, &res.parent, &base)?;
                        self.store.log(&r.id, &self.mask_text(&r.id, &format!("couldn't make {key}'s masked base, so its branch is masked itself: {e:#}")).await?)?;
                        return Ok(None);
                    }
                }
            }
        };
        Ok(Some(base))
    }

    /// Delete `kind:parent`'s masked bases that aren't the one to branch from any more and that
    /// no branch comes from (best effort: one still in use waits for its last preview).
    pub(super) async fn drop_old_mask_bases(&self, b: &Arc<dyn Brancher>, kind: Kind, parent: &str) {
        if !b.branches_from_base() {
            return;
        }
        let fresh_since = self.store.now_ms().unwrap_or(0) - self.cfg.mask_base_for.as_millis() as i64;
        for (name, base) in self.store.old_mask_bases(kind, parent, fresh_since).unwrap_or_default() {
            if matches!(b.children(parent, &base).await, Ok(0)) && b.delete(parent, &base, &name).await.is_ok() {
                let _ = self.store.drop_mask_base(kind, parent, &name);
            }
        }
    }

    /// Branch `parent` (`key` is `kind:parent`) as `name` in `mode`: a [`Mode::Subset`] holds
    /// its structure and the rows `s`'s subset rules choose, every other mode is the product's
    /// own branch. Not masked yet: [`Self::finish_branch`] is.
    async fn make_branch(&self, b: &Arc<dyn Brancher>, s: &Settings, key: &str, parent: &str, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        if mode == Mode::Subset {
            let rules = s.subset.get(key).cloned().unwrap_or_default();
            return b.subset(parent, name, &rules, s.relations_of(key)).await.map_err(|e| anyhow::anyhow!("making {key}'s subset: {e:#}"));
        }
        b.branch(parent, name, mode).await.map_err(|e| anyhow::anyhow!("branching {key}: {e:#}"))
    }

    /// A branch just made by [`Self::make_branch`] brought to what nothing but masked data is:
    /// masked by `project`'s rules ([`Self::mask_branch`]), then, a subset, settled (what the
    /// product derives from rows made from the masked rows only). What was masked (`None`: the
    /// rules mask nothing there), for its caller's bookkeeping.
    #[allow(clippy::too_many_arguments)]
    async fn finish_branch(&self, b: &Arc<dyn Brancher>, project: &str, key: &str, parent: &str, made: &Branched, mode: Mode, s: &Settings) -> anyhow::Result<Option<Masked>> {
        let masked = self.mask_branch(b, project, key, parent, made, mode, s).await?;
        if mode == Mode::Subset {
            b.settle(parent, &made.r#ref).await.map_err(|e| anyhow::anyhow!("settling {key}'s subset: {e:#}"))?;
        }
        Ok(masked)
    }

    /// Mask `branch` of `key` (`kind:parent`, made in `mode`) by `project`'s rules `s`: what
    /// [`Self::effective_masks`] says (the rules but `keep`, and what's masked by default; failing
    /// closed when the branch's columns can't be read), under the project's salt. What the
    /// parent itself hides is hidden wherever that would show more, or says nothing of the column
    /// ([`Brancher::hide_as_parent`]): no branch shows more than what it comes from. `None` where
    /// the branch isn't masked ([`Settings::masks`]: a product that can't, or structure only with
    /// no rules); a branch with rows is masked by default with no rules at all.
    #[allow(clippy::too_many_arguments)]
    async fn mask_branch(&self, b: &Arc<dyn Brancher>, project: &str, key: &str, parent: &str, branch: &Branched, mode: Mode, s: &Settings) -> anyhow::Result<Option<Masked>> {
        let kind = Kind::parse(key.split_once(':').map_or(key, |(k, _)| k))?;
        if !s.masks(kind, parent, mode) {
            return Ok(None);
        }
        let rules = s.masking.get(key).cloned().unwrap_or_default();
        let (mut cols, by_default) = self.effective_masks(b, kind, parent, (&branch.r#ref, branch.kept.as_deref()), &rules).await?;
        let columns = cols.keys().cloned().collect();
        let mut kept = b.hide_as_parent(parent, &mut cols).await.map_err(|e| anyhow::anyhow!("{key}: its own masks couldn't be read, so nothing is handed over: {e:#}"))?;
        kept.retain(|c| s.masking.get(key).is_some_and(|m| m.contains_key(c)));
        if !cols.is_empty() {
            let salt = self.store.mask_salt(project)?;
            b.mask(parent, &branch.r#ref, branch.kept.as_deref(), &cols, s.relations_of(key), &salt).await.map_err(|e| anyhow::anyhow!("masking {key}: {e:#}"))?;
        }
        Ok(Some(Masked { columns, by_default, kept }))
    }

    /// A branch of `project`'s `kind` parent `parent`, named `name`, made in `mode` and masked
    /// exactly as a preview's is (docs/previews.md, "Masked columns"): branched, masked by the
    /// project's rules for `kind:parent` (but `keep`) and every column that looks like people's
    /// data with no rule, with no rules at all too (failing closed when the branch's columns
    /// can't be read in time), under
    /// the project's salt, then, a [`Mode::Subset`], settled. roll apps' lasting environments
    /// branch the project's databases through this.
    ///
    /// Callers must start no code on the branch and hand out no credential for it until this
    /// returns `Ok`: until then it may hold the parent's data in the clear. On any failure the
    /// branch is deleted before the error returns (its error says if that failed too), and the
    /// error never holds the branch's credentials. A change of the project's rules means
    /// calling this again on a fresh branch, never masking a branch in place: code that ran on
    /// it may have left what a rewrite would run. The answer says what was masked (names only)
    /// and the rules' digest it was masked by ([`Self::mask_digest`] then): once `mask_digest`
    /// says otherwise, that's due.
    pub async fn masked_branch(&self, project: &str, kind: Kind, parent: &str, name: &str, mode: Mode) -> anyhow::Result<MaskedBranch> {
        let b = self.brancher(kind)?.clone();
        let s = self.store.settings(project)?;
        let key = format!("{}:{parent}", kind.as_str());
        let digest = rules_digest(&s, &key);
        let made = match self.make_branch(&b, &s, &key, parent, name, mode).await {
            Ok(made) => made,
            Err(e) => {
                // Half made (a subset half copied) holds the parent's rows in the clear: gone too.
                let gone = match b.find(parent, name).await {
                    Ok(Some(left)) if left != parent => b.delete(parent, &left, name).await,
                    Ok(_) => Ok(()),
                    Err(f) => Err(f),
                };
                return Err(match gone {
                    Ok(()) => e,
                    Err(d) => anyhow::anyhow!("{e:#}; and what it may have left of {name} couldn't be deleted: {d:#}"),
                });
            }
        };
        let e = match self.finish_branch(&b, project, &key, parent, &made, mode, &s).await {
            Ok(masked) => {
                let Masked { columns: masked, by_default, kept: masks_kept } = masked.unwrap_or_default();
                let by_default = by_default.into_iter().map(|(c, _)| c).collect();
                return Ok(MaskedBranch { branched: made, masked, by_default, masks_kept, digest });
            }
            Err(e) => e,
        };
        // Never handed over unmasked: the branch goes (its credentials first, where they outlive
        // it), and its credentials leave the error.
        let hide: Vec<String> = made.kept.iter().cloned().collect();
        let hidden = |e: &anyhow::Error| code_control::ci::mask(&format!("{e:#}"), &hide);
        let why = hidden(&e);
        let gone = async {
            anyhow::ensure!(made.r#ref != parent, "it's its parent");
            b.retire(parent, &made.r#ref, made.kept.as_deref()).await?;
            b.delete(parent, &made.r#ref, name).await
        }
        .await;
        match gone {
            Ok(()) => anyhow::bail!("{why} (the branch {} was deleted)", made.r#ref),
            Err(d) => anyhow::bail!("{why}; and the branch {} couldn't be deleted: {}", made.r#ref, hidden(&d)),
        }
    }

    /// The digest of what decides how a branch of `project`'s `kind` parent `parent` is masked
    /// (and, a subset, which rows it holds): the project's rules for it (but what `keep` hands
    /// over too), whether it's masked by default with no rules ([`Settings::masks`], under the
    /// project's data mode for it, `resources`), its subset's rules where that mode is `subset`,
    /// and its relations. The one previews' own branches are made again by when it moves
    /// ([`rules_digest`]); [`MaskedBranch::digest`] is this as a branch was masked. A settings
    /// read and a hash: no product is asked. Empty: nothing masks such a branch.
    pub fn mask_digest(&self, project: &str, kind: Kind, parent: &str) -> anyhow::Result<String> {
        let s = self.store.settings(project)?;
        Ok(rules_digest(&s, &format!("{}:{parent}", kind.as_str())))
    }

    /// A preview's mask of `key` with its bookkeeping: [`Self::mask_branch`] on `branch` (its
    /// credentials as the preview keeps them), then [`Self::said_masked`].
    pub(super) async fn mask(&self, id: &str, b: &Arc<dyn Brancher>, key: &str, branch: &str, s: &Settings) -> anyhow::Result<()> {
        let (kind, parent) = key.split_once(':').unwrap_or((key, ""));
        let kind = Kind::parse(kind)?;
        let res = self.store.resources(id)?.into_iter().find(|x| x.kind == kind && x.parent == parent);
        let (kept, mode) = res.map_or((None, Mode::Branch), |x| (x.kept, x.mode));
        let project = self.store.row(id)?.project_id;
        let masked = self.mask_branch(b, &project, key, parent, &Branched { r#ref: branch.to_string(), kept }, mode, s).await?;
        self.said_masked(id, key, s, masked)
    }

    /// What a preview's branch of `key` was masked with, said on the preview: its activity, what
    /// was masked by default, and the rules' digest (masked by these rules).
    fn said_masked(&self, id: &str, key: &str, s: &Settings, masked: Option<Masked>) -> anyhow::Result<()> {
        let (kind, parent) = key.split_once(':').unwrap_or((key, ""));
        let kind = Kind::parse(kind)?;
        if let Some(m) = masked {
            self.said_masks_kept(id, key, m.kept)?;
            if !m.columns.is_empty() {
                self.store.log(id, &format!("masked {} column(s) of {key}", m.columns.len()))?;
            }
            self.said_masked_by_default(id, key, m.by_default)?;
        }
        self.store.set_mask_digest(id, kind, parent, &rules_digest(s, key))?;
        Ok(())
    }

    /// The masks a branch of `kind:parent` gets under its rules `rules`: the rules (but `keep`),
    /// and every column (a NoSQL table's outside its keys, a search index's field) of the parent
    /// that looks like people's data ([`crate::mask::suggest`]) and has no rule, with the rule
    /// suggested for it: masked until someone says otherwise (Tonic flags new sensitive columns,
    /// Neosync needs a rule for each), so a column production gains doesn't reach a preview in
    /// the clear. With no rules at all too: a project that never wrote one gets them, as one that
    /// did (only `keep` hands a column over as it is). Second, those masked by default: (column,
    /// why). The columns are
    /// read on `at` (a branch just made from the parent, and its `kept`), so a parent that sleeps
    /// isn't woken; ones that can't be read (or not within [`SUGGEST_READ_FOR`]) fail it, as
    /// Neosync's and Tonic's do: what's masked by default isn't known, so nothing is handed over.
    /// So do more columns than are read ([`crate::mask::SUGGEST_COLUMNS_MAX`]: the rest would go
    /// unread, and over in the clear), and one that looks like people's data under a name with a
    /// dot ([`crate::mask::Column::dotted`]: no mask can name it).
    pub(super) async fn effective_masks(&self, b: &Arc<dyn Brancher>, kind: Kind, parent: &str, at: (&str, Option<&str>), rules: &BTreeMap<String, String>) -> anyhow::Result<(BTreeMap<String, String>, Vec<(String, String)>)> {
        let mut cols: BTreeMap<String, String> = rules.iter().filter(|(_, r)| r.trim() != crate::mask::KEEP).map(|(c, r)| (c.clone(), r.clone())).collect();
        let mut by_default = Vec::new();
        if !matches!(kind, Kind::Postgres | Kind::Nosql | Kind::Search) {
            return Ok((cols, by_default));
        }
        let max = crate::mask::SUGGEST_COLUMNS_MAX;
        // One past the most read, to know whether any went unread.
        let columns = match tokio::time::timeout(SUGGEST_READ_FOR, b.branch_columns(parent, at.0, at.1, max + 1)).await {
            Ok(Ok(columns)) => columns,
            Ok(Err(e)) => anyhow::bail!("{}:{parent}: its columns couldn't be read, so what's masked by default isn't known and nothing is handed over: {e:#}", kind.as_str()),
            Err(_) => anyhow::bail!("{}:{parent}: its columns weren't read within {} s, so what's masked by default isn't known and nothing is handed over", kind.as_str(), SUGGEST_READ_FOR.as_secs()),
        };
        anyhow::ensure!(
            columns.len() <= max,
            "{}:{parent}: it has more than {max} columns, the most read, so what's masked by default isn't known and nothing is handed over",
            kind.as_str()
        );
        let dotted: Vec<&str> = columns.iter().filter(|c| c.dotted && crate::mask::suggest(kind, c).is_some()).map(|c| c.path.as_str()).collect();
        anyhow::ensure!(
            dotted.is_empty(),
            "{}:{parent}: {} column(s) that look like people's data have a dot in a name, which no mask can name, so nothing is handed over: {} (each dot in a name shown as _; rename them)",
            kind.as_str(),
            dotted.len(),
            dotted.join(", ")
        );
        // A Postgres column with a rule for a path inside its JSON has its rules.
        let named = |path: &str| if kind == Kind::Postgres { crate::mask::names_column(rules, path) } else { rules.contains_key(path) };
        for c in columns.iter().filter(|c| !c.dotted && !named(&c.path)) {
            if let Some(sg) = crate::mask::suggest(kind, c) {
                by_default.push((c.path.clone(), sg.why.to_string()));
                cols.insert(c.path.clone(), sg.rule);
            }
        }
        Ok((cols, by_default))
    }

    /// The columns of `key` that hide more than the rules, as their database does, kept for the sheet and said once.
    fn said_masks_kept(&self, id: &str, key: &str, kept: Vec<String>) -> anyhow::Result<()> {
        let mut all: Vec<crate::MaskKept> = self.store.runtime_fact(id, "masks_kept")?.unwrap_or_default();
        if kept.is_empty() && all.iter().all(|m| m.resource != key) {
            return Ok(());
        }
        all.retain(|m| m.resource != key);
        if !kept.is_empty() {
            self.store.log(id, &format!("{key}: {KEPT_MASKS}: {}", kept.join(", ")))?;
        }
        all.extend(kept.into_iter().map(|column| crate::MaskKept { resource: key.to_string(), column }));
        self.store.set_runtime_fact(id, "masks_kept", Some(&all))?;
        Ok(())
    }

    /// What a branch of `key` was masked with by default, kept for the sheet and said once.
    fn said_masked_by_default(&self, id: &str, key: &str, by_default: Vec<(String, String)>) -> anyhow::Result<()> {
        let mut all: Vec<crate::MaskedByDefault> = self.store.runtime_fact(id, "masked_by_default")?.unwrap_or_default();
        all.retain(|m: &crate::MaskedByDefault| m.resource != key);
        if !by_default.is_empty() {
            let names: Vec<&str> = by_default.iter().map(|(c, _)| c.as_str()).collect();
            self.store.log(id, &format!("{key}: masked by default, as they look like people's data: {} (a rule, or keep, says otherwise)", names.join(", ")))?;
        }
        all.extend(by_default.into_iter().map(|(column, why)| crate::MaskedByDefault { resource: key.to_string(), column, why }));
        self.store.set_runtime_fact(id, "masked_by_default", Some(&all))?;
        Ok(())
    }

    /// The variables every service of the preview gets for its branches.
    pub(super) async fn resource_env(&self, id: &str) -> anyhow::Result<Vec<(String, String)>> {
        self.resource_env_at(id, None).await
    }

    pub(super) async fn resource_env_at(&self, id: &str, at: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let mut seen: BTreeMap<Kind, usize> = BTreeMap::new();
        let mut env = Vec::new();
        for (kind, parent, vars) in self.branch_vars_at(id, at).await? {
            // An outside provider's Postgres and roll's go by the same names: one `DATABASE_URL`
            // (the outside one's, listed first), the others suffixed.
            let n = seen.entry(if kind.is_postgres() { Kind::Postgres } else { kind }).or_default();
            let suffix = (*n > 0).then(|| env_suffix(&parent));
            *n += 1;
            // With the names a roll secrets link to the parent would hand out, so the parent's
            // values under them don't survive the secrets layer (`names::with_standard`).
            for (k, v) in suffixed(crate::names::with_standard(kind, vars), suffix.as_deref()) {
                set(&mut env, &k, v);
            }
        }
        Ok(env)
    }

    /// Every branch's own variables, unprefixed, with its kind and parent.
    pub(super) async fn branch_vars(&self, id: &str) -> anyhow::Result<Vec<crate::ports::BranchVars>> {
        self.branch_vars_at(id, None).await
    }

    /// [`Self::branch_vars`] for an earlier push of `at` (a revision): its own copy of a branch
    /// where one was kept ([`Self::snapshot_for_earlier`]), else the preview's.
    pub(super) async fn branch_vars_at(&self, id: &str, at: Option<&str>) -> anyhow::Result<Vec<crate::ports::BranchVars>> {
        let kept = match at {
            Some(_) => self.store.pinned_data(id)?,
            None => Vec::new(),
        };
        let mut out = Vec::new();
        for res in self.store.resources(id)? {
            let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { continue };
            let own = kept.iter().find(|d| Some(d.revision.as_str()) == at && d.kind == res.kind && d.parent == res.parent);
            let (branch, creds) = match own {
                Some(d) => (&d.r#ref, d.kept.as_deref()),
                None => (branch, res.kept.as_deref()),
            };
            let vars = b.connect(&res.parent, branch, creds).await.map_err(|e| anyhow::anyhow!("connecting to the {} branch: {e:#}", res.kind.as_str()))?;
            out.push((res.kind, res.parent.clone(), vars));
        }
        Ok(out)
    }

    /// The data as the head its services ran left it, kept for that head's earlier push before
    /// the next head's seed or release changes it: a copy-on-write branch of each branch whose
    /// product can branch one ([`crate::ports::Brancher::snapshot`]), so old code never runs on
    /// what a newer migration made of its data. Only where the head will be kept (a trusted
    /// change's own services: on the runtime, `env` connects there; on roll apps, the build is
    /// started again with the copy's variables), once a head.
    async fn snapshot_for_earlier(&self, r: &Row) -> anyhow::Result<bool> {
        if !r.trusted {
            return Ok(false);
        }
        let olds: std::collections::BTreeSet<String> = self.store.services(&r.id)?.into_iter().filter(|s| s.repo == r.repo).filter_map(|s| s.deployed).filter(|d| !d.is_empty() && d != r.build()).collect();
        if olds.is_empty() {
            return Ok(false);
        }
        let kept = self.store.pinned_data(&r.id)?;
        let name = branch_name(&r.id);
        let resources = self.store.resources(&r.id)?;
        let mut took = false;
        for old in &olds {
            // Every product's copy at once (they're independent; a stream's waits for its tail to
            // reach object storage): the push waits for the slowest, not their sum.
            let jobs = resources.iter().filter_map(|res| {
                let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { return None };
                if kept.iter().any(|d| &d.revision == old && d.kind == res.kind && d.parent == res.parent) {
                    return None;
                }
                let snap = format!("{name}-{}", crate::label_part(old.strip_prefix("cs_").unwrap_or(old), 10));
                Some(async move { (res, branch, b.snapshot(&res.parent, branch, &snap).await, snap) })
            });
            // Each copy made is recorded. One that fails doesn't hold the push up (the copies are
            // for the earlier push, not this head): it's said, and that push shares the preview's
            // data for that product (its `own_data` names only the ones it has).
            for (res, branch, made, snap) in futures::future::join_all(jobs).await {
                let key = format!("{}:{}", res.kind.as_str(), res.parent);
                match made {
                    Ok(Some(made)) => {
                        took = true;
                        self.store.add_pinned_data(&r.id, &crate::store::PinnedData { revision: old.clone(), kind: res.kind, parent: res.parent.clone(), name: snap, r#ref: made.r#ref, kept: made.kept, source: branch.clone() })?;
                        self.store.log(&r.id, &format!("kept {key}'s data as {} left it, for its earlier push", short(old)))?;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!(preview = %r.id, error = %e, "previews: keeping {key}'s data for its earlier push");
                        self.store.log(&r.id, &format!("couldn't keep {key}'s data as {} left it: its earlier push shares the preview's ({e:#})", short(old)))?;
                    }
                }
            }
        }
        Ok(took)
    }

    /// [`Self::drop_pinned_data`] where nothing depends on it going now (copies no push uses
    /// any more): a failure is said and doesn't hold the push up. The copy stays recorded, so
    /// the next eviction or the preview's teardown deletes it. A reset, changed masks and the
    /// teardown use the strict one: a copy masked by older rules must never stay reachable.
    pub(super) async fn drop_pinned_data_or_say(&self, id: &str, which: impl Fn(&crate::store::PinnedData) -> bool) -> anyhow::Result<()> {
        if let Err(e) = self.drop_pinned_data(id, which).await {
            warn!(preview = %id, error = %e, "previews: deleting an earlier push's copy");
            self.store.log(id, &format!("couldn't delete an earlier push's copy of its data yet: tried again later ({e:#})"))?;
        }
        Ok(())
    }

    /// Delete the earlier pushes' data `which` picks (the branch first, then its record, so a
    /// failure leaves nothing unrecorded).
    async fn drop_pinned_data(&self, id: &str, which: impl Fn(&crate::store::PinnedData) -> bool) -> anyhow::Result<()> {
        for d in self.store.pinned_data(id)?.into_iter().filter(|d| which(d)) {
            if let Ok(b) = self.brancher(d.kind) {
                b.delete_snapshot(&d.parent, &d.source, &d.r#ref, d.kept.as_deref(), &d.name).await.map_err(|e| anyhow::anyhow!("deleting an earlier push's copy of {}:{}: {e:#}", d.kind.as_str(), d.parent))?;
            }
            self.store.drop_pinned_data(id, &d)?;
            // A roll apps earlier push started on this copy can't fall back to the preview's
            // data (its variables are its own): it goes with it.
            if !self.store.pinned_data(id)?.iter().any(|x| x.revision == d.revision) {
                self.store.unpin_builds(id, &d.revision)?;
            }
        }
        Ok(())
    }

    pub(super) async fn delete_branch(&self, id: &str, res: &ResourceRow, name: &str) -> anyhow::Result<()> {
        // No ref recorded: a branch made just before a crash (or a timeout) may still exist under
        // the preview's name. Find it, so nothing outlives the preview.
        let found;
        let branch = match &res.r#ref {
            Some(b) => b,
            None => match self.brancher(res.kind) {
                Ok(b) => match b.find(&res.parent, name).await? {
                    Some(f) => {
                        found = f;
                        &found
                    }
                    None => return Ok(()),
                },
                Err(_) => return Ok(()),
            },
        };
        // A branch must never be its parent: refuse rather than delete production.
        if branch == &res.parent {
            anyhow::bail!("refusing to delete {} {branch}: it's the preview's parent", res.kind.as_str());
        }
        self.store.set_resource(id, res.kind, &res.parent, |x| x.state = ResourceState::Deleting)?;
        self.brancher(res.kind)?.retire(&res.parent, branch, res.kept.as_deref()).await.map_err(|e| anyhow::anyhow!("revoking what the {} branch {branch} handed out: {e:#}", res.kind.as_str()))?;
        self.brancher(res.kind)?.delete(&res.parent, branch, name).await.map_err(|e| anyhow::anyhow!("deleting the {} branch {branch}: {e:#}", res.kind.as_str()))?;
        self.store.log(id, &format!("deleted the {} branch {branch}", res.kind.as_str()))?;
        // Its seeded base, then its masked base, may have had it as its last branch.
        if let Ok(r) = self.store.row(id) {
            self.drop_old_seed_bases(Some(&r.project_id)).await;
        }
        let b = self.brancher(res.kind)?.clone();
        self.drop_old_mask_bases(&b, res.kind, &res.parent).await;
        Ok(())
    }

    /// Delete a preview: services, secrets, branches, then the row. Each step is idempotent.
    pub(super) async fn teardown(&self, r: &Row) -> anyhow::Result<()> {
        if r.state != State::Deleting {
            let row = self.store.update(&r.id, |row| row.state = State::Deleting)?;
            self.report(row).await;
        }
        // The project's teardown, once, at a head the preview ran, while what it made is still
        // there. A failure is logged and the preview goes regardless (Heroku's `pr-predestroy`).
        if let Some(head) = self.store.ran_head(&r.id)? {
            let rules = match self.store.settings(&r.project_id) {
                // It goes all the same, saying what wasn't done.
                Err(crate::Error::RulesUnread { .. }) => {
                    let e = "its project's preview rules can't be read, so a teardown job they name didn't run";
                    warn!(preview = %r.id, "previews: {e}");
                    self.store.log(&r.id, e)?;
                    self.store.set_teardown_error(&r.id, e)?;
                    None
                }
                read => Some(read?),
            };
            if let Some(s) = rules && let Some(job) = &s.teardown {
                let at = Row { runs: Some(head), ..r.clone() };
                let ran = async {
                    let vars = self.preview_vars(&at, &s).await?;
                    self.run_job(&at, &s, &vars, "teardown", job).await
                };
                if let Err(e) = ran.await {
                    let e = format!("{e:#}");
                    warn!(preview = %r.id, error = %e, "previews: the teardown failed");
                    self.store.log(&r.id, &e)?;
                    self.store.set_teardown_error(&r.id, &e)?;
                }
            }
            self.store.set_ran_head(&r.id, None)?;
        }
        // Its shells end with it, and its traces go.
        self.close_shells_of(&r.id);
        self.forget_traces(&r.id);
        for p in self.store.pinned(&r.id)? {
            let name = format!("{}@{}", p.service, p.revision);
            self.apps.remove(&r.id, &name).await.map_err(|e| anyhow::anyhow!("removing {name}: {e:#}"))?;
        }
        self.drop_pinned_data(&r.id, |_| true).await?;
        self.drop_points(&r.id, |_| true).await?;
        for svc in self.store.services(&r.id)? {
            self.apps.remove(&r.id, &svc.name).await.map_err(|e| anyhow::anyhow!("removing {}: {e:#}", svc.name))?;
            self.store.drop_service(&r.id, &svc.name)?;
        }
        self.secrets.delete(&r.project_id, &env_name(&r.id)).await.map_err(|e| anyhow::anyhow!("secrets: {e:#}"))?;
        // Its placeholders and interception CAs end with it, not at their expiry.
        if let Some(i) = self.intercepts.get().cloned() {
            let id = r.id.clone();
            tokio::task::spawn_blocking(move || i.end(&id)).await?.map_err(|e| anyhow::anyhow!("ending its interception: {e:#}"))?;
        }
        // Copies a replay of its writes or its flows' run left (a crash before they went), by their
        // names.
        self.clear_flow_copies(r).await?;
        if r.change_id.is_some() {
            let main = self.main_preview(r).await?;
            self.clear_replay_copies(r, main.as_ref()).await?;
        }
        let name = branch_name(&r.id);
        for res in self.store.resources(&r.id)? {
            self.delete_branch(&r.id, &res, &name).await?;
            self.store.drop_resource(&r.id, res.kind, &res.parent)?;
        }
        let view = self.store.preview(&r.id)?;
        // The change hears it went, and how its teardown failed if it did.
        let teardown = self.store.teardown_error(&r.id)?;
        self.source.forget(&view, teardown.as_deref()).await;
        // A Git URL service's pull request too, unless another project's preview of it speaks
        // now (it carries the comment on; saying this one went could land after it).
        let hands_over = matches!(self.refresh_voice(r), Ok((_, false)));
        if !hands_over && let Ok(s) = self.store.settings_to_show(&r.project_id) {
            self.report_on_git(&view, &s, Some(teardown.as_deref())).await;
        }
        // What it cost this month stays counted against the project's budget.
        self.store.add_spend(&r.project_id, crate::store::month_start(self.store.now_ms()?), view.cost.month_to_date_usd)?;
        self.store.remove(&r.id)?;
        if let Some(c) = self.cluster.get() {
            c.retire(&preview_key(&r.id));
        }
        self.usage_read.lock().remove(&r.id);
        self.converged_at.lock().remove(&r.id);
        self.secrets_told.lock().remove(&r.id);
        self.egress_told.lock().remove(&r.id);
        self.git_reporting.lock().remove(&r.id);
        self.budget_turns.lock().remove(&r.id);
        self.forget_masks(&r.id);
        info!(preview = %r.id, "previews: deleted");
        Ok(())
    }

    pub(super) async fn report(&self, row: Row) {
        let Ok(s) = self.store.settings_to_show(&row.project_id) else { return };
        // Who speaks for a Git URL service's branch as of now: another project's preview of it
        // stays on its own sheet (`report_on_git`).
        let _ = self.refresh_voice(&row);
        // Up at a head: the people named to sign off are asked there, before it's said.
        self.ask_sign_off(&row, &s).await;
        if let Ok(mut p) = self.store.view(row) {
            // A review kept from where a browser ran (the deployment's runtime changed since) is
            // required of no change where none runs now: no new head could be compared. Where the
            // project's own previews are compared it still is of a fork's that isn't (its code
            // held to roll's products, which a browser task never loads): the project's rule
            // holds it, as `rules_held` tells roll code, never where its author's code runs.
            if p.visual_review.as_ref().is_some_and(|v| v.required)
                && let Ok(can) = self.apps.can(&p.project).await
                && !s.browser_for(&can, true)
                && let Some(v) = p.visual_review.as_mut()
            {
                v.required = false;
            }
            // A visual change waiting for review is an event for followers, once a head (the
            // review is worked out as the preview is shown, so here, where every change of it is
            // reported).
            if p.visual_review.as_ref().is_some_and(|v| v.state == crate::VisualState::Changed) {
                let _ = self.store.emit_once(&p.id, "visual_change", &p.head);
            }
            // The open notes, newest first (a few), for the pull request's comment.
            if p.change.is_some() {
                let mut notes = match self.open_notes(&p.id).await {
                    Ok(n) => n,
                    // Never "no open notes" to a rule that gates on them: the next report says.
                    Err(e) if s.notes != crate::settings::NotesRule::Off => {
                        tracing::warn!(preview = %p.id, error = %e, "previews: reading its open notes");
                        return;
                    }
                    Err(_) => Vec::new(),
                };
                // A fork's preview's notes are outside text whoever left them, as a guest's are.
                let outside = notes.iter().filter(|n| n.outside || !p.trusted).count();
                p.open_notes = Some((notes.len() as u32, outside as u32));
                notes.reverse();
                notes.truncate(10);
                p.note_links = notes.into_iter().map(|n| {
                    // Not a picture someone outside the team sent of their own (a pull request shows no
                    // image of theirs, as their words have none).
                    let link = if n.crop && !(n.crop_own && n.outside) { self.store.note_crop_link(&p.id, &n.id).ok().flatten() } else { None };
                    (n, link)
                }).collect();
            }
            self.source.report(&p, &s).await;
            self.report_on_git(&p, &s, None).await;
        }
    }

    /// A Git URL service's preview on its repository (Vercel's status and comment): the
    /// `roll/preview` status on its head and, for a pull request's, the comment edited in place,
    /// each posted only when it changed (what was posted is kept, so a restart posts nothing new).
    /// `deleted`: the preview went (its comment says so). Best effort: a failure is logged and
    /// tried at the next report.
    pub(super) async fn report_on_git(&self, p: &Preview, s: &crate::Settings, deleted: Option<Option<&str>>) {
        let (Some(gr), Some(service)) = (self.git_report.get(), p.repo.strip_prefix("git:")) else { return };
        // Another project speaks for the service: its own preview posts (and says it went).
        if p.reported_by.is_some() {
            return;
        }
        // One report at a time per preview (what's posted, and the comment's id, read and kept
        // in turn).
        let turn = self.git_reporting.lock().entry(p.id.clone()).or_default().clone();
        let _turn = turn.lock().await;
        // Only a project that stands for the service speaks for it on its repository (anyone may
        // put any service on their own canvas: `Workspace::trusts`).
        let stands = self.workspace.get(roll_workspace::Scope::All, &p.project).is_ok_and(|project| self.workspace.trusts(&project, roll_workspace::Kind::Service, service));
        if !stands {
            return;
        }
        let Some(mut body) = self.source.git_report_body(p, s, deleted) else { return };
        // A fork's pull request waits for a writer in roll's sheet (not roll code's
        // `approve-run`), and nothing of it is linked: it hasn't run.
        if deleted.is_none() && p.state == State::AwaitingApproval {
            body.description = "Waiting for a writer to approve running this fork (Approve and run, in roll)".into();
            body.target_url = None;
        }
        let Ok((last_status, comment_id, last_hash)) = self.store.git_report(&p.id) else { return };
        // The project's own switches, as for a roll code change's (`github.status`, `.comment`).
        if let Some(state) = body.state.as_ref().filter(|_| s.github.status) {
            let key = format!("{}:{state}:{}", p.head, body.description);
            if last_status.as_deref() != Some(key.as_str()) {
                match gr.status(service, &p.head, state, &body.description, body.target_url.as_deref()).await {
                    Ok(true) => {
                        let _ = self.store.set_git_report(&p.id, Some(&key), None);
                    }
                    Ok(false) => return,
                    Err(e) => tracing::warn!(preview = %p.id, error = %e, "previews: a Git URL preview's status"),
                }
            }
        }
        let Ok(Some(pull)) = self.store.git_pull(&p.id) else { return };
        // Rules that can't be read post nothing new, but a comment that's there goes on saying how
        // the preview is, and that it went.
        let edits = || comment_id.is_some() && matches!(self.store.settings(&p.project), Err(crate::Error::RulesUnread { .. }));
        if !s.github.comment && !edits() {
            return;
        }
        // Its repository, as roll apps named it in the pull request's page: the comment's number
        // and id are that repository's, whatever the service is connected to later.
        let Some(repo) = pull_repo(&pull.url) else { return };
        let hash = format!("{:016x}", body.comment.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, x| (h ^ x as u64).wrapping_mul(0x0100_0000_01b3)));
        if last_hash.as_deref() == Some(hash.as_str()) {
            return;
        }
        // The pull request's comment, whichever project's preview posted it: one per pull request.
        let comment_id = comment_id.or_else(|| self.store.pull_comment(service, &repo, pull.number).ok().flatten());
        match gr.comment(service, &repo, pull.number as u64, &body.comment, comment_id.map(|i| i as u64)).await {
            Ok(Some(id)) => {
                let _ = self.store.set_git_report(&p.id, None, Some((id as i64, &hash)));
                let _ = self.store.set_pull_comment(service, &repo, pull.number, id as i64);
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(preview = %p.id, error = %e, "previews: a Git URL preview's pull request comment"),
        }
    }

}

impl Engine {
    /// The project roll code's `POST …/preview` makes a change's preview in, as `(id, name)`: of
    /// the projects with previews on that stand for `kind r#ref` (`Workspace::trusts`), the one
    /// that has had it on its canvas longest, then by id. One whose rules can't be read is
    /// neither on nor off: it still speaks, and making the preview says why it can't (never another
    /// project's preview, or a plain one by no rules, in its place).
    pub fn speaker(&self, kind: roll_workspace::Kind, r#ref: &str) -> Option<(String, String)> {
        self.workspace
            .projects_of(kind.as_str(), r#ref)
            .ok()?
            .iter()
            .filter_map(|id| self.workspace.get(roll_workspace::Scope::All, id).ok())
            .filter(|p| self.workspace.trusts(p, kind, r#ref) && self.store.settings(&p.id).map_or(true, |s| s.enabled))
            .filter_map(|p| p.resources.iter().find(|x| x.kind == kind && x.r#ref == r#ref).map(|x| (x.added_at, p.id.clone(), p.name.clone())))
            .min()
            .map(|(_, id, name)| (id, name))
    }

    /// Keeps `row`'s [`crate::Preview::reported_by`] up to date: `(changed, it speaks)`. With no
    /// speaker at all (its project's previews just turned off) it speaks for itself. Only a Git
    /// URL service's previews can be quiet: each project with the service on its canvas has its
    /// own preview of a branch, where a change has one preview (made by its repo's speaker).
    /// An error (the workspace or the store unread) changes nothing: the voice stored stays.
    pub(super) fn refresh_voice(&self, row: &Row) -> anyhow::Result<(bool, bool)> {
        let Some(svc) = row.repo.strip_prefix("git:") else { return Ok((false, true)) };
        // Of the projects with an active preview of this branch (each stands for the service, or
        // its preview would be gone), the one that has had the service on its canvas longest:
        // a project whose rules skip the branch has no preview, so it never silences one that does.
        let mut speaker: Option<(i64, String, String)> = None;
        let mut operators = false;
        for r in self.store.branch_rows(&row.repo, row.branch.as_deref())? {
            let p = self.workspace.get(roll_workspace::Scope::All, &r.project_id)?;
            if r.id == row.id {
                operators = p.owner.is_empty();
            }
            let Some(added) = p.resources.iter().find(|x| x.kind == roll_workspace::Kind::Service && x.r#ref == svc).map(|x| x.added_at) else { continue };
            let key = (added, p.id.clone(), p.name.clone());
            if speaker.as_ref().is_none_or(|s| key < *s) {
                speaker = Some(key);
            }
        }
        // Named only on the operator's projects, which see every project: a person's project
        // never learns another owner's project's name (they're 404s to them).
        let by = speaker.filter(|(_, id, _)| *id != row.project_id).map(|(_, _, name)| if operators { name } else { "another project".into() });
        Ok((self.store.set_reported_by(&row.id, by.as_deref())?, by.is_none()))
    }
}

/// `owner/name` of a pull request's page (`https://<host>/<owner>/<name>/pull/<n>`).
fn pull_repo(url: &str) -> Option<String> {
    let path = url.split_once("://")?.1.split_once('/')?.1;
    let mut parts = path.split('/');
    let (owner, name, kind) = (parts.next()?, parts.next()?, parts.next()?);
    (kind == "pull" && !owner.is_empty() && !name.is_empty()).then(|| format!("{owner}/{name}"))
}

/// The stories a default branch's preview last ran for at a head (`stories_wanted`), so it takes
/// them once per set.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct StoriesWanted {
    pub head: String,
    pub ids: Vec<String>,
}
