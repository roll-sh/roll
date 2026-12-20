//! A service's environment when it starts, and what the runtime tells the engine back.

use super::*;

#[async_trait]
impl EnvSource for Engine {
    async fn env(&self, preview: &str, service: &str) -> anyhow::Result<(Target, Vec<(String, String)>)> {
        let r = self.store.row(preview)?;
        if r.desired == Desired::Deleted || matches!(r.state, State::AwaitingApproval | State::Queued | State::Deleting) {
            anyhow::bail!("the preview is {}", if r.desired == Desired::Deleted { "being deleted" } else { r.state.as_str() });
        }
        // A fork's head runs only once approved, checked again at every start.
        if let Some(change) = &r.change_id {
            match self.source.change(change).await? {
                Some(c) if c.may_run() && c.head == r.head => {}
                Some(c) if !c.may_run() => anyhow::bail!("this change's head isn't approved to run (approve-run)"),
                Some(_) => anyhow::bail!("the change moved on: the preview is updating"),
                None => anyhow::bail!("the change was deleted"),
            }
        } else if !self.git_head_may_run(&r)? {
            anyhow::bail!("this pull request's head isn't approved to run (POST …/approve)");
        }
        let s = self.store.settings(&r.project_id)?;
        let services = self.store.services(preview)?;
        // `web@<revision>`: an earlier push of `web`, at a host of its own.
        let (name, earlier) = match service.split_once('@') {
            Some((name, rev)) => (name, Some(rev)),
            None => (service, None),
        };
        let svc = services.iter().find(|x| x.name == name).ok_or_else(|| anyhow::anyhow!("no service {name}"))?;
        // Main's code on a copy of the preview's data (`web@main`), or the preview's own on a copy
        // for a change's replayed writes (`web@replay-<change's preview>`): what it runs and the
        // copy's variables, only while they run.
        // Both act (a write, a flow's click): shut in on their copies.
        let replay = earlier.is_some_and(crate::shut_in);
        let main_run = match earlier {
            Some(tag) if crate::on_a_copy(tag) => Some(self.main_runs.lock().get(&(preview.to_string(), service.to_string())).cloned().ok_or_else(|| anyhow::anyhow!("nothing runs on a copy of this preview's data now"))?),
            _ => None,
        };
        let (rev, host, url) = match earlier {
            // Main's revision, or the preview's own, on a copy of its data (main_on_change.rs,
            // replay.rs), trusted only; a fork's flows at the head a writer approved (checked
            // above), on a copy of its own data (engine/flows.rs).
            Some(tag) if crate::on_a_copy(tag) && (r.trusted || crate::is_flows_run(tag)) => {
                let host = self.store.service_host(preview, service)?.ok_or_else(|| anyhow::anyhow!("no service {name}"))?;
                (main_run.as_ref().map(|(rev, _)| rev.clone()).unwrap_or_default(), host, svc.url.clone())
            }
            Some(rev) => {
                // An approval is for one head: a fork's earlier heads don't run again.
                if !r.trusted {
                    anyhow::bail!("earlier pushes of a pull request from a fork don't run");
                }
                let p = self.store.pinned(preview)?.into_iter().find(|p| p.service == name && p.revision == rev).ok_or_else(|| anyhow::anyhow!("no earlier push {rev} of {name}"))?;
                let host = self.store.service_host(preview, service)?.ok_or_else(|| anyhow::anyhow!("no earlier push {rev} of {name}"))?;
                (p.revision, host, p.url)
            }
            None => {
                let rev = svc.revision.clone().ok_or_else(|| anyhow::anyhow!("{service} isn't deployed yet"))?;
                // The change's own repo runs only the head that was checked (and approved, for a
                // fork), or the build it kept at that head (`watch`).
                let kept = self.store.runtime_fact::<super::converge::KeptBuild>(&r.id, &format!("kept:{name}"))?.is_some_and(|k| k.head == r.build() && k.revision == rev);
                if svc.repo == r.repo && rev != r.build() && !kept {
                    anyhow::bail!("{service} is being redeployed at the change's new head");
                }
                (rev, svc.host.clone(), svc.url.clone())
            }
        };
        // Data being replaced, seeded or masked isn't served yet.
        let resources = self.store.resources(preview)?;
        if resources.iter().any(|x| matches!(x.state, crate::ResourceState::Pending | crate::ResourceState::Resetting)) || (s.seed.is_some() && self.store.seed_needed(preview)?) {
            anyhow::bail!("its data is being prepared (branched, reset, seeded or masked)");
        }
        if let Some(bytes) = self.over_cap(preview, s.max_bytes)? {
            anyhow::bail!("its branches hold {bytes} bytes, over the project's max_bytes: reset it to start again");
        }
        let spec = self
            .source
            .services(&svc.repo, &rev)
            .await?
            .into_iter()
            .find(|x| x.name == name)
            .ok_or_else(|| anyhow::anyhow!("{} no longer has a service {name} at {}", svc.repo, short(&rev)))?;
        // Later entries win: roll.toml, the secrets environment, the project's overrides, the
        // preview's own, the branches, then roll's own.
        let mut env = spec.env.clone();
        // A protected base (production) reaches a preview only when the project allows it and
        // the change is trusted; a fork's code never gets it.
        let untrusted = !self.secrets_trusted(&r, &s).await?;
        self.refs_still_allowed(&r, &s, !untrusted).await?;
        let (secrets, leases, plain) = self.resolve_secrets(&r, untrusted, true, service).await?;
        self.keep_leases(&r, service, &leases).await?;
        // A reference (`roll://…`) is roll secrets' to resolve (`secrets` has its value): never set as its text.
        let own: Vec<(String, String)> = project_env(&s, r.branch.as_deref()).into_iter().chain(self.store.vars(preview)?).filter(|(_, v)| !crate::settings::is_reference(v)).collect();
        // An earlier push runs on its own copy of the data, where one was kept.
        let branches = match main_run {
            Some((_, vars)) => vars,
            None => self.resource_env_at(preview, earlier).await?,
        };
        // Its logs hide what this start is given (its dynamic credentials included).
        self.add_masks(preview, masks::secret_values(&secrets, &plain, &own, &branches));
        for (k, v) in secrets.into_iter().chain(own).chain(branches) {
            set(&mut env, &k, v);
        }
        if s.mail == crate::settings::MailRule::Catch || replay {
            self.catch_mail(&r.id, &mut env)?;
        }
        if s.traces
            && !replay
            && let Some(vars) = self.otlp_vars(&r.id, service)?
        {
            // Its token is a credential (its traces' only lock): out of what the preview shows.
            self.add_masks(preview, vec![self.store.trace_token(&r.id)?]);
            for (k, v) in vars {
                set(&mut env, k, v);
            }
        }
        // roll's word for it, to a cloud the project's rules name (Vercel's OIDC federation): an
        // address of its own on roll, a trusted preview's only.
        if let Some(vars) = self.oidc_vars(&r, &s, name)? {
            for (k, v) in vars {
                set(&mut env, k, v);
            }
        }
        set(&mut env, "ROLL_PREVIEW", r.id.clone());
        // A worker has no URL of its own: the preview's (its first web service's), when it has one.
        match (spec.worker, services.iter().find(|x| !x.worker)) {
            (false, _) => set(&mut env, "ROLL_PREVIEW_URL", url),
            (true, Some(web)) => set(&mut env, "ROLL_PREVIEW_URL", web.url.clone()),
            (true, None) => {}
        }
        // A replayed write never reaches a service on the real branches through roll's URLs.
        // Each web service's URL, to a worker too; a worker has none to give.
        for other in services.iter().filter(|x| !replay && !x.worker) {
            set(&mut env, &format!("ROLL_PREVIEW_URL_{}", env_suffix(&other.name)), other.url.clone());
        }
        // The project's stable OAuth callback (docs/previews.md, "OAuth callbacks"), which roll's
        // proxy hands a provider's answer back from: a trusted preview's web services only, never a
        // fork's (whatever its roll.toml says) nor a run on a copy of its data.
        env.retain(|(k, _)| k != "ROLL_OAUTH_REDIRECT_URI");
        if r.trusted && !spec.worker && !earlier.is_some_and(crate::on_a_copy) {
            set(&mut env, "ROLL_OAUTH_REDIRECT_URI", self.oauth_redirect_uri(&r.project_id));
        }
        // The key that opens them to it (`x-roll-preview-key`; the runtime's gate): its own
        // preview's only, never a name its repo or rules chose, and out of what the preview shows.
        env.retain(|(k, _)| k != "ROLL_PREVIEW_KEY");
        if !replay && let Some(key) = self.store.service_key(&r.id)? {
            self.add_masks(preview, vec![key.clone()]);
            set(&mut env, "ROLL_PREVIEW_KEY", key);
        }
        // A worker listens nowhere.
        if !spec.worker {
            set(&mut env, "PORT", spec.port.to_string());
        }
        set(&mut env, "ROLL_REPO", svc.repo.clone());
        set(&mut env, "ROLL_CHANGESET", rev.clone());
        // What a request names to reach this push again (`x-deployment-id`, `?dpl=`), as roll apps'.
        if !rev.is_empty() {
            set(&mut env, "ROLL_DEPLOYMENT", rev.clone());
        }
        if let Some(c) = &r.change_id {
            set(&mut env, "ROLL_CHANGE", c.clone());
        }
        // What its code is of: the commit it runs, and the change's branch and numbers where it
        // runs the change's own code (main's on a copy of the data isn't).
        let git = self.git_commit_of(&svc.repo, &rev).await?;
        let of_change = if earlier == Some("main") { Vec::new() } else { self.change_vars(&r, &svc.repo)? };
        set_git_vars(&mut env, git.as_deref(), of_change);
        let t = Target {
            project: r.project_id.clone(),
            preview: r.id.clone(),
            service: service.to_string(),
            host,
            repo: svc.repo.clone(),
            revision: rev,
            // The shared build's `ROLL_GIT_COMMIT` ([`shared_build_env`]).
            git,
            spec,
            sleep_after: Duration::from_secs(s.sleep_after_s as u64),
            environment: env_name(&r.id),
            vars: Vec::new(),
            branches: Vec::new(),
            access_token: None,
            signed_in: false,
            bypass_sha256: None,
            bypass_issuers: Vec::new(),
            key_sha256: None,
            untrusted: !r.trusted,
            // The runtime's gate checks them itself.
            webhooks: Vec::new(),
            // The runtime's proxy adds the button per request (`runtime::Tagger`).
            feedback: false,
            // A replayed write sends nothing outside roll twice (a payment, a webhook), and runs no
            // schedule.
            egress: if replay { crate::settings::EgressRule::Roll } else { s.egress_for(r.trusted) },
            egress_hosts: if replay { Vec::new() } else { s.egress_hosts.clone() },
            crons: s.crons && !replay,
            maker: None,
            rebuild: None,
            traces: s.traces,
        };
        Ok((t, env))
    }

