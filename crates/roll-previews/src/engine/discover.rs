//! Which previews should exist: a project's open changes under its rules, TTLs, slots.

use super::*;

/// How often a project's own preview domain is read from roll apps (ms).
const DOMAIN_EVERY: i64 = 60_000;

impl Engine {
    /// The previews a project should have, from its repos' open changes and its rules.
    /// Once a month per level: tell the project's repos its previews passed 80% (then 100%) of
    /// `max_usd_month`.
    async fn budget_alert(&self, project: &roll_workspace::Project, repos: &[String], s: &Settings, spent: f64, month: i64) {
        if s.max_usd_month <= 0.0 {
            return;
        }
        let Some(&level) = BUDGET_LEVELS.iter().rev().find(|&&l| spent >= s.max_usd_month * l as f64 / 100.0) else { return };
        match self.store.alerted(&project.id, month, s.max_usd_month) {
            Ok(Some(sent)) if sent >= level as i64 => return,
            Ok(_) => {}
            // Unknown: never risk an alert every pass; the next pass reads it again.
            Err(e) => return warn!(project = %project.id, error = %e, "previews: reading budget alerts"),
        }
        let alert = crate::ports::BudgetAlert {
            project: project.id.clone(),
            project_name: project.name.clone(),
            percent: level,
            spent_usd_month: (spent * 100.0).round() / 100.0,
            max_usd_month: s.max_usd_month,
            action: s.budget_action,
            lifted: None,
        };
        if let Err(e) = self.source.budget(repos, &alert).await {
            self.want(&project.id);
            return warn!(project = %project.id, error = %e, "previews: sending a budget alert (tried again next pass)");
        }
        let msg = format!("the project's previews passed {level}% of the month's budget (${:.2} of ${:.2})", alert.spent_usd_month, s.max_usd_month);
        info!(project = %project.id, "{msg}");
        for r in self.store.rows(Some(&project.id)).unwrap_or_default().iter().filter(|r| r.desired == Desired::Active) {
            let _ = self.store.log(&r.id, &msg);
        }
        if let Err(e) = self.store.set_alerted(&project.id, month, s.max_usd_month, level as i64) {
            warn!(project = %project.id, error = %e, "previews: recording a budget alert");
        }
    }

    /// Tell the project's repos of the columns its previews masked by default that it hasn't
    /// been told of (Tonic's new sensitive columns), each once: what production gained reaches a
    /// person who can write its rule (or `keep`), not only a preview's activity.
    async fn masking_notice(&self, project: &roll_workspace::Project, repos: &[String], rows: &[Row]) {
        let noticed = match self.store.noticed_masks(&project.id) {
            Ok(n) => n,
            Err(e) => return warn!(project = %project.id, error = %e, "previews: reading masking notices"),
        };
        let mut columns: Vec<crate::MaskedByDefault> = Vec::new();
        for r in rows.iter().filter(|r| r.desired == Desired::Active) {
            let masked: Vec<crate::MaskedByDefault> = self.store.runtime_fact(&r.id, "masked_by_default").ok().flatten().unwrap_or_default();
            for m in masked {
                if !noticed.contains(&(m.resource.clone(), m.column.clone())) && !columns.iter().any(|c| c.resource == m.resource && c.column == m.column) {
                    columns.push(m);
                }
            }
        }
        if columns.is_empty() {
            return;
        }
        let mut resources: Vec<crate::ports::MaskedCount> = Vec::new();
        for c in &columns {
            match resources.iter_mut().find(|r| r.resource == c.resource) {
                Some(r) => r.columns += 1,
                None => resources.push(crate::ports::MaskedCount { resource: c.resource.clone(), columns: 1 }),
            }
        }
        let notice = crate::ports::MaskingNotice { project: project.id.clone(), project_name: project.name.clone(), resources, columns };
        if let Err(e) = self.source.masking(repos, &notice).await {
            self.want(&project.id);
            return warn!(project = %project.id, error = %e, "previews: telling the project of columns masked by default (tried again next pass)");
        }
        if let Err(e) = self.store.set_noticed_masks(&project.id, &notice.columns) {
            warn!(project = %project.id, error = %e, "previews: recording a masking notice");
        }
    }

