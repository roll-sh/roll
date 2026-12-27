//! roll code as previews see it: changes, branch heads and `roll.toml` services, read from
//! `code_control::Code`; previews reported back onto their change (`Change.preview`, which roll
//! code's GitHub outbox turns into the pull request's comment, commit status and deployment).

use crate::engine::Engine;
use crate::ports::{ChangeInfo, GithubRepo, ServiceSpec, Source};
use crate::runtime::Trees;
use crate::settings::Settings;
use crate::{Kind, Preview, State};
use async_trait::async_trait;
use code_control::model::{
    ChangeState, PreviewEnvironment, PreviewGithub, PreviewPostgres, PreviewRedis, PreviewResourceLink, PreviewServiceLink, PreviewState, RepoRow,
};
use code_control::{Code, PreviewBackend};
use code_preview::isolation::{Isolation, Job};
use code_preview::RollToml;
use code_preview::config::PreviewSpec;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::broadcast;

/// Services read from a revision's `roll.toml`, kept per (repo, revision).
const SPEC_CACHE: usize = 512;

/// Work items named by `work` events and not asked about yet: past this many, every note's item
/// is read instead.
const WORK_CHANGED_KEPT: usize = 1024;

/// Repos named by events and not asked about yet: past this many, every project is discovered
/// instead.
const REPOS_CHANGED_KEPT: usize = 1024;

/// The branch a roll code `push` event's push took, and who pushed it: a person's handle only (an
/// agent machine's push names no one to tell of a note). A push to `refs/land/<branch>` lands on
/// that branch.
fn branch_push(data: &serde_json::Value) -> Option<(String, String)> {
    let r#ref = data["ref"].as_str()?;
    let branch = r#ref.strip_prefix("refs/heads/").or_else(|| r#ref.strip_prefix("refs/land/"))?;
    let pusher = data["pusher"].as_str().filter(|p| !p.is_empty() && !p.contains(':'))?;
    (data["accepted"] == true && data["after"].is_string()).then(|| (branch.to_string(), pusher.to_string()))
}

/// The events that wake the engine: a change opened, pushed to, queued, approved, landed or
/// closed and a git push to any branch (a branch preview follows its branch with no change to say
/// so), whose repo's projects are discovered, and a work item, which only its notes follow.
const WAKES: [&str; 3] = ["change", "push", "work"];

/// roll code's refusal of an ask as previews answers it: the same status and words (a person who
/// can't write the change's repo is its 403, a bot they can't ask its 404, too many comments a
/// minute its 429).
fn code_refusal(e: code_control::Error) -> crate::Error {
    use code_control::Error as E;
    match e {
        E::NotFound(_) => crate::Error::NotFound(e.to_string()),
        E::Invalid(m) | E::Unprocessable(m) => crate::Error::BadRequest(m),
        E::Conflict(m) => crate::Error::Conflict(m),
        E::Forbidden(m) => crate::Error::Forbidden(m),
        E::Unauthorized => crate::Error::Forbidden(roll_auth::person_only::COMMENTS.into()),
        E::Coded(429, _, m) => crate::Error::TooMany(m),
        E::Coded(413, _, m) => crate::Error::BadRequest(m),
        E::Coded(403, _, m) => crate::Error::Forbidden(m),
        other => crate::Error::Internal(other.to_string()),
    }
}

pub struct CodeSource {
    code: Arc<Code>,
    nudge: broadcast::Sender<()>,
    specs: Mutex<HashMap<(String, String), Vec<ServiceSpec>>>,
    /// The work items that finished since the engine last asked ([`Source::work_changed`]):
    /// their numbers, and whether some went unheard.
    work_changed: Arc<Mutex<(HashSet<u64>, bool)>>,
    /// The repos those events named since the engine last asked ([`Source::repos_changed`]):
    /// their ids, and whether some went unheard.
    repos_changed: Arc<Mutex<(HashSet<String>, bool)>>,
    /// Who last pushed each branch since the engine last asked, by (repo id, branch)
    /// ([`crate::ports::ReposChanged::pushes`]).
    pushes: Arc<Mutex<HashMap<(String, String), String>>>,
    /// Whether this deployment's previews build a repo's own Dockerfile
    /// ([`code_preview::Isolation::builds_images`]): a repo that has one is suggested
    /// `dockerfile` only then.
    builds_images: std::sync::atomic::AtomicBool,
}

/// Name each message's repo for the engine's next pass and nudge it; one that went unheard
/// (lag) names every repo.
fn follow<T: Clone + Send + 'static>(
    mut rx: broadcast::Receiver<T>,
    repo: fn(&T) -> &String,
    name: impl Fn(Option<&str>) + Send + 'static,
    nudge: broadcast::Sender<()>,
) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(m) => name(Some(repo(&m))),
                Err(broadcast::error::RecvError::Lagged(_)) => name(None),
                Err(broadcast::error::RecvError::Closed) => return,
            }
            let _ = nudge.send(());
        }
    });
}

