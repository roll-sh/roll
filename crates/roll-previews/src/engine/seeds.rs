//! Seeded once, branched many (`seed.base`; Neon's and Supabase's seeded parents): the project's
//! seed run once into a seeded base of a preview's data, which every preview whose seed inputs
//! match branches copy-on-write instead of running it (docs/previews.md, "Seeded once, branched
//! many").

use super::*;
use crate::store::{SeedBaseRow, SeedBranch, SeedClaim};

/// How long past the seed's own timeout a converge holds its claim on making a seeded base (its
/// branches and secrets come first; a dead converge's claim lapses).
const SEED_BASE_MARGIN_MS: i64 = 15 * 60_000;
/// How soon a preview waiting for a seeded base another converge is making looks again.
const SEED_BASE_POLL_MS: i64 = 3_000;
/// The largest seed input read whole: a larger one counts as absent in the digest (a change to
/// it still seeds its own preview, by the paths it changes).
const SEED_INPUT_MAX: usize = 16 << 20;
/// The runtime fact a preview waiting for a seeded base keeps, so it says so once.
const SEED_BASE_WAIT: &str = "seed_base_wait";

/// Where a converge's fresh data comes from under `seed.base`.
pub(super) enum SeedPlan {
    /// The seed runs on the preview's own data, as without `seed.base`.
    Own,
    /// Every resource branched from the seeded base `name` (`kind:parent` → its branch there): no
    /// seed runs.
    From { name: String, refs: BTreeMap<String, String> },
    /// This converge makes the seeded base `name` (`claim` holds it until it's made): the
    /// preview's data is branched as without it, then the seed runs once on the base's branches
    /// (made from each one's `from`) at the default branch's `revision`.
    Make { claim: SeedClaimHeld, revision: String, branches: Vec<SeedBranch> },
    /// Another converge is making it: this one comes back.
    Wait,
}

/// A claim on making a seeded base, let go of if the converge ends before the base is made (a
/// failed seed, an early return), so the next preview makes it without waiting for it to lapse.
pub(super) struct SeedClaimHeld {
    store: Arc<Store>,
    project: String,
    pub name: String,
    made: bool,
}

impl Drop for SeedClaimHeld {
    fn drop(&mut self) {
        if !self.made
            && let Err(e) = self.store.release_seed_base(&self.project, &self.name)
        {
            warn!(base = %self.name, error = %e, "previews: letting go of a seeded base's claim (it lapses by itself)");
        }
    }
}

/// One thing that keeps `seed.base` from applying, or (a note) changes what its base is keyed by:
/// what [`Engine::seed_plan`] decides per preview, said for the project as it stands
/// ([`Engine::seed_base_check`]). `why` is the engine's own reason, `code` and what it's about
/// for a client's own words.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SeedBaseStop {
    pub code: &'static str,
    /// The data resource it's about (`kind:ref`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The repo whose previews it holds for (none: every preview of the project).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The seed input it's about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub why: String,
}

impl SeedBaseStop {
    fn new(code: &'static str, why: impl Into<String>) -> Self {
        SeedBaseStop { code, resource: None, repo: None, path: None, why: why.into() }
    }
    fn resource(mut self, key: &str) -> Self {
        self.resource = Some(key.into());
        self
    }
    fn repo(mut self, repo: &str) -> Self {
        self.repo = Some(repo.into());
        self
    }
    fn path(mut self, path: &str) -> Self {
        self.path = Some(path.into());
        self
    }
}

/// What `GET …/projects/{project}/seed-base` answers (docs/previews.md, "Seeded once, branched
/// many"): whether `seed.base` is set, what would keep the project's previews from branching from
/// a seeded base as its rules, its canvas and its repos stand now (`stops`), and what its base
/// would be keyed by that a person may not mean (`notes`). No stops says nothing is known to stop
/// it, never that a preview will use it: that's decided per preview ([`Engine::seed_plan`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SeedBaseCheck {
    pub on: bool,
    pub stops: Vec<SeedBaseStop>,
    pub notes: Vec<SeedBaseStop>,
    /// The project's repos and the default branch's head each was read at (`null`: none).
    pub repos: Vec<SeedBaseRepo>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SeedBaseRepo {
    pub repo: String,
    pub head: Option<String>,
}

/// How long the check reads one repo's seed inputs for.
const SEED_CHECK_READ_FOR: std::time::Duration = std::time::Duration::from_secs(10);