    /// The project's own preview domain, read from roll apps at most once a [`DOMAIN_EVERY`]:
    /// when it's verified, changed or gone, its runtime services' URLs move and every preview of
    /// the project reports again (the pull request's links).
    async fn follow_domain(&self, project_id: &str) -> anyhow::Result<()> {
        let now = self.store.now_ms()?;
        if self.domain_read.lock().get(project_id).is_some_and(|at| now - at < DOMAIN_EVERY) {
            return Ok(());
        }
        self.domain_read.lock().insert(project_id.to_string(), now);
        let new = self.apps.preview_domain(project_id).await;
        let old = self.store.project_domain(project_id)?;
        let moved = self.store.set_project_domain(project_id, new.as_ref().map(|(b, h)| (b.as_str(), *h)), &|h| self.cfg.url_in(new.as_ref(), h), &|h| self.cfg.url_in(old.as_ref(), h))?;
        if moved {
            let said = match &new {
                Some((base, _)) => format!("its previews answer on *.{base} (the project's own preview domain)"),
                None => "its previews answer on roll's preview domain again".to_string(),
            };
            info!(project = %project_id, "previews: {said}");
            for r in self.store.rows(Some(project_id))?.into_iter().filter(|r| r.desired == Desired::Active) {
                self.store.log(&r.id, &said)?;
                self.store.update(&r.id, |row| row.next_at = 0)?;
            }
        }
        Ok(())
    }

    /// Production's browser checks on `r`'s head (roll apps runs them once on a preview's
    /// deployment as it goes live): read each pass from when the head is up until each has run, or
    /// [`BROWSER_CHECKS_FOR_MS`] after; kept with the head, and reported when they change. They
    /// never hold `ready` up. A preview without any reads once. While it still reads them, the
    /// project is discovered again on the next pass ([`Engine::want`]).
    async fn read_browser_checks(&self, r: &Row, now: i64) {
        let Ok(Some(t)) = self.store.runtime_fact::<crate::Timeline>(&r.id, "timeline") else { return };
        let Some(up) = t.steps.iter().find(|s| s.step == "ready").map(|s| s.at).filter(|_| t.head == r.head) else { return };
        let had = self.store.runtime_fact::<crate::BrowserChecks>(&r.id, "browser_checks").ok().flatten().filter(|f| f.head == r.head);
        let done = had.as_ref().is_some_and(|f| f.checks.iter().all(|c| c.state != crate::CheckState::Pending));
        if done || (had.is_some() && now > up + BROWSER_CHECKS_FOR_MS) {
            return;
        }
        let Ok(services) = self.store.services(&r.id) else { return };
        let mut checks = Vec::new();
        for svc in services {
            for c in self.apps.browser_checks(&r.id, &svc.name).await.unwrap_or_default() {
                let state = match c.passed {
                    Some(true) => crate::CheckState::Passed,
                    Some(false) => crate::CheckState::Failed,
                    None => crate::CheckState::Pending,
                };
                let error = c.error.filter(|_| state == crate::CheckState::Failed).map(|e| crate::schema::printable(&e));
                let files = c.files.filter(|_| state == crate::CheckState::Failed);
                checks.push(crate::BrowserCheck { service: svc.name.clone(), name: crate::schema::printable(&c.name), state, error, files });
            }
        }
        let fact = crate::BrowserChecks { head: r.head.clone(), checks };
        if fact.checks.iter().any(|c| c.state == crate::CheckState::Pending) {
            self.want(&r.project_id);
        }
        if had.as_ref() != Some(&fact) {
            let _ = self.store.set_runtime_fact(&r.id, "browser_checks", Some(&fact));
            // Once they've all run: an event for followers (roll MCP's Events), once a head.
            if !fact.checks.is_empty() && fact.checks.iter().all(|c| c.state != crate::CheckState::Pending) {
                let kind = if fact.checks.iter().any(|c| c.state == crate::CheckState::Failed) { "browser_checks_failed" } else { "browser_checks_passed" };
                let _ = self.store.emit_once(&r.id, kind, &r.head);
            }
            if let Ok(row) = self.store.row(&r.id) {
                self.report(row).await;
            }
        }
    }

    /// The project is gone: so are its rules (first) and its previews (their branches go with
    /// them).
    async fn project_gone(&self, project_id: &str) -> anyhow::Result<()> {
        self.tell_holds(project_id, &[], None).await;
        for r in self.store.rows(Some(project_id))? {
            self.mark_deleted(&r.id, "the project was deleted")?;
        }
        self.store.delete_settings(project_id)?;
        Ok(())
    }