impl CodeSource {
    /// Follow roll code: its `change` and `push` events, its landings and branches set without
    /// either (a GitHub mirror's) nudge the engine and
    /// name their repo for its next pass, which discovers only that repo's projects (the
    /// reconciler reads the database itself, so a dropped event costs one sweep at most,
    /// `engine::Config::discover_every`), and a `work` event of an item done or closed nudges it
    /// and names the item (a dropped one costs the notes' sweep, `FIXED_NOTES_SWEPT_EVERY`).
    pub fn new(code: Arc<Code>) -> Arc<CodeSource> {
        let (nudge, _) = broadcast::channel(16);
        let mut events = code.subscribe();
        let tx = nudge.clone();
        let work_changed: Arc<Mutex<(HashSet<u64>, bool)>> = Arc::default();
        let changed = work_changed.clone();
        let repos_changed: Arc<Mutex<(HashSet<String>, bool)>> = Arc::default();
        let repos = repos_changed.clone();
        let pushes: Arc<Mutex<HashMap<(String, String), String>>> = Arc::default();
        let pushed = pushes.clone();
        let name = move |repo: Option<&str>| {
            let mut repos = repos.lock();
            match repo {
                Some(id) if repos.0.len() < REPOS_CHANGED_KEPT || repos.0.contains(id) => {
                    repos.0.insert(id.to_string());
                }
                // Too many to keep, or some went unheard: every project.
                _ => repos.1 = true,
            }
        };
        // Landings (a default branch other repos' services and the baseline follow), and branches
        // set outside a landing with no event of their own (a GitHub mirror's branch, which a
        // branch preview follows), as roll code's store says them on this node: only a nudge
        // here too.
        follow(code.store.subscribe_all(), |l| &l.repo, name.clone(), nudge.clone());
        follow(code.store.subscribe_refs(), |m| &m.repo, name.clone(), nudge.clone());
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(e) if WAKES.contains(&e.kind) => {
                        if e.kind != "work" {
                            name(Some(&e.repo_id));
                        }
                        if e.kind == "push"
                            && let Some((branch, pusher)) = branch_push(&e.data)
                        {
                            let mut pushed = pushed.lock();
                            let key = (e.repo_id.clone(), branch);
                            if pushed.len() < REPOS_CHANGED_KEPT || pushed.contains_key(&key) {
                                pushed.insert(key, pusher);
                            }
                        }
                        // Only a finished item resolves a note: claims, leases and edits name
                        // nothing. An event that doesn't say counts as one that might.
                        if e.kind == "work" && e.data["state"].as_str().is_none_or(|s| s == "done" || s == "closed") {
                            let mut changed = changed.lock();
                            match e.data["number"].as_u64() {
                                Some(n) if changed.0.len() < WORK_CHANGED_KEPT => {
                                    changed.0.insert(n);
                                }
                                _ => changed.1 = true,
                            }
                        }
                        let _ = tx.send(());
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        changed.lock().1 = true;
                        name(None);
                        let _ = tx.send(());
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        Arc::new(CodeSource { code, nudge, specs: Mutex::new(HashMap::new()), work_changed, repos_changed, pushes, builds_images: Default::default() })
    }

    /// Whether the runtime these previews run on builds images, for what's suggested.
    pub fn builds_images(&self, yes: bool) {
        self.builds_images.store(yes, std::sync::atomic::Ordering::Relaxed);
    }

    /// The repo a project's canvas (or a preview's record) names, renamed since or not: the canvas
    /// keeps the name it was given ([`Code::find_repo_following`]).
    fn repo(&self, full: &str) -> anyhow::Result<RepoRow> {
        let (owner, name) = full.split_once('/').ok_or_else(|| anyhow::anyhow!("{full:?} isn't owner/name"))?;
        Ok(self.code.find_repo_following(owner, name)?)
    }

    /// A project's own event (`kind`: `budget`, `masking`) as `{<kind>: data, dashboard_url}`,
    /// to each of its repos. A repo gone from roll code has nobody to tell; anything else fails,
    /// to be tried again.
    fn project_event(&self, repos: &[String], project: &str, kind: &'static str, data: serde_json::Value) -> anyhow::Result<()> {
        let web = self.code.config.web_url.trim_end_matches('/');
        let dashboard = (!web.is_empty()).then(|| format!("{web}/dashboard/projects/{project}/previews"));
        for full in repos {
            let repo = match self.repo(full) {
                Ok(r) => r,
                Err(e) if e.downcast_ref::<code_control::Error>().is_some_and(|e| matches!(e, code_control::Error::NotFound(_))) => continue,
                Err(e) => return Err(e),
            };
            self.code.emit_project(&repo.id, kind, serde_json::json!({ kind: data, "dashboard_url": dashboard }))?;
        }
        Ok(())
    }

    fn info(&self, repo: &RepoRow, c: &code_control::model::Change) -> ChangeInfo {
        let head = self.code.store.resolve(&repo.id, &c.head).ok().flatten().map(|cs| cs.to_string()).unwrap_or_else(|| c.head.clone());
        ChangeInfo {
            id: c.id.clone(),
            repo: repo.full_name(),
            number: c.number as i64,
            title: c.title.clone(),
            branch: c.branch.clone(),
            base_branch: c.base_branch.clone(),
            head,
            open: matches!(c.state, ChangeState::Open | ChangeState::Queued | ChangeState::Conflict),
            queued: c.state == ChangeState::Queued,
            draft: c.draft,
            labels: c.labels.clone(),
            trusted: c.trusted,
            approved: c.run_approved,
            author: c.author.clone(),
            verified_author: c.github_author.clone(),
            host: c.origin.as_ref().map(|o| o.host.as_str().to_string()),
            // A change roll code made from a host's merge request is named as the host shows its
            // opener (`hosts::ingest::upsert_change`; the host's own name, `gitlab`, until it
            // read them): a name on that host, not the change's own author. A change pushed to
            // roll that a merge request adopted keeps its own.
            author_from_host: c.origin.as_ref().is_some_and(|o| {
                c.author == o.host.as_str() || o.author.as_deref() == Some(c.author.as_str()) || c.github_author.as_deref() == Some(c.author.as_str())
            }),
            github_pr: c.github_pr.map(|n| n as i64),
            owner_id: repo.owner_id.clone(),
            description_page: crate::page::in_description(&c.body),
        }
    }

    fn summary(&self, p: &Preview, s: &Settings) -> code_control::model::Preview {
        let state = match p.state {
            State::Ready => PreviewState::Running,
            State::Sleeping => PreviewState::Sleeping,
            State::Failed => PreviewState::Failed,
            _ => PreviewState::Creating,
        };
        let pg = p.resources.iter().find(|r| r.kind == Kind::Postgres).and_then(|r| r.r#ref.clone().map(|b| PreviewPostgres { project_id: r.parent.clone(), branch_id: b }));
        let redis = p.resources.iter().find(|r| r.kind == Kind::Redis).and_then(|r| r.r#ref.clone().map(|db_id| PreviewRedis { db_id, parent_id: None }));
        let web = self.code.config.web_url.trim_end_matches('/');
        code_control::model::Preview {
            state,
            // Plain URLs: the change, its pull request and repo webhooks can be public, so the
            // access token never goes there (roll's own surfaces hand out `share_url`).
            url: p.url.clone(),
            postgres: pg,
            redis,
            error: p.error.clone(),
            created_at: p.created_at / 1000,
            environment: Some(PreviewEnvironment {
                id: p.id.clone(),
                slug: p.slug.clone(),
                state: p.state.as_str().to_string(),
                // As its pictures' links: `link` and `team` ask for something first.
                open: s.access == crate::settings::Access::Public,
                page: p.page.clone(),
                // What there is to open: a worker has no URL.
                services: p
                    .services
                    .iter()
                    .filter(|x| !x.worker)
                    .map(|x| PreviewServiceLink { name: x.name.clone(), url: x.url.clone(), state: x.state.as_str().to_string() })
                    .collect(),
                resources: p.resources.iter().map(|x| PreviewResourceLink {
                        kind: x.kind.as_str().to_string(),
                        parent: x.parent.clone(),
                        r#ref: x.r#ref.clone(),
                        data: Some(match x.data {
                            crate::Data::None => "none",
                            crate::Data::Masked => "masked",
                            crate::Data::Real => "real",
                        }.into()),
                    }).collect(),
                // As precise as the comment shows: a usage reading that moves a cost by a hair
                // doesn't make a new event for every webhook and the pull request.
                sleeping_usd_month: (p.cost.sleeping_usd_month * 100.0).round() / 100.0,
                active_usd_hour: (p.cost.active_usd_hour * 1000.0).round() / 1000.0,
                dashboard_url: (!web.is_empty()).then(|| format!("{web}/dashboard/projects/{}/previews?preview={}", p.project, p.id)),
                github: PreviewGithub { comment: s.github.comment, status: s.github.status, deployment: s.github.deployment },
                head: Some(p.head.clone()),
                schema_changes: p.schema_changes.clone(),
                schema_overlaps: p.schema_overlaps.iter().map(|o| (o.branch.clone(), o.tables.clone())).collect(),
                schema_risks: p.schema_risks.clone(),
                release_ms: p.release.as_ref().map(|x| x.ms),
                release_locks: p.release.as_ref().map(|x| x.locks.iter().map(|l| (l.table.clone(), l.mode.clone(), l.ms)).collect()).unwrap_or_default(),
                release_before_ms: p.release.as_ref().and_then(|x| x.before_ms),
                main_on_change: p.main_on_change.as_ref().filter(|m| m.error.is_none()).map(|m| code_control::model::PreviewMainOnChange { asked: m.pages.len() as u32, broke: m.pages.iter().filter(|x| x.broke()).map(|x| (x.path.clone(), x.status, x.main_status)).collect() }),
                expires_at: p.goes_at,
                // Which change's head each paired repo's services run.
                with: p
                    .with
                    .iter()
                    .map(|w| code_control::model::PreviewWith {
                        services: p.services.iter().filter(|x| x.repo == w.repo).map(|x| x.name.clone()).collect(),
                        change: w.label(),
                        head: w.head.clone(),
                        url: w.url.clone(),
                    })
                    .collect(),
                base_change: p.base_change.as_ref().map(|b| code_control::model::PreviewBaseChange { branch: b.branch.clone(), percent: b.percent, phone_percent: b.phone_percent, load_ms: b.load_ms, lcp_ms: b.lcp_ms, a11y_added: b.a11y_added, errors_added: b.errors_added,
                    text: b.text.as_ref().map(|t| code_control::model::PreviewTextDiff { added: t.added.clone(), removed: t.removed.clone(), added_n: t.added_n, removed_n: t.removed_n }),
                    links_added: b.links_added,
                    api: b.api.as_ref().map(|t| code_control::model::PreviewTextDiff { added: t.added.clone(), removed: t.removed.clone(), added_n: t.added_n, removed_n: t.removed_n }),
                    api_breaking: b.api_breaking.clone(),
                    api_unread: b.api_unread,
                    endpoints: b
                        .endpoints
                        .iter()
                        .map(|x| code_control::model::PreviewEndpoint {
                            path: x.path.clone(),
                            ms: x.ms,
                            status: x.status,
                            main_ms: x.main_ms,
                            slower: x.slower(),
                            shape_changes: x.shape_changes.iter().map(|c| code_control::model::PreviewShapeChange { path: c.path.clone(), main: c.main.clone(), now: c.now.clone() }).collect(),
                        })
                        .collect(),
                    seo_added: b.seo_added }),
                regressions: p.regressions.clone(),
                release_checks: p.release_checks.clone(),
                rehearsal: p.rehearsal.as_ref().map(|x| code_control::model::PreviewRehearsal { ok: x.ok, error: x.error.clone() }),
                regressions_accepted_by: p.regressions_accepted.as_ref().map(|a| a.by.clone()),
                speed_budget: Some(code_control::model::PreviewSpeedBudget { load_ms: s.checks.budget.load_ms, bytes: s.checks.budget.bytes, lcp_ms: s.checks.budget.lcp_ms, cls: s.checks.budget.cls })
                    .filter(|b| b.load_ms > 0 || b.bytes > 0 || b.lcp_ms > 0 || b.cls > 0.0),
                pages: p
                    .pages
                    .iter()
                    .map(|x| code_control::model::PreviewPageCheck {
                        path: x.path.clone(),
                        errors: x.errors,
                        percent: x.percent,
                        base_percent: x.base_percent,
                        a11y_problems: x.a11y.as_ref().map(|a| a.problems()),
                        seo: x.a11y.as_ref().and_then(|a| a.seo.as_ref()).map(|s| s.problems().into_iter().map(String::from).collect()).unwrap_or_default(),
                        broken_links: x.links.as_ref().map(|l| l.broken.iter().map(|b| code_control::model::PreviewBrokenLink { path: b.path.clone(), status: b.status }).collect()).unwrap_or_default(),
                        a11y_added: x.against.as_ref().and_then(|a| a.a11y_added),
                        links_added: x.against.as_ref().and_then(|a| a.links_added),
                        step: x.step.clone(),
                    })
                    .collect(),
                visual_review: p.visual_review.as_ref().map(|v| code_control::model::PreviewVisualReview {
                    state: match v.state {
                        crate::VisualState::Unchanged => "unchanged",
                        crate::VisualState::Changed => "changed",
                        crate::VisualState::Accepted => "accepted",
                        crate::VisualState::Refused => "refused",
                    }
                    .into(),
                    branch: v.branch.clone(),
                    // As precise as the status says.
                    percent: (v.percent * 10.0).round() / 10.0,
                    by: v.by.clone(),
                    required: v.required,
                    head: Some(v.head.clone()).filter(|h| !h.is_empty()),
                    pages: v
                        .pages
                        .iter()
                        .map(|p| code_control::model::PreviewPageReview { path: p.path.clone(), percent: (p.percent * 10.0).round() / 10.0, by: p.by.clone(), unstable: p.unstable, failed: p.failed.as_ref().map(crate::flows::FlowFailure::said) })
                        .collect(),
                    untaken: v.untaken,
                    reason: v.reason.clone(),
                    flows: v
                        .flows
                        .iter()
                        .map(|f| code_control::model::PreviewFlowResult {
                            name: f.name.clone(),
                            engine: f.engine.clone(),
                            state: serde_json::to_value(f.state).ok().and_then(|s| s.as_str().map(str::to_string)).unwrap_or_default(),
                            step: f.failed.as_ref().map(|x| x.step),
                            why: f.failed.as_ref().map(|x| x.why.clone()).or_else(|| f.stop.clone()),
                            retried: f.retried.as_ref().map(crate::flows::FlowFailure::said),
                            steady_on_main: f.steady_on_main,
                            kept_from: f.kept_from.clone(),
                            kept_why: f.kept_why.and_then(|w| serde_json::to_value(w).ok()).and_then(|w| w.as_str().map(str::to_string)),
                            sign_in: f.sign_in.clone(),
                            quarantined: f.quarantined.map(|q| [q.flaky, q.runs]),
                        })
                        .collect(),
                    engines_missed: v
                        .engines_missed
                        .iter()
                        .map(|m| code_control::model::PreviewEngineMissed { engine: m.engine.clone(), why: serde_json::to_value(m.why).ok().and_then(|w| w.as_str().map(str::to_string)).unwrap_or_default() })
                        .collect(),
                }),
                sign_off: p.sign_off.as_ref().map(|x| code_control::model::PreviewSignOff {
                    state: match x.state {
                        crate::SignOffState::Pending => "pending",
                        crate::SignOffState::Nobody => "nobody",
                        crate::SignOffState::Waiting => "waiting",
                        crate::SignOffState::Signed => "signed",
                    }
                    .into(),
                    required: x.required,
                    head: x.head.clone(),
                    signed: x.people.iter().filter(|p| p.at.is_some()).map(|p| p.name.clone()).collect(),
                    waiting: x.people.iter().filter(|p| p.at.is_none() && p.not_asked.is_none()).map(|p| p.name.clone()).collect(),
                }),
                page_a11y: p.page_a11y.as_ref().map(|a| code_control::model::PreviewPageA11y {
                    issues: a.issues.iter().map(|i| code_control::model::PreviewA11yIssue { kind: i.kind.clone(), count: i.count, first: i.first.clone(), impact: i.impact.clone(), help: i.help.clone() }).collect(),
                    lang: a.lang,
                    title: a.title,
                    seo: a.seo.as_ref().map(|s| s.problems().into_iter().map(String::from).collect()).unwrap_or_default(),
                }),
                regressions_compared: p.regressions_compared,
                base_branch: p.base_branch.clone(),
                slower_routes: p.slower_routes.as_ref().map(|s| code_control::model::PreviewSlowerRoutes {
                    branch: s.branch.clone(),
                    routes: s.routes.iter().map(|x| code_control::model::PreviewSlowerRoute { name: x.name.clone(), p50_ms: x.p50_ms, main_p50_ms: x.main_p50_ms, grew: x.grew.as_ref().map(|g| (g.span.clone(), g.ms, g.main_ms)), budget_ms: x.budget_ms }).collect(),
                }),
                new_errors: p.new_errors.as_ref().map(|n| code_control::model::PreviewNewErrors {
                    branch: n.branch.clone(),
                    total: n.total,
                    errors: n.errors.iter().map(|x| code_control::model::PreviewNewError { service: x.service.clone(), title: x.title.clone() }).collect(),
                }),
                replay: p.replay.as_ref().filter(|x| x.ok.is_some() && x.requests.iter().any(|q| q.exercised)).map(|x| code_control::model::PreviewReplay {
                    asked: x.requests.iter().filter(|q| q.exercised).count(),
                    differ: x
                        .requests
                        .iter()
                        .filter(|q| q.differs())
                        .take(code_control::model::PreviewReplay::MAX)
                        .map(|q| code_control::model::PreviewReplayed { service: q.service.clone(), method: q.method.clone(), path: q.path.clone(), status: q.status, main_status: q.main_status, removed: q.removed.clone() })
                        .collect(),
                    differs: x.requests.iter().filter(|q| q.differs()).count(),
                }),
                served_secrets: p.served_secrets.iter().map(|x| code_control::model::PreviewServedSecret { key: x.key.clone(), path: x.path.clone() }).collect(),
                skipped: p.skipped.as_ref().map(|s| code_control::model::PreviewSkipped { pages: s.pages.clone(), stories: s.stories, first_stories: s.first_stories.clone() }),
                page_links: p.page_links.as_ref().map(|l| code_control::model::PreviewPageLinks {
                    checked: l.checked,
                    broken: l.broken.iter().map(|b| code_control::model::PreviewBrokenLink { path: b.path.clone(), status: b.status }).collect(),
                }),
                page_health: p.page_health.as_ref().map(|h| code_control::model::PreviewPageHealth { errors: h.errors, first_error: h.first_error.clone(), failed: h.failed, first_failed: h.first_failed.clone() }),
                page_speed: p.page_speed.as_ref().map(|v| code_control::model::PreviewPageSpeed {
                    ttfb_ms: v.now.ttfb_ms,
                    fcp_ms: v.now.fcp_ms,
                    load_ms: v.now.load_ms,
                    bytes: v.now.bytes,
                    before_load_ms: v.before.as_ref().map(|b| b.load_ms),
                    lcp_ms: v.now.lcp_ms,
                    cls: v.now.cls,
                }),
                visual_change: p.visual_change.as_ref().map(|v| code_control::model::PreviewVisualChange { since: v.since.clone(), percent: v.percent, phone_percent: v.phone_percent }),
                browser_checks_rule: p.browser_checks_rule.clone(),
                browser_checks_read: p.browser_checks_read,
                open_notes: match s.notes {
                    crate::settings::NotesRule::Off => None,
                    rule => p.open_notes.map(|(open, outside)| code_control::model::PreviewOpenNotes { required: rule == crate::settings::NotesRule::Required, open, outside }),
                },
                browser_checks: p
                    .browser_checks
                    .iter()
                    .map(|c| code_control::model::PreviewBrowserCheck {
                        service: c.service.clone(),
                        name: c.name.clone(),
                        state: match c.state {
                            crate::CheckState::Pending => "pending",
                            crate::CheckState::Passed => "passed",
                            crate::CheckState::Failed => "failed",
                        }
                        .into(),
                    })
                    .collect(),
                earlier: p.earlier.iter().map(|x| code_control::model::PreviewEarlier { service: x.service.clone(), head: x.revision.clone(), url: x.url.clone(), own_data: !x.own_data.is_empty() }).collect(),
                // Only a public preview's: the comment is readable by whoever reads the pull request.
                screenshot_url: (s.access == crate::settings::Access::Public)
                    .then(|| p.screenshot_link.clone())
                    .flatten()
                    .map(|(exp, sig)| format!("{}/v1/previews/{}/screenshot.png?exp={exp}&sig={sig}", self.code.config.api_url.trim_end_matches('/'), p.id)),
                diff_url: (s.access == crate::settings::Access::Public)
                    .then(|| p.diff_link.clone())
                    .flatten()
                    .map(|(exp, sig)| format!("{}/v1/previews/{}/screenshot.png?diff=base&exp={exp}&sig={sig}", self.code.config.api_url.trim_end_matches('/'), p.id)),
                issues: linear_issues(&p.title, p.branch.as_deref()),
                notes: p
                    .note_links
                    .iter()
                    .map(|(n, link)| code_control::model::PreviewNoteLink {
                        path: n.path.clone(),
                        note: n.note.clone(),
                        by: n.by.clone(),
                        // A public preview's only, as the screenshot's.
                        crop_url: (s.access == crate::settings::Access::Public)
                            .then(|| link.clone())
                            .flatten()
                            .map(|(exp, sig)| format!("{}/v1/previews/{}/screenshot.png?note={}&exp={exp}&sig={sig}", self.code.config.api_url.trim_end_matches('/'), p.id, n.id)),
                    })
                    .collect(),
            }),
        }
    }
}

/// `watch` pattern `p` of a service in `dir`, made relative to the repo's root: `/x` is the repo's
/// root (its lockfile, a shared package: what a folder's build reads outside it), `./x` and `a/b`
/// are anchored at `dir`, a bare name (`*.ts`, gitignore's "at any depth") at any depth under it.
fn watch_in(dir: &str, p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else if let Some(own) = p.strip_prefix("./") {
        format!("/{dir}/{own}")
    } else if p.trim_end_matches('/').contains('/') {
        format!("/{dir}/{p}")
    } else {
        format!("/{dir}/**/{p}")
    }
}

/// The service a `[preview]` section (or one of `[[preview.services]]`) describes, named after
/// the repo unless it says.
pub fn service_of(repo: &str, p: &PreviewSpec) -> ServiceSpec {
    let name = p.name.clone().unwrap_or_else(|| {
        let n = crate::label_part(repo.rsplit('/').next().unwrap_or(repo), 20);
        if n.is_empty() { "app".into() } else { n }
    });
    ServiceSpec {
        name,
        dir: p.dir.clone(),
        image: p.image.clone(),
        dockerfile: p.dockerfile.clone(),
        build: p.build.clone(),
        build_in_tree: p.build_in_tree,
        build_for_project: p.build_for_project,
        run: p.run.clone(),
        port: p.port,
        worker: p.worker,
        memory_mb: p.memory_mb,
        cpus: p.cpus,
        env: p.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        health: p.health.clone(),
        skew_protection: p.skew_protection,
        states: p.states.clone(),
        pages: p.pages.clone(),
        hide: p.hide.clone(),
        watch: match &p.dir {
            Some(dir) => p.watch.iter().map(|w| watch_in(dir, w)).collect(),
            None => p.watch.clone(),
        },
    }
}

/// A review as a note's or a reply's comment. roll code keeps a review's time in seconds; a
/// note's `at` is milliseconds, as every time of a preview is (the page's button, the dashboard
/// and the CLI read it so).
fn comment(r: code_control::review::Review) -> crate::notes::Comment {
    let person = by_person(&r);
    crate::notes::Comment { id: r.id, body: r.body, by: r.reviewer.name, at: r.created_at * 1000, outside: r.outside, person }
}

/// A review roll recorded as one of its people's: made in roll by a person (their handle). A
/// review mirrored from GitHub names a GitHub login, and an agent's or an app's names no person,
/// however much either looks like a handle.
fn by_person(r: &code_control::review::Review) -> bool {
    r.source == "roll" && r.reviewer.kind == code_control::review::ReviewerKind::User
}

#[async_trait]
impl Source for CodeSource {
    async fn open_changes(&self, repo: &str) -> anyhow::Result<Vec<ChangeInfo>> {
        let r = self.repo(repo)?;
        let mut out = Vec::new();
        for state in [ChangeState::Open, ChangeState::Queued, ChangeState::Conflict] {
            for c in self.code.db.changes(&r.id, Some(state), 1000)? {
                // By the name it was asked by (the canvas's, a renamed repo's old one): the
                // project's previews are matched to its canvas by it.
                out.push(ChangeInfo { repo: repo.to_string(), ..self.info(&r, &c) });
            }
        }
        Ok(out)
    }

    fn same_repo(&self, a: &str, b: &str) -> bool {
        a == b || matches!((self.repo(a), self.repo(b)), (Ok(x), Ok(y)) if x.id == y.id)
    }

    async fn change(&self, id: &str) -> anyhow::Result<Option<ChangeInfo>> {
        let Some(c) = self.code.db.change(id)? else { return Ok(None) };
        let Some(r) = self.code.db.repo_by_id(&c.repo_id)? else { return Ok(None) };
        Ok(Some(self.info(&r, &c)))
    }

    async fn risky(&self, id: &str) -> bool {
        // Reads the change's diff and what its checks used: off the async threads.
        let (code, id) = (self.code.clone(), id.to_string());
        tokio::task::spawn_blocking(move || code.risky(&id)).await.unwrap_or(false)
    }

    async fn change_called(&self, repo: &str, number: i64) -> anyhow::Result<Option<ChangeInfo>> {
        let (Ok(r), Ok(number)) = (self.repo(repo), u64::try_from(number)) else { return Ok(None) };
        Ok(self.code.change_called(&r, number)?.map(|c| self.info(&r, &c)))
    }

    async fn change_url(&self, id: &str) -> Option<String> {
        let c = self.code.db.change(id).ok().flatten()?;
        // Its merge request on its host, where it's one; else its page in roll.
        match c.github_url.filter(|u| u.starts_with("https://")) {
            Some(url) => Some(url),
            None => Some(format!("{}/changes/{}", self.code.web_url(&self.code.db.repo_by_id(&c.repo_id).ok()??), c.number)),
        }
    }

    async fn github_repo(&self, repo: &str) -> anyhow::Result<Option<GithubRepo>> {
        if repo.starts_with("git:") {
            return Ok(None);
        }
        let link = self.repo(repo)?.github.and_then(|v| serde_json::from_value::<code_control::github::Link>(v).ok());
        Ok(link.filter(|l| l.connected).map(|l| GithubRepo { full_name: l.full_name(), ids: l.github_ids() }))
    }

    async fn head(&self, repo: &str, branch: Option<&str>) -> anyhow::Result<Option<String>> {
        let r = match self.repo(repo) {
            Ok(r) => r,
            Err(e) if e.downcast_ref::<code_control::Error>().is_some_and(|e| matches!(e, code_control::Error::NotFound(_))) => return Ok(None),
            Err(e) => return Err(e),
        };
        let branch = branch.unwrap_or(&r.default_branch);
        Ok(self.code.store.get_ref(&r.id, branch)?.map(|cs| cs.to_string()))
    }

    async fn services(&self, repo: &str, revision: &str) -> anyhow::Result<Vec<ServiceSpec>> {
        let key = (repo.to_string(), revision.to_string());
        if let Some(s) = self.specs.lock().get(&key) {
            return Ok(s.clone());
        }
        let r = self.repo(repo)?;
        let cs = self.code.store.resolve_or_404(&r.id, revision)?;
        let specs = {
            let tree = self.code.checkout(&r.id, &cs).await?;
            match RollToml::load(tree.path()).map_err(anyhow::Error::msg)? {
                Some(t) => t.preview_services().into_iter().map(|p| service_of(repo, p)).collect(),
                None => Vec::new(),
            }
        };
        let mut cache = self.specs.lock();
        if cache.len() >= SPEC_CACHE {
            cache.clear();
        }
        cache.insert(key, specs.clone());
        Ok(specs)
    }

    async fn suggest(&self, repo: &str) -> anyhow::Result<Option<crate::suggest::RepoSuggestion>> {
        let r = self.repo(repo)?;
        let Some(cs) = self.code.store.get_ref(&r.id, &r.default_branch)? else {
            return Ok(Some(crate::suggest::RepoSuggestion::none(repo, format!("nothing on {} yet", r.default_branch))));
        };
        // A leased work tree, only read (`DirTree` follows no link and leaves no root), and let go
        // once read.
        let tree = self.code.checkout(&r.id, &cs).await?;
        let (repo, base, images) = (repo.to_string(), cs.to_string(), self.builds_images.load(std::sync::atomic::Ordering::Relaxed));
        Ok(Some(tokio::task::spawn_blocking(move || crate::suggest::for_tree(&repo, &base, &apps_build::DirTree::new(tree.path()), images)).await?))
    }

    async fn screenshots(&self, repo: &str, revision: &str, root: &str) -> anyhow::Result<Option<code_preview::config::Screenshots>> {
        // A root inside the repo only (`apps/web`), never out of it.
        let root = root.trim_matches('/');
        anyhow::ensure!(!root.split('/').any(|p| p == ".." || p == "."), "a service's root stays in its repo: {root:?}");
        let r = self.repo(repo)?;
        let cs = self.code.store.resolve_or_404(&r.id, revision)?;
        let tree = self.code.checkout(&r.id, &cs).await?;
        let dir = if root.is_empty() { tree.path().to_path_buf() } else { tree.path().join(root) };
        Ok(RollToml::load(&dir).map_err(anyhow::Error::msg)?.and_then(|t| t.app_screenshots))
    }

    async fn paths(&self, repo: &str, head: &str) -> anyhow::Result<Option<Vec<String>>> {
        let r = self.repo(repo)?;
        let Some(cs) = self.code.store.resolve(&r.id, head)? else { return Ok(None) };
        // `None` too when what it changes isn't known (too far from the default branch).
        Ok(self.code.change_paths(&r, &cs)?)
    }

    async fn paths_between(&self, repo: &str, from: &str, to: &str) -> anyhow::Result<Option<Vec<String>>> {
        let r = self.repo(repo)?;
        let (Some(a), Some(b)) = (self.code.store.resolve(&r.id, from)?, self.code.store.resolve(&r.id, to)?) else { return Ok(None) };
        Ok(Some(self.code.store.compare(&r.id, &a, &b)?.into_iter().map(|d| d.path.as_str().to_string()).collect()))
    }

    async fn files_between(&self, repo: &str, from: &str, to: &str) -> anyhow::Result<Option<Vec<(String, bool)>>> {
        let r = self.repo(repo)?;
        let (Some(a), Some(b)) = (self.code.store.resolve(&r.id, from)?, self.code.store.resolve(&r.id, to)?) else { return Ok(None) };
        let files = self.code.store.compare(&r.id, &a, &b)?;
        Ok(Some(files.into_iter().map(|d| (d.path.as_str().to_string(), d.old_oid.is_some() && d.new_oid.is_some() && d.old_mode == d.new_mode)).collect()))
    }

    async fn file_at(&self, repo: &str, revision: &str, path: &str, max: usize) -> anyhow::Result<Option<Vec<u8>>> {
        let r = self.repo(repo)?;
        let Some(cs) = self.code.store.resolve(&r.id, revision)? else { return Ok(None) };
        let Some(e) = self.code.store.entry(&r.id, &cs, path)? else { return Ok(None) };
        // A regular or executable file, never a link or a submodule.
        if !e.file_mode().is_some_and(|m| matches!(m.git(), b"100644" | b"100755")) {
            return Ok(None);
        }
        if self.code.store.blob_size(&r.id, &e.oid)?.is_none_or(|n| n > max as u64) {
            return Ok(None);
        }
        Ok(self.code.store.get_blob(&r.id, &e.oid).await?.map(|b| b.to_vec()))
    }

    async fn merge_base(&self, repo: &str, head: &str) -> anyhow::Result<Option<String>> {
        let r = self.repo(repo)?;
        let Some(cs) = self.code.store.resolve(&r.id, head)? else { return Ok(None) };
        Ok(self.code.merge_base(&r, &cs)?.map(|id| id.to_string()))
    }

    async fn merge_base_on(&self, repo: &str, head: &str, branch: &str) -> anyhow::Result<Option<String>> {
        let r = self.repo(repo)?;
        let (Some(cs), Some(tip)) = (self.code.store.resolve(&r.id, head)?, self.code.store.get_ref(&r.id, &format!("refs/heads/{branch}"))?) else { return Ok(None) };
        Ok(self.code.merge_base_with(&r, &tip, &cs)?.id().map(|id| id.to_string()))
    }

    async fn default_branch(&self, repo: &str) -> anyhow::Result<Option<String>> {
        Ok(self.repo(repo).ok().map(|r| r.default_branch))
    }

    async fn review_asked(&self, changes: &[String], owner: &str) -> anyhow::Result<HashSet<String>> {
        // A request names its reviewer by their owner's name, as roll code's own
        // `review-requests` list reads it.
        let Some(o) = self.code.db.owner_by_id(owner)? else { return Ok(HashSet::new()) };
        Ok(self.code.db.review_requests_of(changes, &o.name)?.into_iter().collect())
    }

    async fn feedback(&self, change: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
        let comments = self
            .code
            .db
            .reviews(change)?
            .into_iter()
            .filter(|r| !r.dismissed && r.verdict == code_control::review::Verdict::Comment)
            .map(comment);
        Ok(crate::notes::thread(comments))
    }

    async fn feedback_of(&self, changes: &[String]) -> anyhow::Result<std::collections::HashMap<String, Vec<crate::notes::Note>>> {
        let mut by: std::collections::HashMap<String, Vec<crate::notes::Comment>> = std::collections::HashMap::new();
        for r in self.code.db.preview_note_reviews(changes)? {
            by.entry(r.change.clone()).or_default().push(comment(r));
        }
        Ok(by.into_iter().map(|(change, comments)| (change, crate::notes::thread(comments))).collect())
    }

    async fn comment(&self, change: &str, body: &str, by: &str, outside: bool) -> anyhow::Result<Option<String>> {
        let Some(c) = self.code.db.change(change)? else { return Ok(None) };
        let Some(r) = self.code.db.repo_by_id(&c.repo_id)? else { return Ok(None) };
        let input = serde_json::json!({ "verdict": "comment", "body": body });
        let origin = code_control::review::Origin { outside, ..code_control::review::Origin::ROLL };
        let review = self.code.submit_review(&r, &c, &code_control::review::Reviewer::user(by), &input, &origin).await?;
        Ok(Some(review.id))
    }

    async fn askable_bots(&self, change: &str, asker: &roll_auth::SignedIn) -> crate::Result<Vec<crate::ports::AskableBot>> {
        let rows = self.code.askable_bots(asker, change).map_err(code_refusal)?;
        Ok(rows
            .into_iter()
            .map(|b| crate::ports::AskableBot {
                name: b["name"].as_str().unwrap_or_default().to_string(),
                owner: b["owner"].as_str().unwrap_or_default().to_string(),
                display_name: b["display_name"].as_str().unwrap_or_default().to_string(),
                role: b["role"].as_str().unwrap_or_default().to_string(),
                avatar: b["avatar"].clone(),
                busy: b["busy"].as_u64().unwrap_or(0),
                hold: b["hold"].as_str().map(str::to_string),
            })
            .collect())
    }

    async fn ask_bot(&self, change: &str, asker: &roll_auth::SignedIn, bot: &str, text: &str, key: Option<&str>) -> crate::Result<crate::ports::BotAsked> {
        let asked = self.code.ask_bot_on_change(asker, change, bot, text, key).await.map_err(code_refusal)?;
        // The change's page, where its conversation (the bot's answer) is.
        let url = self.code.db.change(change).ok().flatten().and_then(|c| Some(format!("{}/changes/{}", self.code.web_url(&self.code.db.repo_by_id(&c.repo_id).ok()??), c.number)));
        Ok(crate::ports::BotAsked { comment: asked.comment, bot: asked.bot, session: asked.session, turn: asked.turn, url, again: asked.again })
    }

    async fn person_writes(&self, change: &str, person: &roll_auth::SignedIn, what: crate::engine::CodeWrite) -> anyhow::Result<bool> {
        // Each route takes write on the change's repo: the work item's (`writable`), and the
        // comment's and review's as previews asks of them (a bot's asker, a grant's `write`).
        match what {
            crate::engine::CodeWrite::Comment | crate::engine::CodeWrite::Review | crate::engine::CodeWrite::Work => Ok(self.code.person_writes_change(person, change)?),
        }
    }

    async fn work_item(&self, change: &str, title: &str, body: &str, labels: &[&str], outside: bool) -> anyhow::Result<Option<(u64, String)>> {
        let Some(c) = self.code.db.change(change)? else { return Ok(None) };
        let Some(r) = self.code.db.repo_by_id(&c.repo_id)? else { return Ok(None) };
        let labels_owned: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
        // The team's tracker first: Linear where a team's issues are set to this repo, else
        // GitHub Issues on a mirrored repo. Someone's words outside the team go to neither.
        if !outside && let Some(made) = self.code.open_linear_issue(&r, title, body, &labels_owned).await? {
            return Ok(Some(made));
        }
        if !outside && let Some(made) = self.code.open_github_issue(&r, title, body, &labels_owned).await? {
            return Ok(Some(made));
        }
        let w = self.code.create_work_from(&r, &serde_json::json!({ "title": title, "body": body, "labels": labels }), outside)?;
        let web = self.code.config.web_url.trim_end_matches('/');
        Ok(Some((w.number, format!("{web}/{}/work", r.full_name()))))
    }

    async fn work_closed(&self, change: &str, number: u64) -> anyhow::Result<Option<String>> {
        Ok(self.works_closed(&[(change.to_string(), number)]).await?.pop().flatten())
    }

    async fn works_closed(&self, items: &[(String, u64)]) -> anyhow::Result<Vec<Option<String>>> {
        Ok(self.code.works_closed_by_team(items)?)
    }

    fn work_changed(&self) -> crate::ports::WorkChanged {
        let (numbers, missed) = std::mem::take(&mut *self.work_changed.lock());
        crate::ports::WorkChanged { numbers: numbers.into_iter().collect(), missed, tracked: self.code.take_notes_closed() }
    }

    async fn tracked_closed(&self) -> anyhow::Result<Vec<crate::ports::TrackedClosed>> {
        Ok(self.code.notes_closed_by_tracker()?.into_iter().map(|n| crate::ports::TrackedClosed { id: n.id, change: n.change, note: n.note, what: n.what }).collect())
    }

    async fn tracked_told(&self, id: &str) -> anyhow::Result<()> {
        Ok(self.code.note_closed_told(id)?)
    }

    async fn say(&self, change: &str, body: &str) -> anyhow::Result<()> {
        let Some(c) = self.code.db.change(change)? else { return Ok(()) };
        let Some(r) = self.code.db.repo_by_id(&c.repo_id)? else { return Ok(()) };
        let input = serde_json::json!({ "verdict": "comment", "body": body });
        self.code.submit_review(&r, &c, &code_control::review::Reviewer::roll(), &input, &code_control::review::Origin::ROLL).await?;
        Ok(())
    }

    async fn git_commit(&self, repo: &str, revision: &str) -> anyhow::Result<Option<String>> {
        let r = self.repo(repo)?;
        let cs = self.code.store.resolve_or_404(&r.id, revision)?;
        Ok(self.code.store.git_of(&r.id, &cs)?.map(|(commit, _)| commit.hex()))
    }

    async fn report(&self, p: &Preview, s: &Settings) {
        let Some(change) = &p.change else { return };
        let summary = self.summary(p, s);
        if let Err(e) = self.code.report_environment(change, Some(&summary)) {
            tracing::warn!(preview = %p.id, error = %e, "previews: reporting to the change");
        }
    }

    async fn budget(&self, repos: &[String], alert: &crate::ports::BudgetAlert) -> anyhow::Result<()> {
        self.project_event(repos, &alert.project, "budget", serde_json::json!(alert))
    }

    async fn masking(&self, repos: &[String], notice: &crate::ports::MaskingNotice) -> anyhow::Result<()> {
        self.project_event(repos, &notice.project, "masking", serde_json::json!(notice))
    }

    fn git_report_body(&self, p: &Preview, s: &Settings, deleted: Option<Option<&str>>) -> Option<crate::ports::GitReportBody> {
        let marker = format!("<!-- roll-preview:{} -->", p.id);
        // Whether a repo that isn't roll code's is public isn't known here.
        let anybody = code_control::github::CommentReaders::Anybody;
        if let Some(teardown) = deleted {
            return Some(crate::ports::GitReportBody { state: None, description: String::new(), target_url: None, comment: code_control::github::preview_comment_for(None, anybody, None, &marker, teardown.is_some()) });
        }
        let summary = self.summary(p, s);
        let (state, _, description) = code_control::github::preview_states(Some(&summary));
        let env = summary.environment.as_ref();
        let target_url = env.and_then(|e| e.services.first().map(|x| x.url.clone()).filter(|u| !u.is_empty())).or_else(|| env.and_then(|e| e.dashboard_url.clone()));
        Some(crate::ports::GitReportBody { state: state.map(str::to_string), description, target_url, comment: code_control::github::preview_comment_for(Some(&summary), anybody, env.and_then(|e| e.dashboard_url.as_deref()), &marker, false) })
    }

    async fn forget(&self, p: &Preview, teardown: Option<&str>) {
        let Some(change) = &p.change else { return };
        // Only the change's preview environment, never roll code's own preview of it.
        let ours = self.code.db.change(change).ok().flatten().and_then(|c| c.preview).and_then(|x| x.environment).is_some_and(|e| e.id == p.id);
        if ours && let Err(e) = self.code.report_environment_gone(change, teardown) {
            tracing::warn!(preview = %p.id, error = %e, "previews: clearing the change's preview");
        }
    }

    async fn hold(&self, project: &str, repos: &[String], rules: &[String]) -> anyhow::Result<()> {
        Ok(self.code.report_preview_rules(project, repos, rules)?)
    }

    async fn left_out(&self, project: &str, change: &str, left: Option<(&str, &str)>) -> anyhow::Result<()> {
        Ok(self.code.report_left_out(change, project, left)?)
    }

    async fn held_projects(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.code.preview_rule_projects()?)
    }

    fn nudges(&self) -> Option<broadcast::Receiver<()>> {
        Some(self.nudge.subscribe())
    }

    fn repos_changed(&self) -> crate::ports::ReposChanged {
        let (ids, mut missed) = std::mem::take(&mut *self.repos_changed.lock());
        let (mut repos, mut old_names) = (Vec::with_capacity(ids.len()), Vec::new());
        for id in ids {
            match self.code.db.repo_by_id(&id) {
                Ok(Some(r)) => {
                    repos.push(r.full_name());
                    match self.code.db.old_names(&id) {
                        Ok(names) => old_names.extend(names),
                        Err(e) => {
                            tracing::warn!(repo = %id, error = %e, "previews: reading a repo's old names");
                            missed = true;
                        }
                    }
                }
                // Gone from roll code: its previews go at the next sweep.
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(repo = %id, error = %e, "previews: reading a repo an event named");
                    missed = true;
                }
            }
        }
        let mut pushes = Vec::new();
        for ((id, branch), pusher) in std::mem::take(&mut *self.pushes.lock()) {
            if let Ok(Some(r)) = self.code.db.repo_by_id(&id) {
                pushes.push(crate::ports::BranchPush { repo: r.full_name(), branch, pusher });
            }
        }
        crate::ports::ReposChanged { repos, old_names, missed, pushes }
    }
}

#[async_trait]
impl Trees for CodeSource {
    async fn prepare(&self, iso: &dyn Isolation, job: &Job, repo: &str, revision: &str, dir: Option<&str>) -> anyhow::Result<()> {
        let r = self.repo(repo)?;
        let cs = self.code.store.resolve_or_404(&r.id, revision)?;
        // A pooled work tree, leased only while the container's copy is made.
        let tree = self.code.checkout(&r.id, &cs).await?;
        // The service's folder, a real one of this tree (a pushed tree is hostile: no link out
        // of it), before anything is copied.
        if let Some(d) = dir {
            code_preview::config::dir_in(tree.path(), d).map_err(anyhow::Error::msg)?;
        }
        iso.prepare(job, tree.path()).await
    }