fn hash_field(h: &mut roll_crypto::sha2::Sha256, b: &[u8]) {
    use roll_crypto::sha2::Digest as _;
    h.update((b.len() as u64).to_be_bytes());
    h.update(b);
}

/// `roll.toml`'s `[preview]` section (its `[preview.*]` and `[[preview.services]]` tables too),
/// as written: what a seed that names no inputs is keyed by.
fn preview_section(text: &str) -> String {
    let mut inside = false;
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            let name = t.trim_start_matches('[').split(']').next().unwrap_or("").trim();
            inside = name == "preview" || name.starts_with("preview.");
        }
        if inside {
            out.push_str(t);
            out.push('\n');
        }
    }
    out
}

/// Why a default branch with no head keeps a repo's previews from a seeded base.
const NO_HEAD: &str = "the default branch's head isn't known here";

/// `data_at` keeps every preview from a seeded base: its data is as of another time.
fn seed_base_data_at_stop(s: &Settings) -> Option<SeedBaseStop> {
    s.data_at.is_some().then(|| SeedBaseStop::new("data_at", "its data is as of data_at"))
}

impl Engine {
    /// Why a preview's resource `kind:parent`, branched as `mode`, keeps it from a seeded base
    /// (`None`: it doesn't): a product whose branches can't come from a branch (or that isn't on
    /// this node), a structure-only or subset branch, or masks with masked bases off
    /// (`ROLL_PREVIEWS_MASK_BASE_HOURS=0`: there's no masked base to seed on).
    fn seed_base_resource_stop(&self, s: &Settings, kind: Kind, parent: &str, mode: Mode) -> Option<SeedBaseStop> {
        let key = format!("{}:{parent}", kind.as_str());
        if !self.brancher(kind).is_ok_and(|b| b.branches_from_base()) {
            return Some(SeedBaseStop::new("kind", format!("{key}'s branches can't be branched from a seeded base")).resource(&key));
        }
        if mode != Mode::Branch {
            return Some(SeedBaseStop::new("mode", format!("{key} is branched as {}, not in full", mode.as_str())).resource(&key));
        }
        if self.cfg.mask_base_for.is_zero() && s.masks(kind, parent, mode) {
            return Some(SeedBaseStop::new("no_masked_base", format!("{key} is masked and its masked base isn't there to seed on")).resource(&key));
        }
        None
    }