    /// A project whose rules can't be read here ([`Error::RulesUnread`]). Which previews it wants
    /// isn't known: none is made, none goes, and what holds its changes stays. A preview whose
    /// change moved on follows it, so that change says at its new head that nothing was copied
    /// ([`Engine::rules_unread`]).
    pub(super) async fn discover_unread(&self, project_id: &str) -> anyhow::Result<()> {
        match self.workspace.get(roll_workspace::Scope::All, project_id) {
            Ok(_) => {}
            Err(roll_workspace::Error::NotFound(_)) => return self.project_gone(project_id).await,
            Err(e) => return Err(e.into()),
        }
        for r in self.store.rows(Some(project_id))?.into_iter().filter(|r| r.desired == Desired::Active) {
            let Some(change) = &r.change_id else { continue };
            let Some(c) = self.source.change(change).await?.filter(|c| c.open && c.head != r.head) else { continue };
            self.store.update(&r.id, |row| {
                row.head = c.head.clone();
                row.title = c.title.clone();
                row.trusted = c.trusted;
                row.github_pr = c.github_pr;
                row.runs = None;
                row.error = None;
                row.attempts = 0;
                row.next_at = 0;
                if matches!(row.state, State::Ready | State::Sleeping | State::Failed) {
                    row.state = State::Updating;
                }
            })?;
            self.store.log(&r.id, &format!("pushed: {}", short(&c.head)))?;
        }
        Ok(())
    }