    fn touched(&self, preview: &str) {
        let _ = self.store.touch(preview);
    }
}

/// The variables that say what a service's code is of (docs/previews.md, "Branch, pull request
/// and commit"), by roll apps' names for a deployment's (`ROLL_GIT_COMMIT`, `ROLL_GIT_BRANCH`):
/// only roll sets them, never one from elsewhere (a secrets environment's) left in their place.
pub(crate) const GIT_VARS: [&str; 4] = ["ROLL_GIT_COMMIT", "ROLL_GIT_BRANCH", "ROLL_PULL_REQUEST", "ROLL_CHANGE_NUMBER"];

/// The longest branch name a service is given (git's own limit is the file system's, 255 bytes
/// a path component on most): a longer one is left out, never cut into another name.
const MAX_BRANCH: usize = 255;

/// `GIT_VARS` in `env`: `commit`, then `of_change` ([`Engine::change_vars`]), whatever was there.
pub(crate) fn set_git_vars(env: &mut Vec<(String, String)>, commit: Option<&str>, of_change: Vec<(&'static str, String)>) {
    env.retain(|(k, _)| !GIT_VARS.contains(&k.as_str()));
    if let Some(c) = commit {
        set(env, "ROLL_GIT_COMMIT", c.to_string());
    }
    for (k, v) in of_change {
        set(env, k, v);
    }
}

impl Engine {
    /// The git commit of `rev` of `repo`, as roll code derived it (a Git URL service's revision is
    /// its commit already). None for a service from an image.
    pub(super) async fn git_commit_of(&self, repo: &str, rev: &str) -> anyhow::Result<Option<String>> {
        Ok(if repo.is_empty() || rev.is_empty() {
            None
        } else if repo.starts_with("git:") {
            Some(rev.to_string())
        } else {
            self.source.git_commit(repo, rev).await?
        })
    }

    /// What a service of the preview's own repo is told of the change it runs (Vercel's
    /// `VERCEL_GIT_COMMIT_REF` and `VERCEL_GIT_PULL_REQUEST_ID`): its branch, its host's pull
    /// request's number and roll code's change number, each only when there is one. Another
    /// repo's service runs that repo's code (its default branch's head, another change's): none.
    ///
    /// A branch name is its pusher's text, a fork's too: a value only (an environment variable,
    /// never put in a command), and left out past [`MAX_BRANCH`] bytes or with a control
    /// character in it.
    pub(super) fn change_vars(&self, r: &Row, repo: &str) -> anyhow::Result<Vec<(&'static str, String)>> {
        let mut vars = Vec::new();
        if !self.source.same_repo(repo, &r.repo) {
            return Ok(vars);
        }
        if let Some(b) = r.branch.as_deref().filter(|b| !b.is_empty() && b.len() <= MAX_BRANCH && !b.chars().any(char::is_control)) {
            vars.push(("ROLL_GIT_BRANCH", b.to_string()));
        }
        // A change's merge request (any host's), else a Git URL service's pull request.
        let pull = match r.github_pr {
            Some(n) => Some(n),
            None => self.store.git_pull(&r.id)?.map(|g| g.number),
        };
        if let Some(n) = pull {
            vars.push(("ROLL_PULL_REQUEST", n.to_string()));
        }
        if let (Some(_), Some(n)) = (&r.change_id, r.number) {
            vars.push(("ROLL_CHANGE_NUMBER", n.to_string()));
        }
        Ok(vars)
    }

    /// The project's stable OAuth redirect URI on roll's preview domain ([`crate::oauth`]).
    pub fn oauth_redirect_uri(&self, project: &str) -> String {
        crate::oauth::redirect_uri(|h| self.cfg.url(h), project)
    }

    /// A preview's service's redirect with its `state` wrapped for the project's callback, as
    /// previews' own proxy wraps one ([`crate::oauth::wrap_redirect`]): for a proxy that serves the
    /// preview's hosts itself (roll apps' `pv-` environments). None: pass it as it came.
    pub fn oauth_wrap(&self, preview: &str, service: &str, location: &str) -> Option<String> {
        crate::oauth::wrap_redirect(&self.store, &self.cfg.domain, preview, service, location)
    }

    /// The authorize URL a sign-in a preview's page starts goes to (`/_roll/oauth/start?to=…`),
    /// as previews' own proxy answers it ([`crate::oauth::start_for`]), or why not. The caller
    /// let the visitor through the preview's gate first.
    pub fn oauth_start(&self, preview: &str, service: &str, query: Option<&str>) -> Result<String, String> {
        crate::oauth::start_for(&self.store, &self.cfg.domain, self.cfg.scheme == "http", preview, service, query)
    }

    /// The sign-in a browser run takes first (`checks.login`: screenshots, `try`), and why there's
    /// none when the project has one: a fork's preview signs in with nothing (its code would get
    /// what's typed), and one whose variables can't be read is taken signed out.
    pub(super) async fn run_login(&self, r: &Row) -> (Option<crate::ports::Login>, Option<String>) {
        self.login_with(r, self.store.settings(&r.project_id).ok().and_then(|s| s.checks.login)).await
    }

    /// The sign-in `service`'s flows' runs take first (`checks.logins.<service>`; the first
    /// service's, `checks.login` where it has none there), and why there's none where the project
    /// has one: never on a fork's preview, as `checks.login` isn't.
    pub(super) async fn flows_login(&self, r: &Row, service: &str, first: bool) -> (Option<crate::ports::Login>, Option<String>) {
        let s = self.store.settings(&r.project_id).ok();
        let rule = s.and_then(|s| s.checks.logins.get(service).cloned().or(if first { s.checks.login } else { None }));
        self.login_with(r, rule).await
    }

    async fn login_with(&self, r: &Row, rule: Option<crate::settings::LoginRule>) -> (Option<crate::ports::Login>, Option<String>) {
        match rule {
            None => (None, None),
            Some(_) if !r.trusted => (None, Some("a fork's preview signs in with nothing (its code would get what's typed)".into())),
            Some(rule) => match self.login_for(r, &rule).await {
                Ok(l) => (Some(l), None),
                Err(e) => (None, Some(format!("{e:#}"))),
            },
        }
    }

    /// `checks.login` with its `$NAME`s from the preview's own environment, as a start of its
    /// would get them (its secrets without dynamic credentials, then the project's and its own
    /// variables; a reference never as text), each masked wherever the preview's words are kept,
    /// as a value its steps type as written is (it may be a password someone pasted).
    pub(super) async fn login_for(&self, r: &Row, rule: &crate::settings::LoginRule) -> anyhow::Result<crate::ports::Login> {
        let mut steps = rule.steps.steps().to_vec();
        let mut used = rule.steps.literals();
        if !rule.names().is_empty() {
            let vars = self.login_vars(r, "login").await?;
            for st in &mut steps {
                if let crate::settings::Step::Type(_, text) = st
                    && let Some(name) = crate::settings::var_ref(text)
                {
                    let v = vars.get(name).ok_or_else(|| anyhow::anyhow!("checks.login's ${name} isn't a variable of the preview's"))?.clone();
                    used.push(v.clone());
                    *text = v;
                }
            }
        }
        self.add_masks(&r.id, used);
        Ok(crate::ports::Login { page: rule.page.clone(), steps })
    }

    /// What a sign-in's (or a flow's) `$NAME`s are read from: the preview's own environment, as
    /// a start of its would get it. `purpose`: what roll secrets' audit says read them (`login`,
    /// `flows`).
    pub(super) async fn login_vars(&self, r: &Row, purpose: &str) -> anyhow::Result<std::collections::HashMap<String, String>> {
        let s = self.store.settings(&r.project_id)?;
        let untrusted = !self.secrets_trusted(r, &s).await?;
        let (secrets, _, _) = self.resolve_secrets(r, untrusted, false, purpose).await?;
        let own = project_env(&s, r.branch.as_deref()).into_iter().chain(self.store.vars(&r.id)?).filter(|(_, v)| !crate::settings::is_reference(v));
        Ok(secrets.into_iter().chain(own).collect())
    }

    /// `replay_login`'s body for `r`'s run, its `$NAME`s from `r`'s own environment (never the
    /// other side's) and its references read by roll secrets as whoever wrote each, each masked
    /// wherever the preview's words are kept. A fork's preview signs in with nothing.
    pub(super) async fn replay_login_body(&self, r: &Row, rule: &crate::settings::ReplayLogin) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(r.trusted, "a fork's preview signs in with nothing (its code would get what's sent)");
        let vars = self.login_vars(r, "login").await?;
        let read = self.replay_login_refs(r, rule.body.references()).await?;
        let (body, used) = rule.body_with(|name| vars.get(name).cloned(), |at| read.get(at).cloned()).map_err(|why| anyhow::anyhow!("replay_login's {why}"))?;
        self.add_masks(&r.id, used);
        Ok(body)
    }

    /// A sign-in's body's references (`(JSON pointer, reference)`), each read now as whoever
    /// wrote it into the rules may (roll secrets' check and read in one: a writer who can no
    /// longer sign in, lost the project or its reveal, or a key made sensitive since, fails the
    /// sign-in with the reason). Held for this request only.
    async fn replay_login_refs(&self, r: &Row, refs: Vec<(String, String)>) -> anyhow::Result<std::collections::HashMap<String, String>> {
        if refs.is_empty() {
            return Ok(Default::default());
        }
        let Some(reveal) = self.reveal.get().cloned() else { anyhow::bail!("roll:// references need roll secrets on this node") };
        let s = self.store.settings(&r.project_id)?;
        let untrusted = !self.secrets_trusted(r, &s).await?;
        let writers = self.store.env_ref_writers(&r.project_id)?;
        let (project, repo) = (r.project_id.clone(), r.repo.clone());
        tokio::task::spawn_blocking(move || {
            let mut read = std::collections::HashMap::new();
            for (at, reference) in refs {
                let by = writers.iter().find(|(scope, name, kept, _)| scope == crate::settings::REPLAY_LOGIN_SCOPE && *name == at && *kept == reference).map(|(_, _, _, by)| by);
                let by = by.ok_or_else(|| anyhow::anyhow!("replay_login's reference at {at} has no writer kept: save the rules again"))?;
                let value = reveal.read(&project, crate::canvas_resource(&repo), untrusted, &reference, by).map_err(|why| anyhow::anyhow!("replay_login's reference at {at}: {why}"))?;
                read.insert(at, value);
            }
            Ok(read)
        })
        .await?
    }

    /// The runtime saw a service start, stop or fail: keep the preview's state truthful.
    pub async fn observed(&self, preview: &str, service: &str, state: ServiceState, error: Option<String>, active_ms: i64) {
        let _ = self.store.set_service(preview, service, state, None, error.as_deref());
        if active_ms > 0 {
            let _ = self.store.add_active(preview, service, active_ms);
        }
        let Ok(services) = self.store.services(preview) else { return };
        let running = crate::awake(&services);
        let Ok(row) = self.store.update(preview, |row| {
            if matches!(row.state, State::Ready | State::Sleeping) {
                row.state = if running { State::Ready } else { State::Sleeping };
                if running {
                    row.asleep = false;
                }
            }
        }) else {
            return;
        };
        let msg = match (state, &error) {
            (ServiceState::Running, _) => format!("{service} started"),
            (ServiceState::Sleeping, _) => format!("{service} went to sleep"),
            (ServiceState::Failed, Some(e)) => format!("{service} failed: {}", e.lines().next().unwrap_or("")),
            _ => return,
        };
        let _ = self.store.log(preview, &msg);
        self.report(row).await;
    }
}