    async fn context(&self, repo: &str, revision: &str, dir: Option<&str>, dockerfile: &str, into: &std::path::Path, max_bytes: u64) -> anyhow::Result<String> {
        let r = self.repo(repo)?;
        let cs = self.code.store.resolve_or_404(&r.id, revision)?;
        // A pooled work tree, leased only while the build's own copy is made.
        let tree = self.code.checkout(&r.id, &cs).await?;
        let (root, into, dir, file) = (tree.path().to_path_buf(), into.to_path_buf(), dir.map(str::to_string), dockerfile.to_string());
        tokio::task::spawn_blocking(move || {
            // The Dockerfile and its folder, real ones of this tree (a pushed tree is hostile: no
            // link out of it), before anything is copied; then nothing the build reads by name
            // from its context is a link either.
            let (_, text) = code_preview::config::dockerfile_in(&root, dir.as_deref(), &file).map_err(anyhow::Error::msg)?;
            let from = dir.as_deref().map_or(root.clone(), |d| root.join(d));
            for ignore in [".dockerignore".to_string(), format!("{file}.dockerignore")] {
                anyhow::ensure!(!std::fs::symlink_metadata(from.join(&ignore)).is_ok_and(|m| m.file_type().is_symlink()), "{ignore} is a link (a real file of the repo, or none)");
            }
            // A context past its bound is the repo's to fix (said as it is); any other error is roll's.
            code_preview::docker::copy_context(&from, &into, max_bytes).map_err(|e| match e.get_ref().and_then(|i| i.downcast_ref::<code_preview::docker::ContextTooLarge>()) {
                Some(why) => anyhow::anyhow!("{why}"),
                None => anyhow::anyhow!("copying the build's context: {e}"),
            })?;
            Ok(text)
        })
        .await?
    }