    pub(super) async fn discover(&self, project_id: &str, s: &Settings) -> anyhow::Result<()> {
        let project = match self.workspace.get(roll_workspace::Scope::All, project_id) {
            Ok(p) => p,
            Err(roll_workspace::Error::NotFound(_)) => return self.project_gone(project_id).await,
            Err(e) => return Err(e.into()),
        };
        self.follow_domain(project_id).await?;
        // Only repos the project stands for (`Workspace::trusts`): anyone may put any repo on their
        // own canvas, and a preview runs a change's code with the project's secrets.
        let repos: Vec<String> = project.resources.iter().filter(|r| r.kind == roll_workspace::Kind::Repo && self.workspace.trusts(&project, r.kind, &r.r#ref)).map(|r| r.r#ref.clone()).collect();
        // Its rules hold the changes of those repos from their first head, before any preview.
        self.tell_holds(project_id, &repos, Some(s)).await;
        let now = self.store.now_ms()?;
        let mut open: HashMap<String, ChangeInfo> = HashMap::new();
        let mut heads: HashMap<String, Option<String>> = HashMap::new();
        for repo in &repos {
            // A repo gone from roll code (the workspace still names it) has no changes; it must
            // not stop the project's other previews from being followed and deleted.
            let Some(head) = self.source.head(repo, None).await? else {
                heads.insert(repo.clone(), None);
                continue;
            };
            for c in self.source.open_changes(repo).await? {
                open.insert(c.id.clone(), c);
            }
            heads.insert(repo.clone(), Some(head));
        }
        let existing = self.store.rows(Some(project_id))?;
        // Changes that match the rules and have no preview yet. One the project's own filters
        // leave out has none coming: roll code is told, so the project's `required` rules don't
        // hold it at that head (what its author chose still does).
        let holding = !self.rules_held(project_id, s).await.is_empty();
        for c in open.values() {
            let wanted = self.wanted(s, c).await;
            if holding {
                let left = if wanted { None } else { self.left_out_by(s, c).await };
                self.tell_left_out(project_id, c, left).await;
            }
            if !wanted {
                continue;
            }
            if existing.iter().any(|r| r.change_id.as_deref() == Some(&c.id)) || self.store.dismissed(&c.id, &c.head)? {
                continue;
            }
            if has_own_preview(&existing, c) {
                continue;
            }
            let key = match c.github_pr {
                Some(n) => format!("pr{n}"),
                None => format!("c{}", c.number),
            };
            let state = if c.may_run() { State::Creating } else { State::AwaitingApproval };
            let (r, made) = self.store.create(&New {
                project_id: project_id.to_string(),
                key,
                project_name: project.name.clone(),
                repo: c.repo.clone(),
                change_id: Some(c.id.clone()),
                branch: c.branch.clone(),
                number: Some(c.number),
                title: c.title.clone(),
                github_pr: c.github_pr,
                head: c.head.clone(),
                trusted: c.trusted,
                state,
                expires_at: None,
                created_by: "roll".into(),
            })?;
            if made {
                info!(preview = %r.id, change = %c.id, "previews: new preview");
            }
            // The branch it's into, when that isn't the default one: what it's compared with.
            if c.base_branch.is_some() {
                self.store.set_runtime_fact(&r.id, crate::BASE_BRANCH, c.base_branch.as_ref())?;
            }
        }
        self.keep_baseline(&project, &repos, s).await?;
        // What changed for the previews this project has.
        let rows = self.store.rows(Some(project_id))?;
        let has_changes = rows.iter().any(|x| x.change_id.is_some() && x.desired == Desired::Active);
        let branch_previews: Vec<Row> = rows.iter().filter(|x| x.change_id.is_none()).cloned().collect();
        for r in rows {
            if r.desired == Desired::Deleted {
                continue;
            }
            // Only of a repo the project still stands for (`repos`): one taken off its canvas, or
            // no longer trusted, has its previews go rather than keep its secrets and data.
            // A Git URL service's preview stands while the service is on the canvas.
            let stands = match r.repo.strip_prefix("git:") {
                Some(svc) => project.resources.iter().any(|x| x.kind == roll_workspace::Kind::Service && x.r#ref == svc) && self.workspace.trusts(&project, roll_workspace::Kind::Service, svc),
                None => repos.contains(&r.repo),
            };
            if !stands {
                self.mark_deleted(&r.id, if r.repo.starts_with("git:") { "its service is no longer in the project" } else { "its repo is no longer in the project" })?;
                continue;
            }
            // Another project's preview of the branch stopped speaking for it: this one does, at
            // once, from its own node's converge (which ends in a report).
            if let Ok((true, true)) = self.refresh_voice(&r) {
                self.store.update(&r.id, |row| row.next_at = 0)?;
                self.kick();
            }
            // A baseline lasts while there are changes to compare with it.
            let held = r.is_baseline() && has_changes;
            let ttl_ms = s.ttl_hours as i64 * 3_600_000;
            if let Some(change) = &r.change_id {
                // Made in the moment between `roll preview up`'s push (roll code nudges this on
                // one) and its branch's preview: that one stands for it.
                if r.created_by == "roll" && open.get(change).is_some_and(|c| has_own_preview(&branch_previews, c)) {
                    self.mark_deleted(&r.id, "its branch has a preview of its own")?;
                    continue;
                }
                // One made by hand (`roll preview create --change`) isn't the rules' to delete.
                let wanted = match open.get(change) {
                    Some(c) => r.created_by != "roll" || self.wanted(s, c).await,
                    None => false,
                };
                match open.get(change) {
                    Some(c) if wanted => {
                        // Into another branch now (retargeted on its host, or the branch under it
                        // merged and it moved to the default one): compared with that one's
                        // preview from here on, and said so.
                        if self.store.runtime_fact::<String>(&r.id, crate::BASE_BRANCH)? != c.base_branch {
                            self.store.set_runtime_fact(&r.id, crate::BASE_BRANCH, c.base_branch.as_ref())?;
                            let to = c.base_branch.as_deref().unwrap_or("the default branch");
                            self.store.log(&r.id, &format!("its change is into {to} now: its pages are compared with that branch's preview when the project has one"))?;
                            self.compare_with_default_branch(&r).await;
                            self.report(r.clone()).await;
                        }
                        if c.head != r.head || c.title != r.title || c.trusted != r.trusted || c.github_pr != r.github_pr {
                            let moved = c.head != r.head;
                            // A push that touches only ignored paths (since what the services
                            // run) keeps them running; the preview stands for the new head.
                            let keep = moved && matches!(r.state, State::Ready | State::Sleeping) && self.runs_build(&r)? && self.only_ignored(s, &r.repo, r.build(), &c.head).await;
                            let build = r.build().to_string();
                            let (head, title, trusted, pr) = (c.head.clone(), c.title.clone(), c.trusted, c.github_pr);
                            self.store.update(&r.id, |row| {
                                row.head = head.clone();
                                row.title = title.clone();
                                // Trust that dropped (or came) reaches the backend at once: roll
                                // apps keeps a `pv-` environment's untrusted flag itself.
                                if row.trusted != trusted {
                                    row.next_at = 0;
                                }
                                row.trusted = trusted;
                                row.github_pr = pr;
                                if moved {
                                    row.last_active_at = now;
                                    row.next_at = 0;
                                    row.attempts = 0;
                                    if keep {
                                        row.runs = Some(build.clone());
                                    } else {
                                        row.runs = None;
                                        if matches!(row.state, State::Ready | State::Sleeping | State::Failed) {
                                            row.state = State::Updating;
                                        }
                                    }
                                }
                            })?;
                            if moved && keep {
                                self.store.log(&r.id, &format!("pushed: {} (only ignored paths: the services keep running {})", short(&c.head), short(&build)))?;
                            } else if moved {
                                self.store.log(&r.id, &format!("pushed: {}", short(&c.head)))?;
                            }
                        }
                        // Its description names a page (or stopped): heeded once per wording.
                        if self.heed_description(&r, c)? {
                            self.report(self.store.row(&r.id)?).await;
                        }
                        // Queued to land where the project rehearses then, with none at this head:
                        // converged now, not at the next whole converge (the queue lands first).
                        if s.rehearse_when_queued
                            && s.release.is_some()
                            && c.queued
                            && c.head == r.head
                            && r.next_at > now
                            && self.store.runtime_fact::<crate::Rehearsal>(&r.id, "rehearsal")?.is_none_or(|x| x.head != r.build())
                        {
                            self.store.update(&r.id, |row| row.next_at = 0)?;
                        }
                        // Services kept on an earlier head redeploy once the path filters no
                        // longer leave out what changed since (they were edited or removed).
                        if c.head == r.head && let Some(runs) = &r.runs && !self.only_ignored(s, &r.repo, runs, &r.head).await {
                            self.store.update(&r.id, |row| {
                                row.runs = None;
                                row.next_at = 0;
                                if matches!(row.state, State::Ready | State::Sleeping | State::Failed) {
                                    row.state = State::Updating;
                                }
                            })?;
                            self.store.log(&r.id, "the path filters changed: redeploying at the change's head")?;
                        }
                        // An approval (or its loss on a new head) is a change of state.
                        if c.may_run() == (r.state == State::AwaitingApproval) {
                            self.store.update(&r.id, |row| row.next_at = 0)?;
                        }
                    }
                    Some(_) => {
                        self.mark_deleted(&r.id, "the change no longer matches the project's preview rules")?;
                        continue;
                    }
                    None => {
                        let why = match self.source.change(change).await? {
                            Some(c) if c.open => None,
                            Some(_) => Some("the change landed or closed"),
                            None => Some("the change was deleted"),
                        };
                        if let Some(why) = why {
                            self.store.undismiss(change)?;
                            self.mark_deleted(&r.id, why)?;
                            continue;
                        }
                    }
                }
            } else if let Some(branch) = r.branch.as_ref().filter(|_| !r.repo.starts_with("git:")) {
                // A branch preview follows its branch until the branch goes (a Git URL service's
                // follows roll apps' pushes instead: `Engine::git_push`).
                match self.source.head(&r.repo, Some(branch)).await? {
                    None => {
                        self.mark_deleted(&r.id, "the branch was deleted")?;
                        continue;
                    }
                    Some(h) if h != r.head => {
                        self.store.update(&r.id, |row| {
                            row.head = h.clone();
                            row.last_active_at = now;
                            row.next_at = 0;
                            if matches!(row.state, State::Ready | State::Sleeping | State::Failed) {
                                row.state = State::Updating;
                            }
                        })?;
                        self.store.log(&r.id, &format!("pushed: {}", short(&h)))?;
                    }
                    Some(_) => {}
                }
            }
            let kept_until = self.store.kept_until(&r.id)?.filter(|t| *t > now);
            let kept = kept_until.is_some();
            if !kept && !held && (r.expires_at.is_some_and(|t| t <= now) || r.last_active_at + ttl_ms <= now) {
                // An open change gets a preview again on its next push, not before.
                if let Some(change) = &r.change_id {
                    self.store.dismiss(change, &r.head)?;
                }
                self.mark_deleted(&r.id, &format!("unused for {} hours (ttl)", s.ttl_hours))?;
                continue;
            }
            // Close to going: say when, once (the change, its pull request, the sheet); used or
            // kept again, take it back.
            let goes = if held { None } else { goes_soon(r.last_active_at, r.expires_at, kept_until, s.ttl_hours, now) };
            if goes != self.store.goes_at(&r.id)? {
                self.store.set_goes_at(&r.id, goes)?;
                if let Some(at) = goes {
                    let unless = if use_extends(r.last_active_at, r.expires_at, s.ttl_hours, at) { "unless it's opened or kept" } else { "unless it's kept" };
                    self.store.log(&r.id, &format!("it goes in {} {unless}", in_words(at - now)))?;
                }
                self.store.update(&r.id, |row| row.next_at = 0)?;
            }
            // Its Neon branch expires by itself a while after it's expected to go: pushed back as
            // that moves (used, kept). Best effort: the next discovery asks again.
            if let Err(e) = self.renew_neon(&r, s, held, now).await {
                warn!(preview = %r.id, error = %format!("{e:#}"), "previews: pushing back a Neon branch's expiry");
            }
            // When this is next due whatever is heard of the project: its warning's start, then
            // its end, read by the pass at that time (`Store::discover_due`), not at the sweep.
            // One a baseline's changes hold has none: their going is heard. One used since is
            // left due early (its project is discovered then, and this moves on): only a time
            // that's missing, has come, or is later than it should be is written, so using a
            // preview costs no write here.
            let due = (!held).then(|| discover_at(r.last_active_at, r.expires_at, kept_until, s.ttl_hours, now));
            let keeps = match (r.discover_at, due) {
                (Some(had), Some(due)) => had > now && had <= due,
                (had, due) => had == due,
            };
            if !keeps {
                self.store.update(&r.id, |row| row.discover_at = due)?;
            }
            // Unused for a while, nothing running: let the branches drop what they keep warm.
            if r.last_active_at + IDLE_AFTER_MS <= now && matches!(r.state, State::Ready | State::Sleeping) && !self.store.idled(&r.id)? {
                let running = crate::awake(&self.store.services(&r.id)?);
                if !running {
                    for res in self.store.resources(&r.id)? {
                        let (Some(branch), Ok(b)) = (&res.r#ref, self.brancher(res.kind)) else { continue };
                        if let Err(e) = b.idle(&res.parent, branch).await {
                            warn!(preview = %r.id, kind = res.kind.as_str(), error = %e, "previews: idling a branch");
                        }
                    }
                    self.store.set_idled(&r.id, true)?;
                    self.store.log(&r.id, "idle for an hour: its branches went cold")?;
                }
            }
            // Production's browser checks on this head, read until each has run.
            if r.state == State::Ready {
                self.read_browser_checks(&r, now).await;
            }
            // The changes its other repos were paired with (`@roll preview with …`): followed, and
            // let go of when they land or close.
            if self.follow_with(&r, &repos).await? {
                self.kick();
            }
            // A service from another repo of the project follows the change it was paired with,
            // else that repo's branch of the same name, else its default branch.
            let mut stale = false;
            for svc in self.store.services(&r.id)? {
                if svc.repo == r.repo || !heads.contains_key(&svc.repo) {
                    continue;
                }
                let want = self.other_head(&r, &svc.repo, heads.get(&svc.repo).cloned()).await?;
                if want.is_some() && want.as_deref() != svc.revision.as_deref() {
                    stale = true;
                    break;
                }
            }
            // A reset that's due, or the usage reading that's due, makes it converge too. A settled
            // one, asleep or running, between its whole converges (`settled_every`) only has its
            // usage read (as Render and Vercel meter previews without touching them): roll secrets,
            // its branches' products and its services aren't asked; over its size cap, it converges
            // to sleep there. A deploy, a reset, a refresh or a service failing converges at once.
            let reset_due = s.reset_every_hours > 0 && r.last_reset_at.unwrap_or(r.created_at) + s.reset_every_hours as i64 * 3_600_000 <= now;
            let usage_due = self.usage_read.lock().get(&r.id).is_none_or(|t| *t + self.cfg.usage_every.as_millis() as i64 <= now);
            let whole_due = self.converged_at.lock().get(&r.id).is_none_or(|t| *t + self.cfg.settled_every.as_millis() as i64 <= now);
            if r.next_at == SETTLED && (stale || reset_due || (usage_due && whole_due)) {
                self.store.update(&r.id, |row| row.next_at = 0)?;
            } else if r.next_at == SETTLED && usage_due {
                if let Err(e) = self.read_usage(&r, now).await {
                    warn!(preview = %r.id, error = %e, "previews: reading a sleeping preview's usage");
                }
                if self.over_cap(&r.id, s.max_bytes)?.is_some() {
                    self.store.update(&r.id, |row| row.next_at = 0)?;
                }
            }
        }
        // Slots: the oldest queued previews start as others go.
        let rows = self.store.rows(Some(project_id))?;
        // A fork waiting for approval holds no slot: spam PRs can't block the project's previews.
        // Nor does the baseline: it's there for the changes.
        let busy = rows.iter().filter(|r| r.desired == Desired::Active && !r.is_baseline() && !matches!(r.state, State::Queued | State::AwaitingApproval)).count();
        let mut free = (s.max_previews as usize).saturating_sub(busy);
        // The month's budget: once spent, no new preview starts this month.
        let month = crate::store::month_start(self.store.now_ms()?);
        let spent: f64 = self.store.spent(project_id, month)? + rows.iter().filter_map(|r| self.store.cost(r).ok()).map(|c| c.month_to_date_usd).sum::<f64>();
        let over_budget = s.max_usd_month > 0.0 && spent >= s.max_usd_month;
        self.budget_alert(&project, &repos, s, spent, month).await;
        // `budget_action: "sleep"`: the spent budget holds the project's previews asleep, until
        // it's raised or the month ends.
        if let Err(e) = self.budget_hold(&project, &repos, s, spent, month).await {
            warn!(project = %project.id, error = %e, "previews: the spent budget's hold (tried again next pass)");
            self.want(&project.id);
        }
        self.masking_notice(&project, &repos, &rows).await;
        if over_budget {
            free = 0;
        }
        let mut queued: Vec<&Row> = rows.iter().filter(|r| r.desired == Desired::Active && r.state == State::Queued).collect();
        queued.sort_by_key(|r| r.created_at);
        for r in queued {
            if r.is_baseline() {
                if over_budget {
                    continue;
                }
            } else if free == 0 {
                continue;
            } else {
                free -= 1;
            }
            self.store.update(&r.id, |row| {
                row.state = State::Creating;
                row.next_at = 0;
            })?;
        }
        // New previews beyond the limit wait.
        let rows = self.store.rows(Some(project_id))?;
        let (baselines, mut active): (Vec<&Row>, Vec<&Row>) =
            rows.iter().filter(|r| r.desired == Desired::Active && !matches!(r.state, State::Queued | State::AwaitingApproval)).partition(|r| r.is_baseline());
        active.sort_by_key(|r| r.created_at);
        let limit = if over_budget { 0 } else { s.max_previews as usize };
        let unstarted_baselines = baselines.into_iter().filter(|_| over_budget);
        for r in active.iter().skip(limit).copied().chain(unstarted_baselines) {
            if r.state == State::Creating && self.store.resources(&r.id)?.iter().all(|x| x.r#ref.is_none()) {
                self.store.update(&r.id, |row| row.state = State::Queued)?;
                let why = if over_budget {
                    format!("waiting: the project's previews have cost ${spent:.2} this month, its max_usd_month")
                } else {
                    format!("waiting: the project has {} previews (max_previews)", s.max_previews)
                };
                self.store.log(&r.id, &why)?;
            }
        }
        Ok(())
    }

    /// The project's baseline (`checks.baseline`): with screenshots on, a preview of a repo's
    /// default branch, made once the project has a change preview to compare with it, and deleted
    /// when the rule is off. One per project, of the first repo (of `repos`, the ones it stands
    /// for) with a change preview: every preview runs all the project's services, so one default
    /// branch stands for them all. A preview of that branch someone made serves too.
    async fn keep_baseline(&self, project: &roll_workspace::Project, repos: &[String], s: &Settings) -> anyhow::Result<()> {
        let rows: Vec<Row> = self.store.rows(Some(&project.id))?.into_iter().filter(|r| r.desired == Desired::Active).collect();
        // roll apps' services can't be screenshotted yet: a baseline there would cost and never compare.
        let on_apps = !self.apps.screenshots_apps() && matches!(self.apps.catalog(&project.id).await, Ok(Some(c)) if !c.is_empty());
        let why = if !(s.checks.screenshot && s.checks.baseline) {
            Some("the project's baseline rule is off")
        } else if on_apps {
            Some("its services run on roll apps, whose pages roll can't screenshot yet")
        } else {
            None
        };
        if let Some(why) = why {
            for r in rows.iter().filter(|r| r.is_baseline()) {
                self.mark_deleted(&r.id, why)?;
            }
            return Ok(());
        }
        let changed = |repo: &String| rows.iter().any(|r| r.change_id.is_some() && &r.repo == repo && r.state != State::AwaitingApproval);
        let Some(repo) = repos.iter().find(|repo| changed(repo)) else { return Ok(()) };
        let Some(default) = self.source.default_branch(repo).await? else { return Ok(()) };
        if rows.iter().any(|r| r.is_baseline() || (r.change_id.is_none() && &r.repo == repo && r.branch.as_deref() == Some(default.as_str()))) {
            return Ok(());
        }
        let Some(head) = self.source.head(repo, Some(&default)).await? else { return Ok(()) };
        let (r, made) = self.store.create(&New {
            project_id: project.id.clone(),
            key: default.clone(),
            project_name: project.name.clone(),
            repo: repo.clone(),
            change_id: None,
            branch: Some(default.clone()),
            number: None,
            title: format!("{repo}@{default}"),
            github_pr: None,
            head,
            trusted: true,
            state: State::Creating,
            expires_at: None,
            created_by: crate::store::BASELINE_BY.into(),
        })?;
        if made {
            info!(preview = %r.id, repo = %repo, "previews: the project's baseline");
            self.store.log(&r.id, &format!("the project's baseline: its changes' screenshots are compared with {default}'s (checks.baseline)"))?;
        }
        Ok(())
    }

    /// The project's `required` rules that hold a change here ([`Settings::required_rules_here`]):
    /// all of them but a visual review where no browser runs beside a preview. What runs the
    /// project's code decides that, read only when it matters; when it can't be read every rule
    /// holds (a rule is never let go of on an error).
    pub(super) async fn rules_held(&self, project_id: &str, s: &Settings) -> Vec<String> {
        let all = s.required_rules();
        if !all.iter().any(|rule| rule == "visual") {
            return all;
        }
        match self.apps.can(project_id).await {
            Ok(can) => s.required_rules_here(&can),
            Err(e) => {
                warn!(project = %project_id, error = %e, "previews: reading what this server's runtime can keep (its rules all hold meanwhile)");
                all
            }
        }
    }

    /// Tell roll code which of the project's rules (`s`; `None`: none, its previews off or the
    /// project gone) hold the changes of the repos it stands for (`repos`), told again only when
    /// that changes (or after a restart, or after discovering was another node's job). A failure is
    /// told again on the next pass.
    pub(super) async fn tell_holds(&self, project_id: &str, repos: &[String], s: Option<&Settings>) {
        let rules = match s {
            Some(s) => self.rules_held(project_id, s).await,
            None => Vec::new(),
        };
        let mut repos = if rules.is_empty() { Vec::new() } else { repos.to_vec() };
        repos.sort();
        repos.dedup();
        let now = (repos, rules);
        if self.holds_told.lock().get(project_id) == Some(&now) {
            return;
        }
        match self.source.hold(project_id, &now.0, &now.1).await {
            Ok(()) => {
                self.holds_told.lock().insert(project_id.to_string(), now);
            }
            Err(e) => {
                warn!(project = %project_id, error = %e, "previews: telling roll code the rules that hold the project's changes");
                self.want(project_id);
            }
        }
    }

    /// Tell roll code whether the project's filters leave change `c` out at its head (`why`),
    /// told again only when that changes (or after a restart, or after discovering was another
    /// node's job). A failure is told again on the next pass.
    async fn tell_left_out(&self, project_id: &str, c: &ChangeInfo, why: Option<String>) {
        let now = why.map(|w| (c.head.clone(), w));
        let key = (project_id.to_string(), c.id.clone());
        if self.left_out_told.lock().get(&key) == Some(&now) {
            return;
        }
        match self.source.left_out(project_id, &c.id, now.as_ref().map(|(h, w)| (h.as_str(), w.as_str()))).await {
            Ok(()) => {
                let mut told = self.left_out_told.lock();
                if told.len() >= super::LEFT_OUT_KEPT {
                    told.clear();
                }
                told.insert(key, now);
            }
            Err(e) => {
                warn!(project = %project_id, change = %c.id, error = %e, "previews: telling roll code the project's filters leave a change out");
                self.want(project_id);
            }
        }
    }

    pub fn mark_deleted(&self, id: &str, why: &str) -> Result<Row> {
        let r = self.store.update(id, |row| {
            row.desired = Desired::Deleted;
            row.next_at = 0;
            row.attempts = 0;
        })?;
        self.store.log(id, &format!("deleting: {why}"))?;
        self.want(&r.project_id);
        self.kick();
        Ok(r)
    }

}

/// Whether `c`'s branch has a preview of its own among `rows` (`roll preview up`'s, or one made by
/// hand): then that one stands for the change, which gets no second.
fn has_own_preview(rows: &[Row], c: &ChangeInfo) -> bool {
    // Only `roll preview up`'s branches (`preview/<who>/<name>`): a preview made by hand of a pull
    // request's own branch never takes that pull request's preview (and its reports) away.
    c.branch.as_deref().is_some_and(|b| b.starts_with("preview/"))
        && rows.iter().any(|r| r.change_id.is_none() && r.desired == Desired::Active && r.repo == c.repo && r.branch.is_some() && r.branch == c.branch)
}

impl Engine {
    /// The page `c`'s description says it's about (its `Preview:` line), heeded when the line
    /// reads otherwise than when it was last heeded: a new word is the change's page from now on
    /// (over one a comment said before it), and a line that went puts the first page back. A word
    /// that isn't a page of the preview changes nothing and is said in the activity. Its author's
    /// text: a change from outside the repo is heeded only while its head may run. `true` when
    /// the page moved.
    pub(super) fn heed_description(&self, r: &Row, c: &ChangeInfo) -> Result<bool> {
        if !c.may_run() {
            return Ok(false);
        }
        let (was, said) = self.store.page(&r.id)?;
        if said == c.description_page {
            return Ok(false);
        }
        let now = match c.description_page.as_deref().map(crate::page::check) {
            None => None,
            Some(Ok(page)) => page,
            Some(Err(why)) => {
                self.store.log(&r.id, &format!("its description's Preview: line changes nothing: {why}"))?;
                self.store.set_page_said(&r.id, c.description_page.as_deref())?;
                return Ok(false);
            }
        };
        self.store.set_page_said(&r.id, c.description_page.as_deref())?;
        if now == was {
            return Ok(false);
        }
        self.store.set_page(&r.id, now.as_deref())?;
        self.store.log(&r.id, &match &now {
            Some(p) => format!("its description says the page this change is about: {p}"),
            None => "its description names no page any more: its first page again".to_string(),
        })?;
        Ok(true)
    }
}