/// What a build its project's previews share is given (`roll.toml` `build_env = "project"`;
/// docs/previews.md, "Builds shared across previews"), in place of the environment of the start
/// that needed it: only what every preview of the project's own code gets alike at this
/// revision. Later entries win, as in a start's:
///
/// 1. its `roll.toml` `env`;
/// 2. the project's preview `env` overrides whose value isn't a reference (a `roll://…` is roll
///    secrets' to read, into a preview's own environment);
/// 3. `PORT`, `ROLL_REPO`, `ROLL_CHANGESET`, `ROLL_DEPLOYMENT` and `ROLL_GIT_COMMIT` (the
///    revision's commit: the build is keyed by the revision).
///
/// Nothing of one preview: no secrets environment (`pv-<id>`, so no dynamic credential, followed
/// key or placeholder), no per-branch variable (`env_for`), no variable of the preview's own, no
/// branch's URL or credential, no mail catcher's, traces' or OIDC variable, and none of
/// `ROLL_PREVIEW*`, `ROLL_CHANGE`, `ROLL_CHANGE_NUMBER`, `ROLL_GIT_BRANCH` and
/// `ROLL_PULL_REQUEST` (two previews of one revision are of different branches and pull requests:
/// only a start sets them; `roll.toml` and the project's rules both refuse a `ROLL_*` name). A mail provider's API key never goes to it either: a start
/// whose mail is caught gets none, and a build sends no mail.
pub(crate) fn shared_build_env(spec: &ServiceSpec, s: &Settings, repo: &str, revision: &str, commit: Option<&str>) -> Vec<(String, String)> {
    let mut env = spec.env.clone();
    for (k, v) in s.env.iter().filter(|(_, v)| !crate::settings::is_reference(v)) {
        set(&mut env, k, v.clone());
    }
    env.retain(|(k, _)| !MAIL_API_KEYS.contains(&k.as_str()));
    if !spec.worker {
        set(&mut env, "PORT", spec.port.to_string());
    }
    set(&mut env, "ROLL_REPO", repo.to_string());
    set(&mut env, "ROLL_CHANGESET", revision.to_string());
    if !revision.is_empty() {
        set(&mut env, "ROLL_DEPLOYMENT", revision.to_string());
    }
    set_git_vars(&mut env, commit, Vec::new());
    env
}