    async fn run(&self, iso: &Arc<dyn Isolation>, spec: &code_preview::config::CheckSpec, repo: &str, revision: &str, env: &[(String, String)], network: Option<code_preview::isolation::Network>, watch: Option<code_preview::docker::Watch>) -> anyhow::Result<code_preview::runner::RunOutput> {
        let r = self.repo(repo)?;
        let cs = self.code.store.resolve_or_404(&r.id, revision)?;
        // Leased only while the container's copy is made, not while the seed runs.
        Ok(code_preview::runner::run_check_on(iso, spec, self.code.checkout(&r.id, &cs), env, network, watch).await)
    }
}

/// roll code's preview backend, in front of its single-container previews: a change whose repo
/// is in a project with previews on gets the project's preview environment instead
/// (`POST /v1/code/changes/{id}/preview` makes one, `DELETE` removes it).
pub struct Backend {
    inner: Arc<dyn PreviewBackend>,
    engine: OnceLock<Weak<Engine>>,
    source: Arc<CodeSource>,
}

impl Backend {
    pub fn new(inner: Arc<dyn PreviewBackend>, source: Arc<CodeSource>) -> Arc<Backend> {
        Arc::new(Backend { inner, engine: OnceLock::new(), source })
    }

    pub fn attach(&self, engine: &Arc<Engine>) {
        let _ = self.engine.set(Arc::downgrade(engine));
    }