    /// What would keep `project_id`'s previews from branching from a seeded base, as its saved
    /// rules, its canvas and its repos' default branches stand now (`GET …/seed-base`): each
    /// decided as [`Self::seed_plan`] decides it for a preview of a trusted change. What only a
    /// preview decides (its head's seed inputs against the default branch's, data that isn't all
    /// fresh, a fork's own rules) isn't said: no stops is never "it will apply".
    pub async fn seed_base_check(&self, project_id: &str) -> crate::Result<SeedBaseCheck> {
        let project = self.workspace_project(project_id)?;
        let s = self.store.settings(project_id)?;
        let off = |stop: SeedBaseStop| Ok(SeedBaseCheck { on: false, stops: vec![stop], notes: Vec::new(), repos: Vec::new() });
        let Some(seed) = s.seed.as_ref() else { return off(SeedBaseStop::new("no_seed", "no seed is set: seed.base is the seed's (seed.image and seed.run first)")) };
        if !seed.base {
            return off(SeedBaseStop::new("off", "seed.base is off: every preview runs the seed on its own data"));
        }
        let (mut stops, mut notes) = (Vec::new(), Vec::new());
        let wanted = super::converge::data_wanted(&project, &s, true);
        if wanted.is_empty() {
            stops.push(SeedBaseStop::new("no_data", "its previews branch no data (no data resource on its canvas that the rules don't skip), so there's nothing to seed a base of"));
        }
        stops.extend(wanted.iter().filter_map(|(kind, parent, mode)| self.seed_base_resource_stop(&s, *kind, parent, *mode)));
        stops.extend(seed_base_data_at_stop(&s));
        // Its repos, as its previews are discovered: each one's previews read the seed's inputs
        // at its own default branch's head.
        let mut repos = Vec::new();
        for repo in project.resources.iter().filter(|x| x.kind == roll_workspace::Kind::Repo && self.workspace.trusts(&project, x.kind, &x.r#ref)).map(|x| &x.r#ref) {
            let unread = |e: String| SeedBaseStop::new("unread", format!("{repo}'s default branch couldn't be read ({e}), so what its previews would do isn't known")).repo(repo);
            let head = match self.source.head(repo, None).await {
                Ok(Some(head)) => head,
                Ok(None) => {
                    stops.push(SeedBaseStop::new("no_head", NO_HEAD).repo(repo));
                    repos.push(SeedBaseRepo { repo: repo.clone(), head: None });
                    continue;
                }
                Err(e) => {
                    notes.push(unread(format!("{e:#}")));
                    continue;
                }
            };
            match tokio::time::timeout(SEED_CHECK_READ_FOR, self.seed_input_notes(repo, &head, seed)).await {
                Ok(Ok(found)) => notes.extend(found),
                Ok(Err(e)) => notes.push(unread(format!("{e:#}"))),
                Err(_) => notes.push(unread(format!("its seed inputs weren't read within {} s", SEED_CHECK_READ_FOR.as_secs()))),
            }
            repos.push(SeedBaseRepo { repo: repo.clone(), head: Some(head) });
        }
        Ok(SeedBaseCheck { on: true, stops, notes, repos })
    }

    /// What `seed`'s base would be keyed by at `revision` of `repo` that a person may not mean,
    /// read as [`Self::seed_inputs`] reads it: an input that isn't a file there (or is over
    /// [`SEED_INPUT_MAX`]) counts as absent, and a seed that names none in a repo whose
    /// `roll.toml` has no `[preview]` section is keyed by its image and command alone.
    async fn seed_input_notes(&self, repo: &str, revision: &str, seed: &crate::settings::Seed) -> anyhow::Result<Vec<SeedBaseStop>> {
        let mut notes = Vec::new();
        if seed.inputs.is_empty() {
            let text = self.source.file_at(repo, revision, "roll.toml", 1 << 20).await?;
            if text.is_none_or(|t| preview_section(&String::from_utf8_lossy(&t)).is_empty()) {
                notes.push(SeedBaseStop::new("no_inputs", format!("seed.inputs names no file and {repo}'s roll.toml has no [preview] section at its default branch's head: the base is keyed by the seed's image and command alone, so a change to what the seed reads makes no new one")).repo(repo));
            }
            return Ok(notes);
        }
        let mut paths = seed.inputs.clone();
        paths.sort();
        paths.dedup();
        for p in &paths {
            if self.source.file_at(repo, revision, p, SEED_INPUT_MAX).await?.is_none() {
                notes.push(SeedBaseStop::new("input_missing", format!("{p} isn't a file of {} MiB or less at {repo}'s default branch's head: it counts as absent, so the base isn't keyed by what it holds", SEED_INPUT_MAX >> 20)).repo(repo).path(p));
            }
        }
        Ok(notes)
    }

    /// What `seed`'s inputs digest to at `revision` of `repo`: its image and command, and each
    /// file it names (`seed.inputs`), or, naming none, the repo's `roll.toml` `[preview]` section.
    pub(super) async fn seed_inputs(&self, repo: &str, revision: &str, seed: &crate::settings::Seed) -> anyhow::Result<String> {
        use roll_crypto::sha2::{Digest as _, Sha256};
        let mut h = Sha256::new();
        hash_field(&mut h, seed.image.as_bytes());
        hash_field(&mut h, seed.run.as_bytes());
        if seed.inputs.is_empty() {
            let text = self.source.file_at(repo, revision, "roll.toml", 1 << 20).await?;
            hash_field(&mut h, b"roll.toml");
            match text {
                Some(t) => hash_field(&mut h, preview_section(&String::from_utf8_lossy(&t)).as_bytes()),
                None => hash_field(&mut h, b"\0absent"),
            }
        } else {
            let mut paths = seed.inputs.clone();
            paths.sort();
            paths.dedup();
            for p in &paths {
                hash_field(&mut h, p.as_bytes());
                match self.source.file_at(repo, revision, p, SEED_INPUT_MAX).await? {
                    Some(b) => hash_field(&mut h, &Sha256::digest(&b)),
                    None => hash_field(&mut h, b"\0absent"),
                }
            }
        }
        Ok(hex::encode(h.finalize()))
    }

    /// Where this converge's fresh data comes from under `seed.base`: only a preview whose data is
    /// all fresh (just made, or all reset), every resource of a product that branches from a
    /// branch, in full and as of now, at a head whose seed inputs are the default branch's.
    /// Anything else seeds its own data, as without it, and says why.
    pub(super) async fn seed_plan(&self, r: &Row, s: &Settings, putting_back: bool) -> anyhow::Result<SeedPlan> {
        let Some(seed) = s.seed.as_ref().filter(|x| x.base) else { return Ok(SeedPlan::Own) };
        let resources = self.store.resources(&r.id)?;
        // Data that isn't all fresh (a resource added later, one reset alone) is seeded whole, as
        // without it.
        if putting_back || resources.is_empty() || resources.iter().any(|x| x.r#ref.is_some()) {
            return Ok(SeedPlan::Own);
        }
        let own = |why: String| -> anyhow::Result<SeedPlan> {
            self.store.set_runtime_fact::<bool>(&r.id, SEED_BASE_WAIT, None)?;
            self.store.log(&r.id, &format!("seed.base: {why}, so the seed runs on this preview's own data"))?;
            Ok(SeedPlan::Own)
        };
        for res in &resources {
            if let Some(stop) = self.seed_base_resource_stop(s, res.kind, &res.parent, res.mode) {
                return own(stop.why);
            }
        }
        if let Some(stop) = seed_base_data_at_stop(s) {
            return own(stop.why);
        }
        let Some(revision) = self.source.head(&r.repo, None).await? else { return own(NO_HEAD.into()) };
        let inputs = self.seed_inputs(&r.repo, &revision, seed).await?;
        if revision != r.build() {
            let named: Vec<&str> = if seed.inputs.is_empty() { vec!["roll.toml"] } else { seed.inputs.iter().map(String::as_str).collect() };
            let moved = self.source.paths_between(&r.repo, &revision, r.build()).await.ok().flatten().is_some_and(|paths| paths.iter().any(|p| named.contains(&p.as_str())));
            if moved || self.seed_inputs(&r.repo, r.build(), seed).await? != inputs {
                return own("this head's seed inputs aren't the default branch's".into());
            }
        }
        // Made on each masked resource's masked base (rules or not: what's masked by default),
        // on the parent itself where it isn't masked.
        let mut branches = Vec::new();
        for res in &resources {
            let key = format!("{}:{}", res.kind.as_str(), res.parent);
            let from = if s.masks(res.kind, &res.parent, res.mode) {
                let b = self.brancher(res.kind)?.clone();
                match self.mask_base(r, s, &key, res, &b).await? {
                    Some(base) => base,
                    None => return own(format!("{key} is masked and its masked base isn't there to seed on")),
                }
            } else {
                String::new()
            };
            branches.push(SeedBranch { kind: res.kind, parent: res.parent.clone(), from, r#ref: String::new() });
        }
        branches.sort_by(|a, b| (a.kind, &a.parent).cmp(&(b.kind, &b.parent)));
        let digest = |parts: &[&str]| {
            use roll_crypto::sha2::{Digest as _, Sha256};
            let mut h = Sha256::new();
            for p in parts {
                hash_field(&mut h, p.as_bytes());
            }
            hex::encode(h.finalize())
        };
        let keys: Vec<String> = branches.iter().map(|x| format!("{}:{}", x.kind.as_str(), x.parent)).collect();
        let lineage = digest(&[&r.project_id, &r.repo, if r.trusted { "trusted" } else { "untrusted" }, &keys.join("\n")]);
        let froms: Vec<&str> = branches.iter().map(|x| x.from.as_str()).collect();
        let key = digest(&[&lineage, &inputs, &froms.join("\n")]);
        let hold = seed.timeout_s as i64 * 1000 + SEED_BASE_MARGIN_MS;
        match self.store.claim_seed_base(&r.project_id, &key, &lineage, &r.repo, &inputs, &branches, hold)? {
            SeedClaim::Ready { name, branches: made } => {
                self.store.set_runtime_fact::<bool>(&r.id, SEED_BASE_WAIT, None)?;
                let refs: BTreeMap<String, String> = made.into_iter().filter(|x| !x.r#ref.is_empty()).map(|x| (format!("{}:{}", x.kind.as_str(), x.parent), x.r#ref)).collect();
                if keys.iter().any(|k| !refs.contains_key(k)) {
                    return own(format!("the seeded base {name} lacks a branch"));
                }
                Ok(SeedPlan::From { name, refs })
            }
            SeedClaim::Make { name } => {
                self.store.set_runtime_fact::<bool>(&r.id, SEED_BASE_WAIT, None)?;
                self.store.log(&r.id, &format!("making the seeded base {name}: the seed runs once, at the default branch's head, for every preview whose seed inputs are the same"))?;
                Ok(SeedPlan::Make { claim: SeedClaimHeld { store: self.store.clone(), project: r.project_id.clone(), name, made: false }, revision, branches })
            }
            SeedClaim::Busy => {
                if self.store.set_runtime_fact(&r.id, SEED_BASE_WAIT, Some(&true))? {
                    self.store.log(&r.id, "waiting for the seeded base another preview is making")?;
                }
                let now = self.store.now_ms()?;
                self.store.update(&r.id, |row| row.next_at = now + SEED_BASE_POLL_MS)?;
                Ok(SeedPlan::Wait)
            }
        }
    }

    /// Make the seeded base `claim` names: a branch of each resource from its masked base (or its
    /// parent), then the seed once on those branches at the default branch's `revision`, with this
    /// preview's environment pointed at them in place of its own branches (by value, as a
    /// rehearsal's is). A seed that fails makes nothing (its branches go) and fails the preview,
    /// its output kept as any seed's.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn make_seed_base(&self, r: &Row, s: &Settings, vars: &[(String, String)], seed: &crate::settings::Seed, claim: &mut SeedClaimHeld, revision: &str, planned: &[SeedBranch]) -> anyhow::Result<()> {
        let name = claim.name.clone();
        let mut made: Vec<SeedBranch> = Vec::new();
        let seeded = async {
            let mut swap: Vec<(String, String)> = Vec::new();
            for want in planned {
                let key = format!("{}:{}", want.kind.as_str(), want.parent);
                let b = self.brancher(want.kind)?.clone();
                let res = self.store.resources(&r.id)?.into_iter().find(|x| x.kind == want.kind && x.parent == want.parent).ok_or_else(|| anyhow::anyhow!("{key} went meanwhile"))?;
                let own = res.r#ref.clone().ok_or_else(|| anyhow::anyhow!("{key} has no branch"))?;
                let base = if want.from.is_empty() {
                    b.branch(&want.parent, &name, Mode::Branch).await?
                } else {
                    b.branch_from(&want.parent, &want.from, &name, Mode::Branch).await?.ok_or_else(|| anyhow::anyhow!("{key} can't branch from its masked base"))?
                };
                made.push(SeedBranch { r#ref: base.r#ref.clone(), ..want.clone() });
                let old = crate::names::with_standard(want.kind, b.connect(&want.parent, &own, res.kept.as_deref()).await?);
                let new = crate::names::with_standard(want.kind, b.connect(&want.parent, &base.r#ref, base.kept.as_deref()).await?);
                for (k, v) in &old {
                    if let Some((_, nv)) = new.iter().find(|(nk, _)| nk == k)
                        && nv != v
                    {
                        swap.push((v.clone(), nv.clone()));
                    }
                }
            }
            self.run_job_on(r, s, vars, "seed", seed, Some((revision, &swap))).await
        }
        .await;
        match seeded {
            Ok(()) => {
                self.store.seed_base_ready(&r.project_id, &name, &made)?;
                claim.made = true;
                self.read_seed_base_usage(&r.project_id, &name, &made).await;
                self.store.log(&r.id, &format!("made the seeded base {name}: previews whose seed inputs are the same branch from it, and this one does next"))?;
                Ok(())
            }
            Err(e) => {
                let mut left = false;
                for m in &made {
                    match self.brancher(m.kind) {
                        Ok(b) if b.delete(&m.parent, &m.r#ref, &name).await.is_ok() => {}
                        _ => left = true,
                    }
                }
                // What couldn't be deleted now goes with the leader's sweep (the claim lets go).
                if !left {
                    self.store.drop_seed_base(&r.project_id, &name)?;
                }
                Err(e)
            }
        }
    }

    /// What a seeded base's branches hold, kept with it (counted in its project's usage).
    async fn read_seed_base_usage(&self, project: &str, name: &str, branches: &[SeedBranch]) {
        let (mut bytes, mut usd) = (0, 0.0);
        for x in branches.iter().filter(|x| !x.r#ref.is_empty()) {
            let Ok(b) = self.brancher(x.kind) else { continue };
            match b.usage(&x.parent, &x.r#ref).await {
                Ok(u) => {
                    bytes += u.bytes;
                    usd += u.storage_usd_month;
                }
                Err(e) => return warn!(base = %name, error = %e, "previews: reading a seeded base's usage"),
            }
        }
        if let Err(e) = self.store.set_seed_base_usage(project, name, bytes, usd) {
            warn!(base = %name, error = %e, "previews: keeping a seeded base's usage");
        }
    }

    /// Delete the seeded bases (of `project`, or all) that aren't the one to branch from any more,
    /// each once no branch comes from it: an older one of its lineage, one whose seed inputs at
    /// the default branch's head or masked base moved on, one of a project without `seed.base`,
    /// and what a failed or dead claim left. The current ones' usage is read again. Best effort.
    pub(super) async fn drop_old_seed_bases(&self, project: Option<&str>) {
        let Ok(rows) = self.store.seed_bases(project) else { return };
        if rows.is_empty() {
            return;
        }
        let now = self.store.now_ms().unwrap_or(0);
        let fresh_since = now - self.cfg.mask_base_for.as_millis() as i64;
        let mut seen: std::collections::BTreeSet<(String, String)> = Default::default();
        for row in rows {
            if !row.ready {
                if row.claim_until <= now {
                    self.delete_seed_base(&row).await;
                }
                continue;
            }
            let newest = seen.insert((row.project_id.clone(), row.lineage.clone()));
            let old = !newest || self.seed_base_moved_on(&row, fresh_since).await;
            if old {
                self.delete_seed_base(&row).await;
            } else {
                self.read_seed_base_usage(&row.project_id, &row.name, &row.branches).await;
            }
        }
    }

    /// Whether the newest seeded base of its lineage is no longer the one previews would make
    /// now. Anything that can't be read keeps it.
    async fn seed_base_moved_on(&self, row: &SeedBaseRow, fresh_since: i64) -> bool {
        let Ok(s) = self.store.settings(&row.project_id) else { return false };
        let Some(seed) = s.seed.filter(|x| x.base) else { return true };
        if row.branches.iter().any(|x| !x.from.is_empty() && !self.store.mask_base_current(x.kind, &x.parent, &x.from, fresh_since).unwrap_or(true)) {
            return true;
        }
        match self.source.head(&row.repo, None).await {
            Ok(Some(head)) => self.seed_inputs(&row.repo, &head, &seed).await.is_ok_and(|now| now != row.inputs),
            _ => false,
        }
    }

    /// Delete a seeded base's branches that nothing comes from, and forget it once all are gone
    /// (a branch a claim made before it died is found by its name).
    async fn delete_seed_base(&self, row: &SeedBaseRow) {
        if let Err(e) = self.store.retire_seed_base(&row.project_id, &row.name) {
            return warn!(base = %row.name, error = %e, "previews: retiring a seeded base");
        }
        let mut left = false;
        for x in &row.branches {
            let Ok(b) = self.brancher(x.kind) else {
                left = true;
                continue;
            };
            let branch = if x.r#ref.is_empty() {
                match b.find(&x.parent, &row.name).await {
                    Ok(Some(found)) => found,
                    Ok(None) => continue,
                    Err(_) => {
                        left = true;
                        continue;
                    }
                }
            } else {
                x.r#ref.clone()
            };
            if !matches!(b.children(&x.parent, &branch).await, Ok(0)) || b.delete(&x.parent, &branch, &row.name).await.is_err() {
                left = true;
            }
        }
        if !left
            && let Err(e) = self.store.drop_seed_base(&row.project_id, &row.name)
        {
            warn!(base = %row.name, error = %e, "previews: forgetting a deleted seeded base");
        }
    }

    /// The fresh data this converge made for a preview, deleted (best effort): what a seeded
    /// base's maker branched only to read its environment from, or a converge that failed
    /// halfway under `seed.base`, so its next converge starts fresh again.
    pub(super) async fn drop_fresh_data(&self, r: &Row, name: &str) {
        for res in self.store.resources(&r.id).unwrap_or_default() {
            if res.r#ref.is_none() {
                continue;
            }
            match self.delete_branch(&r.id, &res, name).await {
                Ok(()) => {
                    let _ = self.store.drop_resource(&r.id, res.kind, &res.parent);
                }
                Err(e) => warn!(preview = %r.id, error = %e, "previews: deleting a fresh branch under seed.base"),
            }
        }
    }
}