/// Mail providers' API keys a preview's code could send real mail with: removed while mail is
/// caught (the services get roll's SMTP instead).
const MAIL_API_KEYS: [&str; 14] = [
    "SENDGRID_API_KEY",
    "POSTMARK_API_TOKEN",
    "POSTMARK_SERVER_TOKEN",
    "RESEND_API_KEY",
    "MAILGUN_API_KEY",
    "MANDRILL_API_KEY",
    "SPARKPOST_API_KEY",
    "BREVO_API_KEY",
    "SENDINBLUE_API_KEY",
    "MAILJET_API_KEY",
    "MAILJET_SECRET_KEY",
    "MAILERSEND_API_KEY",
    "LOOPS_API_KEY",
    "PLUNK_API_KEY",
];

impl Engine {
    /// Mail to roll's catcher, whatever the project's settings say (they're production's): the
    /// SMTP settings common frameworks read, signed in as the preview, and providers' API keys
    /// removed. Without a catcher they point nowhere, so mail fails rather than reaching anyone.
    fn catch_mail(&self, preview: &str, env: &mut Vec<(String, String)>) -> anyhow::Result<()> {
        env.retain(|(k, _)| !MAIL_API_KEYS.contains(&k.as_str()));
        for (k, v) in self.mail_overrides(preview)? {
            set(env, k, v);
        }
        Ok(())
    }