    /// The engine, the project of a repo when its project has previews on, and the name the
    /// project's canvas has the repo by (an old one, renamed since).
    fn environment_for(&self, repo: &RepoRow) -> Option<(Arc<Engine>, String, String)> {
        let engine = self.engine.get().and_then(Weak::upgrade)?;
        // The project that speaks for the repo (one that stands for it, `Workspace::trusts`, with
        // previews on): the same one whose preview reports to the change.
        let full = repo.full_name();
        if let Some((project, _)) = engine.speaker(roll_workspace::Kind::Repo, &full) {
            return Some((engine, project, full));
        }
        let old = self.source.code.db.old_names(&repo.id).ok()?;
        let names: Vec<String> = std::iter::once(full).chain(old).collect();
        let (project, canvas) = engine.canvas_repos(&names).ok()?.into_iter().find_map(|r| engine.speaker(roll_workspace::Kind::Repo, &r).map(|(p, _)| (p, r)))?;
        Some((engine, project, canvas))
    }
}

#[async_trait]
impl PreviewBackend for Backend {
    async fn reviewed(&self, change: &code_control::model::Change, review: &code_control::review::Review) {
        let Some(engine) = self.engine.get().and_then(Weak::upgrade) else { return };
        // A mirrored pull request's author is a GitHub login, not a roll handle (GitHub tells them).
        let change_author = if change.github_pr.is_some() { "" } else { change.author.as_str() };
        // A reply's note: whose it is.
        let note = code_control::review::preview_note::parse_reply(&review.body).and_then(|(note, _)| self.source.code.db.review(&note).ok().flatten());
        let note_path = note.as_ref().and_then(|n| code_control::review::preview_note::parse(&n.body)).map(|(path, _, _)| path);
        // Its author is told only when roll knows them as one of its people (not a GitHub login).
        let note_author = note.filter(by_person).map(|n| n.reviewer.name);
        if let Err(e) = engine.heard_review(&change.id, &review.id, &review.reviewer.name, review.source != "roll", &review.body, note_path.as_deref(), change_author, note_author.as_deref(), review.outside).await {
            tracing::warn!(change = %change.id, error = %e, "previews: a note's event and mail");
        }
        // A note or a reply: the project's `notes` rule counts it now (`roll/notes`, the blocker).
        if code_control::review::preview_note::parse(&review.body).is_some() || code_control::review::preview_note::parse_reply(&review.body).is_some() {
            engine.note_said(&change.id).await;
        }
        self.inner.reviewed(change, review).await;
    }

    async fn create(&self, repo: &RepoRow, change: &code_control::model::Change, dir: &Path) -> anyhow::Result<code_control::model::Preview> {
        let Some((engine, project, canvas)) = self.environment_for(repo) else { return self.inner.create(repo, change, dir).await };
        // roll code's own call: the change's preview, whichever project made it (one per change).
        if let Some(existing) = engine.store.row_by_change(&change.id)? {
            let s = engine.store.settings(&existing.project_id)?;
            return Ok(self.source.summary(&engine.store.view(existing)?, &s));
        }
        let (p, _) = engine.create(&project, &canvas, None, Some(&change.id), "roll").await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let s = engine.store.settings(&project)?;
        Ok(self.source.summary(&p, &s))
    }

    async fn accept_visual(&self, change: &code_control::model::Change, by: &str, head: &str) -> anyhow::Result<()> {
        let engine = self.engine.get().and_then(Weak::upgrade).ok_or_else(|| anyhow::anyhow!("previews aren't running"))?;
        let row = engine.store.row_by_change(&change.id)?.ok_or_else(|| anyhow::anyhow!("the change has no preview"))?;
        engine.accept_visual(&row.id, by, &[], true, None, Some(head), None).await.map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))
    }

    async fn act(&self, change: &code_control::model::Change, action: code_control::ext::PreviewAction, by: &str, asker: &dyn code_control::ext::Commenter) -> anyhow::Result<String> {
        use code_control::ext::PreviewAction::*;
        let engine = self.engine.get().and_then(Weak::upgrade).ok_or_else(|| anyhow::anyhow!("previews aren't running"))?;
        let row = engine.store.row_by_change(&change.id)?.ok_or_else(|| anyhow::anyhow!("this change has no preview"))?;
        let id = row.id.clone();
        let (done, what) = match action {
            Redeploy => (engine.refresh(&id).map(|_| "Redeploying the preview at its head.".to_string()), "a redeploy".to_string()),
            Reset => (engine.reset(&id, Vec::new()).map(|_| "Resetting the preview's data: its branches are made again from their parents.".to_string()), "its data reset".to_string()),
            Wake => (engine.wake(&id).await.map(|_| "Waking the preview.".to_string()), "it woken".to_string()),
            Sleep => (engine.sleep(&id).await.map(|_| "The preview is asleep: its next visit wakes it.".to_string()), "it asleep".to_string()),
            Keep(hours) => (
                engine.keep(&id, hours).map(|_| if hours == 0 { "The preview follows its rules' TTL again.".to_string() } else { format!("Keeping the preview {hours} more hours past its TTL.") }),
                format!("it kept {hours} hours"),
            ),
            // Who else signs off on it: the engine checks each and says it in the activity.
            SignOff(words) => return engine.name_sign_off(&id, &words, by).await.map_err(|e| anyhow::anyhow!("{e}")),
            // The page the change is about: the engine says it in the activity, with who said it.
            Open(raw) => {
                if raw.is_empty() {
                    anyhow::bail!("say which page, outside code: `@roll preview open /checkout` (`/` for none)");
                }
                let p = engine.set_page(&id, &raw, by).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                return Ok(match (&p.page, p.services.iter().find(|s| !s.worker)) {
                    (Some(page), Some(first)) => format!("This change is about `{page}`: its preview's link lands there ({}), and that page is taken first.", crate::page::at(&first.url, page)),
                    (Some(page), None) => format!("This change is about `{page}`: its preview's link lands there once it has a service, and that page is taken first."),
                    (None, _) => "This change is about no one page again: its preview's link lands on its first page.".to_string(),
                });
            }
            // Another repo of the project at another change's head: the engine checks the repo,
            // the asker and the change, and says it in the activity with who asked.
            With { repo, number } => {
                let p = engine.pair(&id, &repo, number, by, asker).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                let w = p.with.iter().find(|w| w.repo.eq_ignore_ascii_case(&repo) || self.source.same_repo(&w.repo, &repo)).ok_or_else(|| anyhow::anyhow!("the preview didn't keep it"))?;
                let head = &w.head[..w.head.len().min(12)];
                return Ok(format!(
                    "This preview runs `{}` at the head of `{}` (`{head}`) from now on, and follows it as it's pushed, until that change lands or closes. `@roll preview without {}` puts it back.",
                    w.repo,
                    w.label(),
                    w.repo
                ));
            }
            Without { repo } => {
                engine.unpair(&id, &repo, by).await.map_err(|e| anyhow::anyhow!("{e}"))?;
                return Ok(format!("This preview runs `{repo}` at its usual head again: its branch of this change's name when it has one, else its default branch."));
            }
        };
        let done = done.map_err(|e| anyhow::anyhow!("{e}"))?;
        // Who asked, in the preview's activity.
        let _ = engine.store.log(&id, &format!("{by} asked for {what} from the pull request"));
        Ok(done)
    }

    async fn delete(&self, repo: &RepoRow, change: &code_control::model::Change) -> anyhow::Result<()> {
        let env = change.preview.as_ref().and_then(|p| p.environment.as_ref());
        match (env, self.engine.get().and_then(Weak::upgrade)) {
            (Some(e), Some(engine)) => match engine.delete(&e.id) {
                Ok(_) | Err(crate::Error::NotFound(_)) => Ok(()),
                Err(err) => Err(anyhow::anyhow!("{err}")),
            },
            _ => self.inner.delete(repo, change).await,
        }
    }
}