    /// The same for a roll apps deploy's variables (and the secrets environment's overrides):
    /// roll secrets gives the environment the project's keys itself, so each provider key is set
    /// over them to a value no provider takes, instead of removed.
    pub(super) fn catch_mail_vars(&self, preview: &str, vars: &mut Vec<(String, String)>) -> anyhow::Result<()> {
        for k in MAIL_API_KEYS {
            set(vars, k, "roll-previews-mail-caught".into());
        }
        for (k, v) in self.mail_overrides(preview)? {
            set(vars, k, v);
        }
        Ok(())
    }

    /// roll's catcher, signed in as the preview, under the names common frameworks read.
    fn mail_overrides(&self, preview: &str) -> anyhow::Result<Vec<(&'static str, String)>> {
        let addr = self.cfg.mail.clone().unwrap_or_else(|| "127.0.0.1:9".into());
        let (host, port) = addr.rsplit_once(':').unwrap_or((addr.as_str(), "25"));
        let user = preview.to_string();
        let pass = self.store.mail_password(preview)?;
        let url = format!("smtp://{user}:{pass}@{host}:{port}");
        Ok(vec![
            ("SMTP_URL", url.clone()),
            ("SMTP_HOST", host.to_string()),
            ("SMTP_PORT", port.to_string()),
            ("SMTP_USER", user.clone()),
            ("SMTP_USERNAME", user.clone()),
            ("SMTP_PASSWORD", pass.clone()),
            ("SMTP_PASS", pass.clone()),
            ("SMTP_SECURE", "false".into()),
            ("MAIL_URL", url.clone()),
            ("MAILER_DSN", url.clone()),
            ("EMAIL_URL", url.clone()),
            ("EMAIL_HOST", host.to_string()),
            ("EMAIL_PORT", port.to_string()),
            ("EMAIL_HOST_USER", user.clone()),
            ("EMAIL_HOST_PASSWORD", pass.clone()),
            ("EMAIL_USE_TLS", "false".into()),
            ("MAIL_MAILER", "smtp".into()),
            ("MAIL_HOST", host.to_string()),
            ("MAIL_PORT", port.to_string()),
            ("MAIL_USERNAME", user.clone()),
            ("MAIL_PASSWORD", pass.clone()),
            ("MAIL_ENCRYPTION", "null".into()),
        ])
    }
}