/// The Linear issues a change names: `ENG-123` (a team key of 1 to 7 capital letters or digits,
/// starting with a letter, a dash, a number) anywhere in its title, and one at the start of its
/// branch's last part in any case (`ada/eng-123-fix-cart`, Linear's own branch names), given in
/// capitals. At most 3, once each, the title's first.
pub fn linear_issues(title: &str, branch: Option<&str>) -> Vec<String> {
    fn issue(key: &str, n: &str) -> Option<String> {
        let key_ok = (1..=7).contains(&key.len()) && key.starts_with(|c: char| c.is_ascii_alphabetic()) && key.bytes().all(|b| b.is_ascii_alphanumeric());
        let n_ok = (1..=7).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0');
        (key_ok && n_ok).then(|| format!("{}-{n}", key.to_ascii_uppercase()))
    }
    let mut out: Vec<String> = Vec::new();
    for word in title.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        let parts: Vec<&str> = word.split('-').collect();
        for w in parts.windows(2) {
            if w[0].bytes().all(|b| !b.is_ascii_lowercase())
                && let Some(i) = issue(w[0], w[1])
                && !out.contains(&i)
            {
                out.push(i);
            }
        }
    }
    if let Some(last) = branch.and_then(|b| b.rsplit('/').next()) {
        let mut parts = last.split('-');
        if let (Some(k), Some(n)) = (parts.next(), parts.next())
            && let Some(i) = issue(k, n)
            && !out.contains(&i)
        {
            out.push(i);
        }
    }
    out.truncate(3);
    out
}

#[cfg(test)]
mod tests {
}
