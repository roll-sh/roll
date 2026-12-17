//! roll → GitHub, beyond the mirror: a change from a PR lands → comment and close the PR; a
//! work item from an issue is done → comment and close the issue; checks → check runs. Each is
//! sent from the durable delivery queue ([`super::outbox`]) on the repo's owner, reading the
//! state as it is then. Marks make the closes happen once, and nothing is echoed back for updates
//! that came from GitHub.

use super::{Hub, Link, link_of, mark, set_mark};
use crate::model::{Change, ChangeState, Check, CheckStatus, DecisionKind, Preview, PreviewState, RepoRow, WorkItem, WorkState};
use crate::{Code, Result};
use code_github::model::{CheckAction, CheckConclusion, CheckOutput, CheckRunRequest, CheckStatus as GhStatus};
use code_sql::Value as SqlValue;
use std::collections::{BTreeSet, HashMap};

fn connected(code: &Code, repo_id: &str) -> Option<(RepoRow, Link)> {
    let r = code.db.repo_by_id(repo_id).ok()??;
    let l = link_of(&r).filter(|l| l.connected)?;
    Some((r, l))
}

pub(super) async fn change_landed(code: &Code, hub: &Hub, c: &Change) -> Result<()> {
    let (Some(pr), Some((r, l))) = (c.github_pr, connected(code, &c.repo_id)) else { return Ok(()) };
    let key = format!("pr-landed:{}", c.id);
    if c.state != ChangeState::Landed || done(code, &key)? {
        return Ok(());
    }
    {
        let gh = |e: code_github::Error| crate::Error::Internal(e.into());
        let current = hub.client.pull_request(l.installation_id, &l.owner, &l.repo, pr).await.map_err(gh)?;
        if current.state == "open" {
            let landed = c.landed_as.as_deref().unwrap_or("");
            let commit = code
                .store
                .resolve(&r.id, landed)
                .ok()
                .flatten()
                .and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten())
                .map(|(commit, _)| commit.hex());
            let link = match &commit {
                Some(sha) => format!("[`{}`]({}/{}/commit/{sha})", &sha[..12], hub.config.web_base, l.full_name()),
                None => "roll".into(),
            };
            let body = format!(
                "Landed on `{branch}` by roll as {link} · [change #{n}]({web}/changes/{n})\n\nroll lands changes itself and mirrors `{branch}` here, so this PR is closed rather than merged.",
                branch = r.default_branch,
                n = c.number,
                web = code.web_url(&r),
            );
            hub.client.create_comment(l.installation_id, &l.owner, &l.repo, pr, &body).await.map_err(gh)?;
            hub.client.close_pull_request(l.installation_id, &l.owner, &l.repo, pr).await.map_err(gh)?;
        }
    }
    set_mark(code, &key, "done")
}

impl Code {
    /// An issue on the repo's GitHub mirror, made by roll's App (Issues: read and write), when the
    /// repo is connected, made the repo's work item at once (as GitHub's `issues` webhook would,
    /// which then finds it): the work item's number in roll and the issue's page. `None` when the
    /// repo isn't connected or there's no App.
    pub async fn open_github_issue(&self, r: &RepoRow, title: &str, body: &str, labels: &[String]) -> Result<Option<(u64, String)>> {
        let (Some(hub), Some((_, l))) = (self.github_hub().cloned(), connected(self, &r.id)) else { return Ok(None) };
        let gh = |e: code_github::Error| crate::Error::Internal(e.into());
        let issue = hub.client.create_issue(l.installation_id, &l.owner, &l.repo, title, body, labels).await.map_err(gh)?;
        let draft = super::sync::issue_draft(&hub, &issue);
        crate::hosts::ingest::upsert_issue(self, code_forge::HostKind::GitHub, r, &draft, false)?;
        let number = self.db.work_by_source(&r.id, &draft.external_id)?.map_or(issue.number, |w| w.number);
        let url = issue.html_url.unwrap_or_else(|| format!("{}/{}/issues/{}", hub.config.web_base, l.full_name(), issue.number));
        Ok(Some((number, url)))
    }

    /// What closed work item `number` of the repo, when someone who speaks for the team did:
    /// done or closed in roll (a fix that landed, a writer), its GitHub issue (one roll's App
    /// opened) closed by someone GitHub says can push, or its Linear issue (one roll made in the
    /// owner's workspace) completed or cancelled there, as Linear's signed webhook said. `None` while it's open, and for a close
    /// GitHub can't vouch for. roll previews resolves a note made this item by it (docs/previews.md).
    pub fn work_closed_by_team(&self, repo_id: &str, number: u64) -> Result<Option<String>> {
        Ok(self.works_closed(&[(repo_id.to_string(), number)])?.pop().flatten())
    }

    /// [`Code::work_closed_by_team`] for the work items of many changes' repos at once
    /// (`(change, number)`, answered in that order; a change that's gone is `None`): three reads
    /// for each 200 of them, whatever repos they're in. roll previews' pass asks for every note's
    /// item this way.
    pub fn works_closed_by_team(&self, items: &[(String, u64)]) -> Result<Vec<Option<String>>> {
        let mut repos: HashMap<String, String> = HashMap::new();
        for chunk in items.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let ids: Vec<&str> = chunk.iter().map(|(change, _)| change.as_str()).collect();
            repos.extend(self.db.sql().query(&format!("SELECT id, repo_id FROM changes WHERE id IN ({marks})"), ids, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?);
        }
        let known: Vec<(String, u64)> = items.iter().filter_map(|(change, number)| Some((repos.get(change)?.clone(), *number))).collect();
        let mut closed = self.works_closed(&known)?.into_iter();
        Ok(items.iter().map(|(change, _)| repos.get(change).and_then(|_| closed.next().flatten())).collect())
    }

    /// What closed each `(repo, number)`, in that order ([`Code::work_closed_by_team`]'s rule).
    /// Only items done or closed are read, so no lease is expired on the way: a claim that ran
    /// out is open either way.
    fn works_closed(&self, items: &[(String, u64)]) -> Result<Vec<Option<String>>> {
        // (repo, number) → the finished item's id and where it came from.
        let mut finished: HashMap<(String, u64), (String, String)> = HashMap::new();
        for chunk in items.chunks(200) {
            let repos: BTreeSet<&str> = chunk.iter().map(|(repo, _)| repo.as_str()).collect();
            let numbers: BTreeSet<u64> = chunk.iter().map(|(_, number)| *number).collect();
            let marks = |n: usize| vec!["?"; n].join(", ");
            let sql = format!("SELECT repo_id, number, id, source FROM work_items WHERE state IN ('done', 'closed') AND repo_id IN ({}) AND number IN ({})", marks(repos.len()), marks(numbers.len()));
            let args: Vec<SqlValue> = repos.iter().map(|r| SqlValue::Text(r.to_string())).chain(numbers.iter().map(|n| SqlValue::Int(*n as i64))).collect();
            let rows = self.db.sql().query(&sql, args, |r| Ok(((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64), (r.get::<_, String>(2)?, r.get::<_, String>(3)?))))?;
            finished.extend(rows);
        }
        // Who closed the ones that are GitHub issues.
        let keys: Vec<String> = finished.values().filter(|(_, source)| source.starts_with("github#")).map(|(id, _)| format!("issue-closed:{id}")).collect();
        let mut closers: HashMap<String, String> = HashMap::new();
        for chunk in keys.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            closers.extend(self.db.sql().query(&format!("SELECT key, value FROM github_marks WHERE key IN ({marks})"), chunk, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?);
        }
        // Which Linear said were done (a note's issue roll made there, kept by Linear's id).
        let linear: Vec<&str> = finished.values().filter(|(_, source)| source.starts_with("linear#")).map(|(id, _)| id.as_str()).collect();
        let mut in_linear: HashMap<String, String> = HashMap::new();
        for chunk in linear.chunks(200) {
            let marks = vec!["?"; chunk.len()].join(", ");
            in_linear.extend(self.db.sql().query(&format!("SELECT work_id, key FROM note_issues WHERE tracker = 'linear' AND closed_at IS NOT NULL AND work_id IN ({marks})"), chunk, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?);
        }
        Ok(items
            .iter()
            .map(|(repo, number)| {
                let (id, source) = finished.get(&(repo.clone(), *number))?;
                if let Some(key) = in_linear.get(id) {
                    return Some(format!("Linear issue {key}"));
                }
                let Some(issue) = source.strip_prefix("github#") else { return Some(format!("work item #{number}")) };
                match closers.get(&format!("issue-closed:{id}")).map(String::as_str) {
                    Some("github") => None,
                    Some(super::CLOSED_BY_WRITER) => Some(format!("GitHub issue #{issue}")),
                    // Finished in roll (GitHub hears it from roll).
                    _ => Some(format!("work item #{number}")),
                }
            })
            .collect())
    }
}

pub(super) async fn work_finished(code: &Code, hub: &Hub, w: &WorkItem) -> Result<()> {
    let Some(number) = w.source.strip_prefix("github#").and_then(|n| n.parse::<u64>().ok()) else { return Ok(()) };
    let Some((r, l)) = connected(code, &w.repo_id) else { return Ok(()) };
    let key = format!("issue-closed:{}", w.id);
    if !matches!(w.state, WorkState::Done | WorkState::Closed) || done(code, &key)? {
        return Ok(());
    }
    {
        let gh = |e: code_github::Error| crate::Error::Internal(e.into());
        let issue = hub.client.issue(l.installation_id, &l.owner, &l.repo, number).await.map_err(gh)?;
        if issue.state == "open" {
            let done = w.state == WorkState::Done;
            let changes: Vec<String> = w
                .changes
                .iter()
                .filter_map(|id| code.db.change(id).ok().flatten())
                .map(|c| format!("[change #{n}]({web}/changes/{n})", n = c.number, web = code.web_url(&r)))
                .collect();
            let body = match (done, changes.is_empty()) {
                (true, false) => format!("Done in roll: {}.", changes.join(", ")),
                (true, true) => "Done in roll.".to_string(),
                (false, _) => "Closed in roll.".to_string(),
            };
            hub.client.create_comment(l.installation_id, &l.owner, &l.repo, number, &body).await.map_err(gh)?;
            let reason = if done { "completed" } else { "not_planned" };
            hub.client.close_issue(l.installation_id, &l.owner, &l.repo, number, Some(reason)).await.map_err(gh)?;
        }
    }
    set_mark(code, &key, "done")
}

/// A one-time notification already went out (or wasn't needed: it came from GitHub). `pending`
/// is what older versions wrote while sending, and doesn't count.
pub(super) fn done(code: &Code, key: &str) -> Result<bool> {
    Ok(mark(code, key)?.is_some_and(|v| v != "pending"))
}

pub(super) async fn check_run(code: &Code, hub: &Hub, c: &Change, check: &Check) -> Result<()> {
    let (Some(_), Some((r, l))) = (c.github_pr, connected(code, &c.repo_id)) else { return Ok(()) };
    if check.source == "github" {
        return Ok(());
    }
    let Some(cs) = code.store.resolve(&r.id, &c.head)? else { return Ok(()) };
    let (commit, _) = code.store.derive_git(&r.id, &cs)?;
    let sha = commit.hex();
    let (status, conclusion) = match check.status {
        CheckStatus::Queued => (GhStatus::Queued, None),
        CheckStatus::Running => (GhStatus::InProgress, None),
        CheckStatus::Success => (GhStatus::Completed, Some(CheckConclusion::Success)),
        CheckStatus::Failure => (GhStatus::Completed, Some(CheckConclusion::Failure)),
        CheckStatus::Cancelled => (GhStatus::Completed, Some(CheckConclusion::Cancelled)),
        // GitHub counts `skipped` as passing: a check blocked by a failed need didn't pass.
        CheckStatus::Skipped if check.decision.as_ref().is_some_and(|d| d.kind == DecisionKind::Blocked) => (GhStatus::Completed, Some(CheckConclusion::Cancelled)),
        // A deferred check hasn't passed yet: `action_required`, which branch protection doesn't
        // count as passing (`skipped` and `neutral` it does).
        CheckStatus::Skipped if check.decision.as_ref().is_some_and(|d| d.kind == DecisionKind::Deferred) => (GhStatus::Completed, Some(CheckConclusion::ActionRequired)),
        // GitHub counts `skipped` as passing: of roll's own checks, only a skip roll CI's rules
        // prove safe is one (the runner's "no longer declares it" isn't). An outside report's
        // `skipped` is mirrored as its reporter said it.
        CheckStatus::Skipped if check.source == "runner" && !check.satisfied() => (GhStatus::Completed, Some(CheckConclusion::Cancelled)),
        CheckStatus::Skipped => (GhStatus::Completed, Some(CheckConclusion::Skipped)),
    };
    let ts = |t: Option<i64>| t.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let details = check.url.clone().unwrap_or_else(|| format!("{}/changes/{}", code.web_url(&r), c.number));
    // roll CI's decision: in the title, and its reason under the output of a check that ran.
    let title = match &check.decision {
        Some(d) => match d.kind {
            DecisionKind::Run if d.retried => format!("{}: retried once (flaky)", check.name),
            DecisionKind::Run => check.name.clone(),
            DecisionKind::Skipped => format!("{}: skipped", check.name),
            DecisionKind::Blocked => format!("{}: not run (a check it needs didn't pass)", check.name),
            DecisionKind::Reused => format!("{}: reused a pass on the same inputs", check.name),
            DecisionKind::TestedTree => format!("{}: this tree already passed", check.name),
            DecisionKind::Deferred => format!("{}: deferred to {}", check.name, if d.stage.as_deref() == Some("queue") { "the merge queue" } else { "the post-merge run" }),
            DecisionKind::Removed => format!("{}: removed from roll.toml", check.name),
        },
        None => check.name.clone(),
    };
    let mut text: Vec<String> = check.decision.iter().filter(|d| d.kind == DecisionKind::Run).map(|d| d.reason.clone()).collect();
    if let Some(d) = &check.diagnosis {
        // Model output: in a fenced block, where nothing in it can make a link or an image.
        let mut body = format!("{}\n{}", d.what, d.cause);
        for l in &d.look_at {
            body.push_str(&format!("\n- {}: {}", l.path, l.why));
        }
        let body = body.replace('`', "'");
        text.push(format!("A model's read, not a verdict:\n\n```text\n{body}\n```"));
    }
    let text = (!text.is_empty()).then(|| text.join("\n\n"));
    let output = check.summary.as_ref().map(|s| CheckOutput { title, summary: s.clone(), text });
    let key = format!("check-run:{}:{}:{sha}", c.id, check.name);
    let gh = |e: code_github::Error| crate::Error::Internal(e.into());
    match mark(code, &key)?.and_then(|v| v.parse::<u64>().ok()) {
        Some(id) => {
            let req = CheckRunRequest {
                status: Some(status),
                conclusion,
                details_url: Some(details),
                started_at: ts(check.started_at),
                completed_at: ts(check.finished_at),
                output,
                ..Default::default()
            };
            hub.client.update_check_run(l.installation_id, &l.owner, &l.repo, id, &req).await.map_err(gh)?;
        }
        None => {
            let req = CheckRunRequest {
                name: Some(check.name.clone()),
                head_sha: Some(sha),
                status: Some(status),
                conclusion,
                details_url: Some(details),
                external_id: Some(c.id.clone()),
                started_at: ts(check.started_at),
                completed_at: ts(check.finished_at),
                output,
                actions: None,
            };
            let run = hub.client.create_check_run(l.installation_id, &l.owner, &l.repo, &req).await.map_err(gh)?;
            set_mark(code, &key, &run.id.to_string())?;
        }
    }
    Ok(())
}

/// A pull request's preview, brought up to date: one comment edited in place, a commit status
/// `roll/preview` on the head, and a GitHub deployment to `preview/<slug>`. Reads the change's
/// preview as it is now, so a retry or a later delivery converges on roll's state.
pub(super) async fn preview(code: &Code, hub: &Hub, c: &Change) -> Result<()> {
    let (Some(pr), Some((r, l))) = (c.github_pr, connected(code, &c.repo_id)) else { return Ok(()) };
    let gh = |e: code_github::Error| crate::Error::Internal(e.into());
    let rules = c.preview.as_ref().and_then(|p| p.environment.as_ref()).map(|e| e.github).unwrap_or_default();
    // A preview that went with its teardown failing says so (`Code::report_environment_gone`).
    let teardown = if c.preview.is_none() { mark(code, &format!("pv-teardown:{}", c.id))?.filter(|t| !t.is_empty()) } else { None };
    let body = preview_comment(c, teardown.as_deref());
    // The comment: edited in place once it exists (a removed preview edits it too), and only
    // when its text changed (a preview waking and sleeping doesn't touch it).
    let comment_key = format!("pv-comment:{}", c.id);
    let digest = format!("{:016x}", fnv(body.as_bytes()));
    let stored = mark(code, &comment_key)?;
    let (comment, sent) = match stored.as_deref().and_then(|v| v.split_once(':')) {
        Some((id, d)) => (id.parse::<u64>().ok(), Some(d.to_string())),
        None => (stored.as_deref().and_then(|v| v.parse::<u64>().ok()), None),
    };
    match (comment, &c.preview) {
        (Some(_), _) if sent.as_deref() == Some(&digest) => {}
        (Some(id), _) => match hub.client.update_comment(l.installation_id, &l.owner, &l.repo, id, &body).await {
            Ok(_) => set_mark(code, &comment_key, &format!("{id}:{digest}"))?,
            // Someone deleted it on GitHub: start a new one if there's still a preview.
            Err(e) if e.status() == Some(404) && c.preview.is_some() && rules.comment => {
                let made = hub.client.create_comment(l.installation_id, &l.owner, &l.repo, pr, &body).await.map_err(gh)?;
                set_mark(code, &comment_key, &format!("{}:{digest}", made.id))?;
            }
            Err(e) if e.status() == Some(404) => {}
            Err(e) => return Err(gh(e)),
        },
        (None, Some(_)) if rules.comment => {
            // A send that made the comment and then failed (a timeout, the mark's write) left
            // it there: find it by its marker rather than make a second one.
            let marker = format!("<!-- roll-preview:{} -->", c.id);
            let existing = hub.client.issue_comments(l.installation_id, &l.owner, &l.repo, pr).await.map_err(gh)?;
            // Only an app's own comment (anyone can paste the marker; editing theirs would fail).
            let ours = |x: &&code_github::model::Comment| x.user.as_ref().is_some_and(|u| u.kind.as_deref() == Some("Bot") && u.login.ends_with("[bot]"));
            let id = match existing.iter().filter(ours).find(|x| x.body.as_deref().is_some_and(|b| b.contains(&marker))) {
                Some(found) => {
                    hub.client.update_comment(l.installation_id, &l.owner, &l.repo, found.id, &body).await.map_err(gh)?;
                    found.id
                }
                None => hub.client.create_comment(l.installation_id, &l.owner, &l.repo, pr, &body).await.map_err(gh)?.id,
            };
            set_mark(code, &comment_key, &format!("{id}:{digest}"))?;
        }
        _ => {}
    }
    let Some(sha) = preview_sha(code, &r, c) else { return Ok(()) };
    let env = c.preview.as_ref().and_then(|p| p.environment.as_ref());
    let url = c.preview.as_ref().and_then(|p| p.url.clone());
    let log_url = env.and_then(|e| e.dashboard_url.clone());
    let (status, deploy, description) = preview_states(c.preview.as_ref());
    let visual = env.and_then(|e| e.visual_review.as_ref()).map(visual_status);
    let speed = env.and_then(speed_status);
    let regressions = env.and_then(regressions_status);
    let browser = env.and_then(browser_checks_status);
    let notes = env.and_then(|e| e.open_notes.as_ref()).map(notes_status);
    let sign_off = env.and_then(|e| e.sign_off.as_ref()).map(sign_off_status);
    // Statuses go out when they change for this head, not on every wake and sleep.
    let state_key = format!("pv-state:{}", c.id);
    let state_now = format!("{sha}:{status:?}:{deploy:?}:{description}:{visual:?}:{speed:?}:{regressions:?}:{browser:?}:{notes:?}{}", sign_off.as_ref().map(|s| format!(":{s:?}")).unwrap_or_default());
    if mark(code, &state_key)?.as_deref() == Some(state_now.as_str()) {
        return Ok(());
    }
    // The commit status, on the head it's about.
    if rules.status {
        match status {
            Some(status) => {
                let target = url.as_deref().or(log_url.as_deref());
                hub.client.create_status(l.installation_id, &l.owner, &l.repo, &sha, status, "roll/preview", Some(&description), target).await.map_err(gh)?;
            }
            // Removed while its status was pending (landed or closed before it was ready): settle
            // it, or that commit, now perhaps on the default branch, waits on it for good
            // (branch protection, a deploy that waits for CI). A failure stays a failure.
            None => {
                if let Some(prev) = mark(code, &state_key)?
                    && let Some((prev_sha, rest)) = prev.split_once(':')
                    && rest.starts_with("Some(\"pending\")")
                {
                    let why = "Preview removed before it was ready";
                    hub.client.create_status(l.installation_id, &l.owner, &l.repo, prev_sha, "success", "roll/preview", Some(why), None).await.map_err(gh)?;
                }
            }
        }
    }
    // The visual review (Chromatic's UI Review): a check run that needs an action until someone
    // accepts it, in roll or with its Accept button (GitHub's `requested_action`).
    if rules.status
        && let Some((state, why)) = &visual
    {
        let waiting = *state != "success";
        let req = CheckRunRequest {
            status: Some(GhStatus::Completed),
            conclusion: Some(if waiting { CheckConclusion::ActionRequired } else { CheckConclusion::Success }),
            details_url: log_url.clone(),
            output: Some(CheckOutput {
                title: why.clone(),
                summary: if waiting { format!("{why}. Accept it here (a writer of the repo, not its author) or on its preview in roll.") } else { why.clone() },
                text: None,
            }),
            actions: Some(if waiting { vec![CheckAction { label: "Accept".into(), description: "Accept how its pages look".into(), identifier: ACCEPT.into() }] } else { Vec::new() }),
            ..Default::default()
        };
        let key = format!("pv-visual:{}:{sha}", c.id);
        match mark(code, &key)?.and_then(|v| v.parse::<u64>().ok()) {
            Some(id) => {
                hub.client.update_check_run(l.installation_id, &l.owner, &l.repo, id, &req).await.map_err(gh)?;
            }
            None => {
                let req = CheckRunRequest { name: Some(VISUAL.into()), head_sha: Some(sha.clone()), external_id: Some(c.id.clone()), ..req };
                let run = hub.client.create_check_run(l.installation_id, &l.owner, &l.repo, &req).await.map_err(gh)?;
                set_mark(code, &key, &run.id.to_string())?;
            }
        }
    }
    // A fork's head nobody approved (GitHub Actions' "Approve and run"): `roll/approve`, a check
    // run whose button approves exactly its head for someone who can push, then says it ran.
    if rules.status {
        let key = format!("pv-approve:{}:{sha}", c.id);
        let posted = mark(code, &key)?.and_then(|v| v.parse::<u64>().ok());
        let waiting = env.is_some_and(|e| e.state == "awaiting_approval");
        if waiting || posted.is_some() {
            let req = if waiting {
                approve_check(CheckConclusion::ActionRequired, WAITING_TITLE, WAITING, true)
            } else if c.run_approved {
                approve_check(CheckConclusion::Success, "Approved to run", "A writer approved running this head: its checks and preview run. The next push waits again.", false)
            } else {
                approve_check(CheckConclusion::Neutral, "No longer waiting", "Its preview isn't waiting for this head any more.", false)
            };
            match posted {
                Some(id) => {
                    hub.client.update_check_run(l.installation_id, &l.owner, &l.repo, id, &req).await.map_err(gh)?;
                }
                None => {
                    let req = CheckRunRequest { name: Some(APPROVE.into()), head_sha: Some(sha.clone()), external_id: Some(c.id.clone()), ..req };
                    let run = hub.client.create_check_run(l.installation_id, &l.owner, &l.repo, &req).await.map_err(gh)?;
                    set_mark(code, &key, &run.id.to_string())?;
                }
            }
        }
    }
    // The speed budget (Lighthouse budgets): fails while the first page is over it.
    if rules.status
        && let Some((state, why)) = &speed
    {
        hub.client.create_status(l.installation_id, &l.owner, &l.repo, &sha, state, "roll/speed", Some(why), log_url.as_deref()).await.map_err(gh)?;
    }
    // Regressions against main's preview (Lighthouse CI's budgets, Sentry's regression gates): fails
    // while routes are slower or errors are new.
    if rules.status
        && let Some((state, why)) = &regressions
    {
        hub.client.create_status(l.installation_id, &l.owner, &l.repo, &sha, state, "roll/regressions", Some(why), log_url.as_deref()).await.map_err(gh)?;
    }
    // Production's browser checks on the preview's head (Vercel's Deployment Checks).
    if rules.status
        && let Some((state, why)) = &browser
    {
        hub.client.create_status(l.installation_id, &l.owner, &l.repo, &sha, state, "roll/browser-checks", Some(why), log_url.as_deref()).await.map_err(gh)?;
    }
    // Reviewers' notes on its preview (Vercel's check for unresolved comments): pending while
    // any is open.
    if rules.status
        && let Some((state, why)) = &notes
    {
        hub.client.create_status(l.installation_id, &l.owner, &l.repo, &sha, state, "roll/notes", Some(why), log_url.as_deref()).await.map_err(gh)?;
    }
    // The people named sign off on its preview (Chromatic's UI Review, of the preview as a whole):
    // pending until every one asked has, in roll.
    if rules.status
        && let Some((state, why)) = &sign_off
    {
        hub.client.create_status(l.installation_id, &l.owner, &l.repo, &sha, state, SIGN_OFF, Some(why), log_url.as_deref()).await.map_err(gh)?;
    }
    // The deployment: one per head, its status following the preview; the last one goes
    // inactive when the preview is removed.
    let last_key = format!("pv-deploy:{}", c.id);
    match env {
        Some(e) if rules.deployment => {
            let key = format!("pv-deploy:{}:{sha}", c.id);
            let id = match mark(code, &key)?.and_then(|v| v.parse::<u64>().ok()) {
                Some(id) => id,
                None => {
                    let id = hub
                        .client
                        .create_deployment(l.installation_id, &l.owner, &l.repo, &sha, &format!("preview/{}", e.slug), "roll preview")
                        .await
                        .map_err(gh)?;
                    set_mark(code, &key, &id.to_string())?;
                    set_mark(code, &last_key, &id.to_string())?;
                    id
                }
            };
            if let Some(state) = deploy {
                hub.client
                    .create_deployment_status(l.installation_id, &l.owner, &l.repo, id, state, url.as_deref(), log_url.as_deref(), &description)
                    .await
                    .map_err(gh)?;
            }
        }
        None => {
            if let Some(id) = mark(code, &last_key)?.and_then(|v| v.parse::<u64>().ok()).filter(|_| c.preview.is_none()) {
                match hub.client.create_deployment_status(l.installation_id, &l.owner, &l.repo, id, "inactive", None, None, "preview deleted").await {
                    Ok(_) => {}
                    Err(e) if e.status() == Some(404) => {}
                    Err(e) => return Err(gh(e)),
                }
                set_mark(code, &last_key, "inactive")?;
            }
        }
        _ => {}
    }
    set_mark(code, &state_key, &state_now)
}

/// FNV-1a: a stable digest of what was last sent (not a security boundary).
pub(crate) fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, x| (h ^ *x as u64).wrapping_mul(0x0100_0000_01b3))
}

/// The commit status, the deployment status and their description for a preview.
pub fn preview_states(p: Option<&Preview>) -> (Option<&'static str>, Option<&'static str>, String) {
    let Some(p) = p else { return (None, Some("inactive"), "Preview deleted".into()) };
    let state = p.environment.as_ref().map(|e| e.state.as_str()).unwrap_or(match p.state {
        PreviewState::Creating => "creating",
        PreviewState::Running => "ready",
        PreviewState::Sleeping => "sleeping",
        PreviewState::Failed => "failed",
    });
    match state {
        // Asleep or awake it's ready (the first request wakes it): one status for both, so
        // waking and sleeping send nothing.
        "ready" | "sleeping" => (Some("success"), Some("success"), "Preview ready: it sleeps when idle and wakes on the first request".into()),
        "failed" => (Some("failure"), Some("failure"), p.error.as_deref().and_then(|e| e.lines().next()).unwrap_or("Preview failed").chars().take(130).collect()),
        "awaiting_approval" => (Some("pending"), None, "Waiting for a writer to approve running this fork (approve-run)".into()),
        "queued" => (Some("pending"), None, "Waiting for a preview slot".into()),
        "deleting" => (None, Some("inactive"), "Preview deleted".into()),
        _ => (Some("pending"), Some("in_progress"), "Preview starting".into()),
    }
}

/// The comment's line on what a screen reader can't name on the first page. The markup is the
/// page's own: in code spans it can't leave.
fn a11y_line(a: &crate::model::PreviewPageA11y) -> String {
    let mut parts: Vec<String> = a
        .issues
        .iter()
        .filter(|i| i.count > 0)
        .map(|i| {
            let what = match (i.kind.as_str(), i.count == 1) {
                ("images", true) => "image without alt text".to_string(),
                ("images", false) => "images without alt text".to_string(),
                ("fields", true) => "form field without a label".to_string(),
                ("fields", false) => "form fields without a label".to_string(),
                ("buttons", true) => "button without a name".to_string(),
                ("buttons", false) => "buttons without a name".to_string(),
                ("links", true) => "link without a name".to_string(),
                ("links", false) => "links without a name".to_string(),
                // An axe-core rule: its id (checked: letters, digits and dashes) and impact only.
                (rule, one) => {
                    let rule: String = rule.chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-').take(60).collect();
                    let impact = i.impact.as_deref().filter(|x| ["minor", "moderate", "serious", "critical"].contains(x)).map(|x| format!(", {x}")).unwrap_or_default();
                    format!("{} failing `{rule}`{impact}", if one { "element" } else { "elements" })
                }
            };
            let first = i.first.as_deref().map(|t| t.replace('`', "").replace('\n', " ").chars().take(120).collect::<String>()).filter(|t| !t.trim().is_empty()).map(|t| format!(" (first: `{t}`)")).unwrap_or_default();
            format!("{} {what}{first}", i.count)
        })
        .collect();
    if !a.lang {
        parts.push("no page language".into());
    }
    if !a.title {
        parts.push("no title".into());
    }
    if parts.is_empty() { "No accessibility problems found on its first page.\n\n".into() } else { format!("**Accessibility:** {}.\n\n", parts.join("; ")) }
}

/// The comment's line on what went wrong while the first page loaded. The page's own words go
/// in code spans they can't leave.
fn health_line(h: &crate::model::PreviewPageHealth) -> String {
    let quote = |s: &Option<String>| s.as_deref().map(|t| t.replace('`', "").replace('\n', " ").chars().take(200).collect::<String>()).filter(|t| !t.trim().is_empty());
    let mut parts = Vec::new();
    if h.errors > 0 {
        let first = quote(&h.first_error).map(|t| format!(" (first: `{t}`)")).unwrap_or_default();
        parts.push(format!("{} {}{first}", h.errors, if h.errors == 1 { "error" } else { "errors" }));
    }
    if h.failed > 0 {
        let first = quote(&h.first_failed).map(|t| format!(" (first: `{t}`)")).unwrap_or_default();
        parts.push(format!("{} failed {}{first}", h.failed, if h.failed == 1 { "request" } else { "requests" }));
    }
    if parts.is_empty() { "Its first page loaded without errors.\n\n".into() } else { format!("**While its first page loaded:** {}.\n\n", parts.join("; ")) }
}

/// The comment's line on how fast the first page loaded, and how that moved since the push before.
fn speed_line(s: &crate::model::PreviewPageSpeed) -> String {
    let t = |ms: u32| if ms < 1000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f64 / 1000.0) };
    let kb = if s.bytes >= 1 << 20 { format!("{:.1} MB", s.bytes as f64 / (1 << 20) as f64) } else { format!("{} KB", s.bytes.div_ceil(1024)) };
    let moved = match s.before_load_ms {
        Some(b) if b != s.load_ms => {
            let d = s.load_ms as i64 - b as i64;
            format!(" ({}{} since the push before)", if d > 0 { "+" } else { "−" }, t(d.unsigned_abs() as u32))
        }
        Some(_) => " (as before)".into(),
        None => String::new(),
    };
    let paint = s.fcp_ms.map(|f| format!(", first paint {}", t(f))).unwrap_or_default();
    let vitals = [s.lcp_ms.map(|l| format!("LCP {}", t(l))), s.cls.map(|c| format!("CLS {}", cls_words(c)))].into_iter().flatten().collect::<Vec<_>>();
    let vitals = if vitals.is_empty() { String::new() } else { format!(" Core Web Vitals: {}.", vitals.join(", ")) };
    format!("Its first page loads in {}{moved}{paint}, {kb}, first byte {}.{vitals}\n\n", t(s.load_ms), t(s.ttfb_ms))
}

/// A load time and a size as the comment says them.
fn ms_words(ms: u32) -> String {
    if ms < 1000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f64 / 1000.0) }
}

fn byte_words(b: u64) -> String {
    if b >= 1 << 20 { format!("{:.1} MB", b as f64 / (1 << 20) as f64) } else { format!("{} KB", b.div_ceil(1024)) }
}

/// How a load compares with the default branch's, when the difference is more than noise (100 ms
/// and a tenth): "300 ms slower than main".
fn than_main(now: u32, main: u32, branch: &str) -> Option<String> {
    let d = now as i64 - main as i64;
    (d.unsigned_abs() >= 100 && d.unsigned_abs() * 10 >= main as u64).then(|| format!("{} {} than {branch}", ms_words(d.unsigned_abs() as u32), if d > 0 { "slower" } else { "faster" }))
}

/// What of the speed budget the first page is over (empty: within it).
fn over_budget(b: &crate::model::PreviewSpeedBudget, s: &crate::model::PreviewPageSpeed) -> Vec<String> {
    let mut over = Vec::new();
    if b.load_ms > 0 && s.load_ms > b.load_ms {
        over.push(format!("{} load", ms_words(b.load_ms)));
    }
    if b.bytes > 0 && s.bytes > b.bytes {
        over.push(byte_words(b.bytes));
    }
    if b.lcp_ms > 0 && s.lcp_ms.is_some_and(|l| l > b.lcp_ms) {
        over.push(format!("{} LCP", ms_words(b.lcp_ms)));
    }
    if b.cls > 0.0 && s.cls.is_some_and(|c| c > b.cls) {
        over.push(format!("{} CLS", cls_words(b.cls)));
    }
    over
}

/// A layout shift as Core Web Vitals prints it.
fn cls_words(c: f64) -> String {
    format!("{:.2}", c)
}

/// How long the release (migrations) took on the preview's data, against the run before when
/// that differs past the noise.
fn release_line(e: &crate::model::PreviewEnvironment) -> Option<String> {
    let ms = u32::try_from(e.release_ms?).unwrap_or(u32::MAX);
    let before = e.release_before_ms.and_then(|b| u32::try_from(b).ok()).and_then(|b| than_main(ms, b, "the push before"));
    let locks: Vec<String> = e
        .release_locks
        .iter()
        .take(3)
        .map(|(table, mode, held)| {
            let table: String = table.chars().filter(|c| !c.is_control()).map(|c| if c == '`' { '\'' } else { c }).take(120).collect();
            let what = match mode.as_str() {
                "AccessExclusiveLock" => "ACCESS EXCLUSIVE (reads and writes wait)",
                "ExclusiveLock" => "EXCLUSIVE (writes wait)",
                "ShareRowExclusiveLock" => "SHARE ROW EXCLUSIVE (writes wait)",
                _ => "SHARE (writes wait)",
            };
            format!("{what} on `{table}` for {}", ms_words(u32::try_from(*held).unwrap_or(u32::MAX)))
        })
        .collect();
    let held = if locks.is_empty() { String::new() } else { format!(" It held {}: on production it would hold them as long.", locks.join(", ")) };
    Some(format!("Its release (migrations) took {} on the preview's data{}.{held}\n\n", ms_words(ms), before.map(|w| format!(", {w}")).unwrap_or_default()))
}

/// Main's code on a copy of the change's migrated data: the pages that broke there, or that none
/// did. While the change deploys, the version before it serves on the new schema.
fn main_on_change_line(e: &crate::model::PreviewEnvironment) -> Option<String> {
    let crate::model::PreviewMainOnChange { asked, broke } = e.main_on_change.as_ref()?;
    if broke.is_empty() {
        return (*asked > 0).then(|| format!("Main's code still answers on this change's migrated data ({asked} {}), so the version serving while it deploys keeps working.\n\n", if *asked == 1 { "page" } else { "pages" }));
    }
    let said = |s: u16| if s == 0 { "no answer".to_string() } else { s.to_string() };
    let pages: Vec<String> = broke
        .iter()
        .take(5)
        .map(|(path, status, main)| {
            let path: String = path.chars().filter(|c| !c.is_control()).map(|c| if c == '`' { '\'' } else { c }).take(120).collect();
            format!("`{path}` answers {} (on main's data, {})", said(*status), said(*main))
        })
        .collect();
    let more = if broke.len() > 5 { format!(" and {} more", broke.len() - 5) } else { String::new() };
    Some(format!("**Main's code breaks on this change's migrated data:** {}{more}. While it deploys, the version before it serves on this schema: expand first and contract in a later change.\n\n", pages.join(", ")))
}

/// The `roll/regressions` status, with the project's `regressions` rule: how many routes are
/// slower and how many errors are new against main's preview (counts only: a status is public).
fn regressions_status(e: &crate::model::PreviewEnvironment) -> Option<(&'static str, String)> {
    e.regressions.as_ref()?;
    // Nothing is said clean before it was compared at this head (main's preview asleep elsewhere,
    // or the first read still to come).
    // A route over its budget fails without main's preview; anything else waits for the comparison.
    // (Accepted, it's back to waiting for the comparison: nothing is said clean before it.)
    let over_budget = e.slower_routes.as_ref().is_some_and(|s| s.routes.iter().any(|x| x.budget_ms.is_some()));
    if !e.regressions_compared && !(over_budget && e.regressions_accepted_by.is_none()) {
        return Some(("pending", "Comparing with main's preview (a few minutes after the preview is ready)".into()));
    }
    let routes = e.slower_routes.as_ref().map_or(0, |s| s.routes.len());
    let errors = e.new_errors.as_ref().map_or(0, |n| n.total);
    let branch = branch_name(e.slower_routes.as_ref().map(|s| s.branch.as_str()).or(e.new_errors.as_ref().map(|n| n.branch.as_str())).unwrap_or("main"));
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let by = e.regressions_accepted_by.as_deref().map(|b| b.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.:".contains(*c)).take(40).collect::<String>());
    Some(match (routes, errors) {
        (0, 0) => ("success", format!("No route slower and no new error against {branch}")),
        (r, e) if by.is_some() => ("success", format!("Accepted by {}: {} slower, {} against {branch}", by.unwrap_or_default(), count(r, "route", "routes"), count(e, "new error", "new errors"))),
        (r, 0) if e.slower_routes.as_ref().is_some_and(|s| s.routes.iter().any(|x| x.budget_ms.is_some())) => ("failure", format!("{} slower than {branch} or over budget", count(r, "route", "routes"))),
        (r, 0) => ("failure", format!("{} slower than {branch}", count(r, "route", "routes"))),
        (0, e) => ("failure", format!("{} against {branch}", count(e, "new error", "new errors"))),
        (r, e) => ("failure", format!("{} slower, {} against {branch}", count(r, "route", "routes"), count(e, "new error", "new errors"))),
    })
}

/// The `roll/notes` status, with the project's `notes` rule: pending while notes on the preview
/// are open (counts only, and whose they are: a status is public), passing once none is.
fn notes_status(n: &crate::model::PreviewOpenNotes) -> (&'static str, String) {
    match n.open {
        0 => ("success", "Every note on the preview is resolved".into()),
        _ => ("pending", format!("{} on the preview: resolve them there", n.said())),
    }
}

/// The status a sign-off posts.
pub(crate) const SIGN_OFF: &str = "roll/sign-off";

/// The `roll/sign-off` status, with the project's `sign_off` rule: pending until everyone asked
/// has signed off on the preview at its head (counts only: a status is public, and its people are
/// the project's).
fn sign_off_status(s: &crate::model::PreviewSignOff) -> (&'static str, String) {
    let (signed, asked) = (s.signed.len(), s.signed.len() + s.waiting.len());
    match s.state.as_str() {
        "signed" => ("success", format!("Signed off by everyone asked ({asked})")),
        "waiting" => ("pending", format!("{signed} of {asked} signed off on the preview: the rest sign off in roll")),
        "nobody" => ("pending", "Nobody named to sign off on the preview can: name someone other than its author".into()),
        _ => ("pending", "They're asked to sign off once the preview is up at this head".into()),
    }
}

/// The `roll/browser-checks` status, with the project's `browser_checks` rule (`check`,
/// `required`) and checks to run: pending while any runs, failing while any failed.
fn browser_checks_status(e: &crate::model::PreviewEnvironment) -> Option<(&'static str, String)> {
    e.browser_checks_rule.as_ref()?;
    if e.browser_checks.is_empty() {
        return None;
    }
    let n = |st: &str| e.browser_checks.iter().filter(|c| c.state == st).count();
    let total = e.browser_checks.len();
    Some(if n("pending") > 0 {
        ("pending", format!("{} of {total} production browser checks running", n("pending")))
    } else if n("failed") > 0 {
        ("failure", format!("{} of {total} production browser checks failed", n("failed")))
    } else {
        ("success", format!("{total} production browser checks passed"))
    })
}

/// The `roll/speed` status, once the first page was timed under a budget.
fn speed_status(e: &crate::model::PreviewEnvironment) -> Option<(&'static str, String)> {
    let (b, s) = (e.speed_budget.as_ref()?, e.page_speed.as_ref()?);
    let mut took = format!("Loads in {}, {}", ms_words(s.load_ms), byte_words(s.bytes));
    if let Some(l) = s.lcp_ms {
        took.push_str(&format!(", LCP {}", ms_words(l)));
    }
    if let Some(c) = s.cls {
        took.push_str(&format!(", CLS {}", cls_words(c)));
    }
    let over = over_budget(b, s);
    Some(if over.is_empty() { ("success", format!("{took}: within its budget")) } else { ("failure", format!("{took}: over its budget ({})", over.join(", "))) })
}

/// The comment's line on the visual review: waiting (with the way to it) or who accepted it.
fn review_line(v: &crate::model::PreviewVisualReview, dashboard: Option<&str>) -> Option<String> {
    let branch = branch_name(&v.branch);
    let by: String = v.by.as_deref().unwrap_or("someone").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(40).collect();
    let link = dashboard.filter(|u| (u.starts_with("https://") || u.starts_with("http://")) && !u.contains([')', ' ', '\n'])).map(|u| format!(" [Review it in roll]({u})")).unwrap_or_default();
    let required = if v.required { ", and it can't land until someone accepts them" } else { "" };
    match v.state.as_str() {
        "changed" if !v.pages_waiting() && v.untaken_waiting().is_some() => v.untaken_waiting().map(|n| {
            format!("**Visual review:** {} this change touched {} taken (past the run's 40, or out of its time), so nobody has seen {}{required}.{link}\n\n", stories(n), if n == 1 { "wasn't" } else { "weren't" }, if n == 1 { "it" } else { "them" })
        }),
        "changed" if let Some((flow, inn, failed)) = v.flow_failed() => Some(format!("**Visual review:** its flow `{flow}`{inn} failed at {}, where `{branch}`'s doesn't{required}.{link}\n\n", one_line(failed))),
        "changed" => Some(format!(
            "**Visual review:** its pages differ from `{branch}` by {:.1}%{}{required}.{}{link}\n\n{}",
            v.percent.max(0.1),
            v.partly().map(|(done, all)| format!(" ({done} of {all} accepted)")).unwrap_or_default(),
            v.untaken_waiting().map(|n| format!(" {} it touched {} taken either.", stories(n), if n == 1 { "wasn't" } else { "weren't" })).unwrap_or_default(),
            unstable_line(v),
        )),
        "accepted" => Some(format!("Visual review: accepted by {by}.\n\n")),
        "refused" => Some(format!(
            "**Visual review:** refused by {by}{}{required}. A new push asks again, or someone accepts it.{link}\n\n",
            v.reason.as_deref().map(one_line).filter(|r| !r.is_empty()).map(|r| format!(": \"{r}\"")).unwrap_or_default()
        )),
        _ => None,
    }
}

/// What the comment says of the flows besides a failure that waits (docs/previews.md, "Flows"):
/// the other engines that didn't replay them at this push and why (Percy's "browser not
/// captured"), the flows that need a sign-in their service hasn't, and those in quarantine. None
/// of them holds the change. Names as code spans nothing in them can close.
fn flows_line(v: &crate::model::PreviewVisualReview) -> String {
    let code = |s: &str| format!("`{}`", s.chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).take(63).collect::<String>());
    let mut out = String::new();
    if !v.engines_missed.is_empty() {
        let each: Vec<String> = v.engines_missed.iter().take(6).map(|m| m.said()).collect();
        out.push_str(&format!("**Flows not replayed at this push** in {}. Nothing waits on it: Chromium's results stand.

", each.join("; ")));
    }
    for f in v.flows.iter().filter(|f| f.state == "needs_sign_in").take(5) {
        let svc = f.sign_in.as_deref().map(code).unwrap_or_else(|| "its service".into());
        let inn = f.engine.as_deref().map(|e| format!(" in {}", crate::model::engine_name(e))).unwrap_or_default();
        out.push_str(&format!("**Flow {}{inn}** stops at a sign-in on main too (step {}): {svc} has no sign-in for its flows, so they run signed out. Give it one in the project's preview settings (`checks.logins`).

", code(&f.name), f.step.unwrap_or(0)));
    }
    let quarantined: Vec<String> = v.flows.iter().filter_map(|f| Some((f, f.quarantined?))).take(10).map(|(f, [flaky, runs])| format!("{}{} (flaky in {flaky} of main's last {runs} runs)", code(&f.name), f.engine.as_deref().map(|e| format!(" in {}", crate::model::engine_name(e))).unwrap_or_default())).collect();
    if !quarantined.is_empty() {
        out.push_str(&format!("**In quarantine:** {}. They run and report but hold nothing, until main runs them cleanly 5 times in a row.

", quarantined.join(", ")));
    }
    out
}

/// A reason a person wrote, as one line of plain text for a comment or a status (no markdown
/// that could link, mention or break out of the quote).
fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).map(|c| if matches!(c, '`' | '"' | '[' | ']' | '<' | '>' | '@' | '*' | '_' | '\\') { ' ' } else { c }).take(200).collect::<String>().trim().to_string()
}

/// Other open changes that change the same tables (PlanetScale's conflicting deploy requests):
/// whichever lands second migrates a table the first changed. Names as code, never markup.
fn overlaps_line(overlaps: &[(String, Vec<String>)]) -> String {
    if overlaps.is_empty() {
        return String::new();
    }
    let code = |s: &str| format!("`{}`", s.chars().filter(|c| !c.is_control()).map(|c| if c == '`' { '\'' } else { c }).take(120).collect::<String>());
    let each: Vec<String> = overlaps.iter().take(5).map(|(b, t)| format!("{} ({})", code(&branch_name(b)), t.iter().take(5).map(|t| code(t)).collect::<Vec<_>>().join(", "))).collect();
    format!("**Also changing these tables:** {}. Whichever lands second migrates a table the first one changed: rebase it, and look at its preview again.\n\n", each.join("; "))
}

fn stories(n: u32) -> String {
    if n == 1 { "1 story".into() } else { format!("{n} stories") }
}

/// The pages under review that move by themselves (Argos's flaky screenshots): their difference
/// may be only that, and `checks.hide` can name what moves.
fn unstable_line(v: &crate::model::PreviewVisualReview) -> String {
    let moving: Vec<String> = v.pages.iter().filter(|p| p.unstable && p.by.is_none()).map(|p| if p.path.is_empty() { "the first page".to_string() } else { format!("`{}`", p.path.replace('`', "'")) }).collect();
    match moving.len() {
        0 => String::new(),
        _ => format!("{} moves by itself (two captures a second apart differ), so the difference may be only that: `checks.hide` can blank what moves.\n\n", moving.join(", ")),
    }
}

/// The git commit a change's preview statuses go on: the head its preview runs (else the change's).
pub(crate) fn preview_sha(code: &Code, r: &RepoRow, c: &Change) -> Option<String> {
    let head = c.preview.as_ref().and_then(|p| p.environment.as_ref()).and_then(|e| e.head.clone()).unwrap_or_else(|| c.head.clone());
    code.store.resolve(&r.id, &head).ok().flatten().and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten()).map(|(commit, _)| commit.hex())
}

/// Someone clicked `roll/visual`'s Accept on GitHub: accepted for them when they can write to the
/// repo (the event carries no association: GitHub's permission API) and didn't write the change,
/// as approvals are; anything else is ignored.
pub(super) async fn visual_action(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, e: &code_github::webhook::CheckRunEvent) -> Result<()> {
    if e.check_run.name != VISUAL || e.requested_action.as_ref().map(|a| a.identifier.as_str()) != Some(ACCEPT) {
        return Ok(());
    }
    let (Some(change), Some(sender)) = (e.check_run.external_id.as_deref(), e.sender.as_ref().map(|u| u.login.clone())) else { return Ok(()) };
    let Some(c) = code.db.change(change)?.filter(|c| c.repo_id == r.id) else { return Ok(()) };
    let own = sender.eq_ignore_ascii_case(&c.author) || sender.eq_ignore_ascii_case(c.author.trim_start_matches('@'));
    if own || !super::commands::can_write(hub, link, &sender).await {
        tracing::info!(change = %c.id, user = %sender, "a visual review's Accept from someone who can't give it; ignored");
        return Ok(());
    }
    // Only the check run of the push the review is about: an older one's button would accept
    // pages its clicker never saw.
    let review = c.preview.as_ref().and_then(|p| p.environment.as_ref()).and_then(|e| e.visual_review.as_ref());
    let (Some(head), true) = (review.and_then(|v| v.head.clone()), preview_sha(code, r, &c).as_deref() == Some(e.check_run.head_sha.as_str())) else {
        tracing::info!(change = %c.id, "a visual review's Accept on an older push's check run; ignored");
        return Ok(());
    };
    let Some(backend) = code.previews.read().clone() else { return Ok(()) };
    backend.accept_visual(&c, &sender, &head).await.map_err(crate::Error::Internal)
}

/// The visual review's check run, and its button.
pub(crate) const VISUAL: &str = "roll/visual";
pub(super) const ACCEPT: &str = "accept";

/// The check run on a fork's head waiting for approval, and its button.
pub(crate) const APPROVE: &str = "roll/approve";
pub(super) const APPROVE_RUN: &str = "approve-run";
const WAITING_TITLE: &str = "Waiting for a writer to approve running this fork";
const WAITING: &str = "This pull request's code comes from a fork, so roll runs none of it (checks, preview) until someone who can push approves this head: Approve and run here, `@roll preview approve` in the conversation, or approve-run in roll. The next push waits again.";

fn approve_check(conclusion: CheckConclusion, title: &str, summary: &str, button: bool) -> CheckRunRequest {
    CheckRunRequest {
        status: Some(GhStatus::Completed),
        conclusion: Some(conclusion),
        output: Some(CheckOutput { title: title.into(), summary: summary.into(), text: None }),
        actions: Some(if button { vec![CheckAction { label: "Approve and run".into(), description: "Run this head's checks and preview".into(), identifier: APPROVE_RUN.into() }] } else { Vec::new() }),
        ..Default::default()
    }
}

/// Someone clicked `roll/approve`'s Approve and run on GitHub: that check run's head runs when they
/// can push (GitHub's permission API: the event carries no association) and it's still the
/// change's head, through roll's `approve-run`, audited as them. Otherwise nothing is approved,
/// and the check run says why.
pub(super) async fn approve_action(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, e: &code_github::webhook::CheckRunEvent) -> Result<()> {
    let (Some(change), Some(sender)) = (e.check_run.external_id.as_deref(), e.sender.as_ref().map(|u| u.login.clone())) else { return Ok(()) };
    let Some(c) = code.db.change(change)?.filter(|c| c.repo_id == r.id) else { return Ok(()) };
    let head_sha = code.store.resolve(&r.id, &c.head)?.and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten()).map(|(commit, _)| commit.hex());
    let req = if !super::commands::can_write(hub, link, &sender).await {
        tracing::info!(change = %c.id, user = %sender, "Approve and run from someone who can't push; ignored");
        let why = format!("@{sender} clicked Approve and run, but GitHub says they can't push to this repository, so nothing was approved. {WAITING}");
        approve_check(CheckConclusion::ActionRequired, WAITING_TITLE, &why, true)
    } else {
        // The head that check run is on: an older push's button approves nothing (approval is per
        // head, and its clicker never saw the newest code).
        let seen = if head_sha.as_deref() == Some(e.check_run.head_sha.as_str()) { c.head.clone() } else { String::new() };
        let a = crate::hosts::commands::approve(code, r, &c, &seen, &format!("github:{sender}"), "github check run")?;
        let words = crate::hosts::commands::approval_words(a, &format!("@{sender}"));
        match a {
            crate::hosts::commands::Approval::Approved => approve_check(CheckConclusion::Success, &format!("Approved by @{sender}"), &words, false),
            crate::hosts::commands::Approval::Already => approve_check(CheckConclusion::Success, "Approved to run", &words, false),
            crate::hosts::commands::Approval::Moved => approve_check(CheckConclusion::Neutral, "Not the pull request's head any more", &words, false),
            crate::hosts::commands::Approval::Inside => approve_check(CheckConclusion::Neutral, "Nothing to approve", &words, false),
        }
    };
    hub.client.update_check_run(link.installation_id, &link.owner, &link.repo, e.check_run.id, &req).await.map_err(|e| crate::Error::Internal(e.into()))?;
    Ok(())
}

/// The `roll/visual` status for a visual review: its state and description.
fn visual_status(v: &crate::model::PreviewVisualReview) -> (&'static str, String) {
    let branch = branch_name(&v.branch);
    let by: String = v.by.as_deref().unwrap_or("someone").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(40).collect();
    match v.state.as_str() {
        "accepted" => ("success", format!("Accepted by {by}: differs from {branch} by {:.1}%", v.percent.max(0.1))),
        "refused" => ("failure", format!("Refused by {by}{}", v.reason.as_deref().map(one_line).filter(|r| !r.is_empty()).map(|r| format!(": {r}")).unwrap_or_default()).chars().take(140).collect()),
        "changed" if !v.pages_waiting() && v.untaken_waiting().is_some() => {
            let n = v.untaken_waiting().unwrap_or(0);
            ("pending", format!("{} the change touched {} taken: accept {} as not taken in roll", stories(n), if n == 1 { "wasn't" } else { "weren't" }, if n == 1 { "it" } else { "them" }))
        }
        "changed" if let Some((flow, inn, failed)) = v.flow_failed() => ("failure", format!("Flow {flow}{inn} failed at {}: fix it, or accept it in roll", one_line(failed)).chars().take(140).collect()),
        "changed" => match v.partly() {
            Some((done, all)) => ("pending", format!("Differs from {branch} by {:.1}%: {done} of {all} pages accepted, accept the rest in roll", v.percent.max(0.1))),
            None => ("pending", format!("Differs from {branch} by {:.1}%: accept it in roll", v.percent.max(0.1))),
        },
        _ => ("success", format!("Looks the same as {branch}")),
    }
}

/// What the screenshot's browser found on the first page, folded under one line of counts
/// (Vercel's bot comment): problems first, and nothing from the page itself in the summary.
fn page_checks(e: &crate::model::PreviewEnvironment) -> Option<String> {
    let plural = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let pct = |p: f64| format!("{:.1}%", p.max(0.1));
    let (mut summary, mut details) = (Vec::new(), String::new());
    if let Some(h) = &e.page_health {
        let mut parts = Vec::new();
        if h.errors > 0 {
            parts.push(plural(h.errors as u64, "error", "errors"));
        }
        if h.failed > 0 {
            parts.push(plural(h.failed as u64, "failed request", "failed requests"));
        }
        let mut part = if parts.is_empty() { "no errors".to_string() } else { parts.join(", ") };
        // Against main: what's new (a third-party script that always logs isn't the change's).
        if !parts.is_empty()
            && let Some((branch, added)) = e.base_change.as_ref().and_then(|b| Some((branch_name(&b.branch), b.errors_added?)))
        {
            part.push_str(&if added == 0 { format!(", none new against {branch}") } else { format!(", {added} new against {branch}") });
        }
        summary.push(part);
        details.push_str(&health_line(h));
    }
    if let Some(a) = &e.page_a11y {
        let n = a.issues.iter().map(|i| i.count as u64).sum::<u64>() + u64::from(!a.lang) + u64::from(!a.title);
        let mut part = if n == 0 { "no accessibility problems".to_string() } else { plural(n, "accessibility problem", "accessibility problems") };
        // Against main: what this change added (main's own aren't its to answer for).
        if n > 0
            && let Some((branch, added)) = e.base_change.as_ref().and_then(|b| Some((branch_name(&b.branch), b.a11y_added?)))
        {
            part.push_str(&if added == 0 { format!(", none new against {branch}") } else { format!(", {added} new against {branch}") });
        }
        summary.push(part);
        details.push_str(&a11y_line(a));
        if !a.seo.is_empty() {
            let mut part = plural(a.seo.len() as u64, "SEO problem", "SEO problems");
            if let Some((branch, added)) = e.base_change.as_ref().and_then(|b| Some((branch_name(&b.branch), b.seo_added?))) {
                part.push_str(&if added == 0 { format!(", none new against {branch}") } else { format!(", {added} new against {branch}") });
            }
            summary.push(part);
            // roll's own words, never the page's.
            details.push_str(&format!("**SEO:** {}.\n\n", a.seo.iter().map(|s| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect::<String>()).collect::<Vec<_>>().join(", ")));
        }
    }
    if let Some(l) = e.page_links.as_ref().filter(|l| !l.broken.is_empty()) {
        let mut part = plural(l.broken.len() as u64, "broken link", "broken links");
        if let Some((branch, added)) = e.base_change.as_ref().and_then(|b| Some((branch_name(&b.branch), b.links_added?))) {
            part.push_str(&if added == 0 { format!(", none new against {branch}") } else { format!(", {added} new against {branch}") });
        }
        summary.push(part);
        details.push_str(&links_line(l));
    }
    if let Some(b) = &e.base_change {
        let branch = branch_name(&b.branch);
        summary.push(if b.percent <= 0.0 { format!("the same as {branch}") } else { format!("differs from {branch} by {}", pct(b.percent)) });
        details.push_str(&base_line(b));
        if let Some(t) = b.text.as_ref().filter(|t| t.added_n + t.removed_n > 0) {
            summary.push(format!("text +{} −{} against {branch}", t.added_n, t.removed_n));
            details.push_str(&text_block(t, &branch));
        }
        if !b.endpoints.is_empty() {
            let slower = b.endpoints.iter().filter(|x| x.slower).count();
            if slower > 0 {
                summary.push(format!("{} slower than {branch}", plural(slower as u64, "endpoint", "endpoints")));
            }
            let reshaped = b.endpoints.iter().filter(|x| !x.shape_changes.is_empty()).count();
            if reshaped > 0 {
                summary.push(if reshaped == 1 { format!("1 endpoint's answer changed shape against {branch}") } else { format!("{reshaped} endpoints' answers changed shape against {branch}") });
            }
            details.push_str(&endpoints_line(&b.endpoints, &branch));
        }
        // roll's own signed link (a public preview's); nothing in it can end the image's markdown.
        if let Some(url) = e.diff_url.as_ref().filter(|u| (u.starts_with("https://") || u.starts_with("http://")) && !u.contains([')', ' ', '\n'])) {
            details.push_str(&format!("![Where it differs from {}]({url})\n\n", branch_name(&b.branch)));
        }
    }
    if let Some(s) = e.slower_routes.as_ref().filter(|s| !s.routes.is_empty()) {
        let branch = branch_name(&s.branch);
        let budgeted = s.routes.iter().any(|x| x.budget_ms.is_some());
        summary.push(format!("{} slower than {branch}{}", plural(s.routes.len() as u64, "route", "routes"), if budgeted { " or over budget" } else { "" }));
        details.push_str(&routes_line(s, &branch));
    }
    if let Some(n) = e.new_errors.as_ref().filter(|n| n.total > 0) {
        let branch = branch_name(&n.branch);
        summary.push(format!("{} against {branch}", plural(n.total as u64, "new error", "new errors")));
        details.push_str(&new_errors_line(n, &branch));
    }
    if !e.served_secrets.is_empty() {
        // Which, and where, is said above the details: it can't wait in a fold.
        summary.push(format!("serves {}", plural(e.served_secrets.len() as u64, "secret value", "secret values")));
    }
    if let Some(s) = e.skipped.as_ref().filter(|s| !s.pages.is_empty() || s.stories > 0) {
        details.push_str(&skipped_line(s));
    }
    if let Some(v) = &e.visual_change {
        summary.push(if v.percent <= 0.0 { "unchanged since the push before".into() } else { format!("changed {} since the push before", pct(v.percent)) });
        details.push_str(&visual_line(v));
    }
    if !e.pages.is_empty() {
        let mut part = plural(e.pages.len() as u64, "more page", "more pages");
        let worst = e.pages.iter().filter(|p| p.percent.is_some_and(|x| x > 0.0)).max_by(|a, b| a.percent.partial_cmp(&b.percent).unwrap_or(std::cmp::Ordering::Equal));
        if let Some(w) = worst {
            part.push_str(&format!(", most changed {} by {}", page_path(&w.path), pct(w.percent.unwrap_or(0.0))));
        }
        let errors: u64 = e.pages.iter().map(|p| p.errors as u64).sum();
        if errors > 0 {
            part.push_str(&format!(", {} on them", plural(errors, "error", "errors")));
        }
        summary.push(part);
        let base = e.base_change.as_ref().map(|b| branch_name(&b.branch)).unwrap_or_else(|| "the default branch".into());
        for p in &e.pages {
            let mut said = Vec::new();
            match p.percent {
                Some(x) if x > 0.0 => said.push(format!("changed {} since the push before", pct(x))),
                Some(_) => said.push("unchanged since the push before".into()),
                None => {}
            }
            match p.base_percent {
                Some(x) if x > 0.0 => said.push(format!("differs from `{base}` by {}", pct(x))),
                Some(_) => said.push(format!("the same as `{base}`")),
                None => {}
            }
            if p.errors > 0 {
                said.push(plural(p.errors as u64, "error while it loaded", "errors while it loaded"));
            }
            // The first page's checks, on this page: what's new against main's same page said.
            let new = |n: Option<u32>| n.map(|n| if n == 0 { " (none new)".to_string() } else { format!(" ({n} new)") }).unwrap_or_default();
            if !p.broken_links.is_empty() {
                let paths: Vec<String> = p.broken_links.iter().take(5).map(|b| format!("`{}`", page_path(&b.path))).collect();
                said.push(format!("{}: {}{}", plural(p.broken_links.len() as u64, "broken link", "broken links"), paths.join(", "), new(p.links_added)));
            }
            if let Some(n) = p.a11y_problems.filter(|n| *n > 0) {
                said.push(format!("{}{}", plural(n as u64, "accessibility problem", "accessibility problems"), new(p.a11y_added)));
            }
            if !p.seo.is_empty() {
                said.push(format!("SEO: {}", p.seo.iter().map(|s| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect::<String>()).collect::<Vec<_>>().join(", ")));
            }
            // A state whose steps stopped: taken as it was then, so its picture isn't the state.
            if let Some(s) = &p.step {
                said.push(format!("its steps stopped at `{}`", s.replace('`', "'").chars().filter(|c| !c.is_control()).take(120).collect::<String>()));
            }
            if said.is_empty() {
                said.push("taken".into());
            }
            details.push_str(&format!("`{}`: {}.\n\n", page_path(&p.path), said.join(", ")));
        }
    }
    if let Some(s) = &e.page_speed {
        let over = e.speed_budget.as_ref().map(|b| over_budget(b, s)).unwrap_or_default();
        let mut part = format!("loads in {}", ms_words(s.load_ms));
        if !over.is_empty() {
            part.push_str(", over its budget");
        }
        let main = e.base_change.as_ref().and_then(|b| Some((branch_name(&b.branch), b.load_ms?)));
        if let Some(words) = main.as_ref().and_then(|(branch, ms)| than_main(s.load_ms, *ms, branch)) {
            part.push_str(&format!(", {words}"));
        }
        let main_lcp = e.base_change.as_ref().and_then(|b| Some((branch_name(&b.branch), b.lcp_ms?)));
        if let Some(words) = s.lcp_ms.zip(main_lcp).and_then(|(now, (branch, then))| than_main(now, then, &branch)) {
            part.push_str(&format!(", LCP {words}"));
        }
        summary.push(part);
        details.push_str(&speed_line(s));
    }
    (!summary.is_empty()).then(|| format!("<details><summary>Page checks: {}</summary>\n\n{details}</details>\n\n", summary.join(" · ")))
}

/// A page's path as the comment may show it (no markup; the project's own setting, checked).
fn page_path(p: &str) -> String {
    p.chars().filter(|c| c.is_ascii_alphanumeric() || "-._~/%?=:@!$+,;".contains(*c)).take(100).collect()
}

/// A branch's name as the comment may show it (no markup).
pub(super) fn branch_name(b: &str) -> String {
    b.chars().filter(|c| c.is_ascii_alphanumeric() || "-_./".contains(*c)).take(60).collect()
}

/// For a pull request into another branch than the default one: which branch's preview its
/// pages were compared with. Its base branch's when the project previews that one (a stack's
/// lower pull request, a release branch), else the default branch's, said as that: a reader
/// who expects "against `release/2`" isn't left to find `main` in each line below. Nothing
/// until it has been compared.
fn into_line(e: &crate::model::PreviewEnvironment) -> Option<String> {
    let into = branch_name(e.base_branch.as_deref()?);
    let with = branch_name(&e.base_change.as_ref()?.branch);
    Some(if with == into {
        format!("Into `{into}`: compared with `{into}`'s preview.\n\n")
    } else {
        format!("Into `{into}`, which has no preview in this project: compared with `{with}`'s instead.\n\n")
    })
}

/// The comment's line on how much the page differs from the default branch's preview.
fn base_line(b: &crate::model::PreviewBaseChange) -> String {
    let branch = branch_name(&b.branch);
    let pct = |p: f64| if p <= 0.0 { "the same".to_string() } else { format!("{:.1}%", p.max(0.1)) };
    let phone = b.phone_percent.map(|p| format!(", at a phone's width {}", pct(p))).unwrap_or_default();
    if b.percent <= 0.0 {
        format!("Against `{branch}`, the page looks the same{phone}.\n\n")
    } else {
        format!("Against `{branch}`, the page differs by {}{phone}.\n\n", pct(b.percent))
    }
}

/// The first page's own links that are broken (paths in code spans: the page's own, kept to
/// `page_path`'s characters).
fn links_line(l: &crate::model::PreviewPageLinks) -> String {
    let each: Vec<String> = l.broken.iter().take(10).map(|b| format!("`{}` {}", page_path(&b.path), if b.status == 0 { "no answer".to_string() } else { b.status.to_string() })).collect();
    let more = l.broken.len().saturating_sub(10);
    format!("**Broken links** (of {} checked on its first page): {}{}.\n\n", l.checked, each.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() })
}

/// The first page's words against the branch's, as a diff block: the page's own text, so every
/// line is one printable line with no backticks (nothing can close the fence) and the block says
/// how many weren't shown.
fn text_block(t: &crate::model::PreviewTextDiff, branch: &str) -> String {
    let line = |prefix: char, l: &str| format!("{prefix} {}\n", l.chars().filter(|c| !c.is_control() && *c != '`').take(120).collect::<String>());
    let mut out = format!("**Its words against `{branch}`:**\n\n```diff\n");
    t.removed.iter().take(10).for_each(|l| out.push_str(&line('-', l)));
    t.added.iter().take(10).for_each(|l| out.push_str(&line('+', l)));
    out.push_str("```\n");
    let more = (t.added_n + t.removed_n).saturating_sub(t.added.len().min(10) + t.removed.len().min(10));
    if more > 0 {
        out.push_str(&format!("\n{more} more lines differ (the sheet lists them).\n"));
    }
    out.push('\n');
    out
}

/// The comment's line on how much the page changed since the screenshot at an earlier head.
fn visual_line(v: &crate::model::PreviewVisualChange) -> String {
    let since: String = v.since.strip_prefix("cs_").unwrap_or(&v.since).chars().filter(|c| c.is_ascii_alphanumeric()).take(10).collect();
    let phone = match v.phone_percent {
        Some(p) if p > 0.0 => format!(" At a phone's width: {:.1}%.", p.max(0.1)),
        Some(_) => " At a phone's width: the same.".into(),
        None => String::new(),
    };
    if v.percent <= 0.0 {
        format!("The page looks the same as at `{since}`.{phone}\n\n")
    } else {
        format!("The page changed {:.1}% since `{since}` (its share of pixels).{phone}\n\n", v.percent.max(0.1))
    }
}

/// The comment's line on production's browser checks run on this head: how many passed, which
/// failed (by name; what they printed stays on the sheet), how many are still running.
fn browser_checks_line(checks: &[crate::model::PreviewBrowserCheck]) -> Option<String> {
    if checks.is_empty() {
        return None;
    }
    let tidy = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.')).take(60).collect::<String>();
    let count = |st: &str| checks.iter().filter(|c| c.state == st).count();
    let failed: Vec<String> = checks.iter().filter(|c| c.state == "failed").map(|c| format!("`{}: {}`", tidy(&c.service), tidy(&c.name))).collect();
    let mut parts = Vec::new();
    if !failed.is_empty() {
        parts.push(format!("**{} failed** ({})", failed.len(), failed.join(", ")));
    }
    if count("passed") > 0 {
        parts.push(format!("{} passed", count("passed")));
    }
    if count("pending") > 0 {
        parts.push(format!("{} running", count("pending")));
    }
    Some(format!("Production's browser checks on this head: {}.\n\n", parts.join(", ")))
}

/// The comment's links to earlier pushes (before and after), each saying whether it runs on its
/// own copy of the data or the preview's.
fn earlier_line(earlier: &[crate::model::PreviewEarlier]) -> Option<String> {
    let links: Vec<String> = earlier
        .iter()
        .filter(|x| (x.url.starts_with("https://") || x.url.starts_with("http://")) && !x.url.contains([')', ' ', '\n']))
        .take(3)
        .map(|x| {
            let head: String = x.head.strip_prefix("cs_").unwrap_or(&x.head).chars().filter(|c| c.is_ascii_alphanumeric()).take(10).collect();
            let data = if x.own_data { "its own data" } else { "the preview's data" };
            format!("[{} at `{head}`]({}) (on {data})", x.service.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>(), x.url)
        })
        .collect();
    (!links.is_empty()).then(|| format!("\nEarlier pushes: {}.\n", links.join(", ")))
}

/// The comment's lines on the other changes its services run (`@roll preview with …`): which
/// services, which change (linked where it's shown) and its head. Every word is checked here,
/// where it's written: names and a number, a plain `https://` link or none.
fn with_lines(with: &[crate::model::PreviewWith]) -> Option<String> {
    let name = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || "-_./#".contains(*c)).take(210).collect::<String>();
    let lines: Vec<String> = with
        .iter()
        .take(5)
        .filter_map(|w| {
            let change = name(&w.change);
            let (repo, _) = change.split_once('#')?;
            let head: String = w.head.strip_prefix("cs_").unwrap_or(&w.head).chars().filter(|c| c.is_ascii_alphanumeric()).take(10).collect();
            let services: Vec<String> = w.services.iter().take(10).map(|s| format!("`{}`", name(s).replace(['/', '#'], ""))).collect();
            let who = if services.is_empty() { format!("`{repo}`") } else { services.join(", ") };
            let linked = match w.url.as_deref().filter(|u| u.starts_with("https://") && !u.contains([')', '(', ' ', '\n', '|', '<', '>'])) {
                Some(url) => format!("[{change}]({url})"),
                None => format!("`{change}`"),
            };
            let runs = if w.services.len() == 1 { "runs" } else { "run" };
            Some(format!("{who} {runs} {linked} at `{head}`, until that change lands or closes (`@roll preview without {repo}` puts it back)."))
        })
        .collect();
    (!lines.is_empty()).then(|| format!("\n{}\n", lines.join("\n")))
}

/// The comment's warning that the preview is about to go (its TTL, or a keep, running out).
fn expiry_line(ms: i64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp_millis(ms)?;
    Some(format!(
        "\n**It goes at {} UTC.** Keep it with `roll preview keep` (or Keep in roll); a new push brings it back.\n",
        at.format("%Y-%m-%d %H:%M")
    ))
}

/// The pull request comment for a preview.
/// A job's output (a failed seed, release or teardown: the change's code's words) as one fence
/// nothing in it can close: its first 12 lines, 200 characters each, backticks turned into quotes.
fn output_fence(text: &str) -> String {
    let lines: Vec<String> = text.lines().take(12).map(|l| l.replace('`', "'").chars().take(200).collect()).collect();
    format!("```\n{}\n```", lines.join("\n"))
}

fn preview_comment(c: &Change, teardown: Option<&str>) -> String {
    preview_comment_for(c.preview.as_ref(), &format!("<!-- roll-preview:{} -->", c.id), teardown)
}

/// A change's preview as commit statuses on a host without check runs (every host but GitHub):
/// `(context, state, description)`, the ones GitHub gets plus `roll/visual` (accepted in roll,
/// where GitHub has a button). `roll/preview` is missing once the preview is gone.
pub(crate) fn preview_statuses(c: &Change) -> Vec<(&'static str, &'static str, String)> {
    let env = c.preview.as_ref().and_then(|p| p.environment.as_ref());
    let (status, _, description) = preview_states(c.preview.as_ref());
    let mut out = Vec::new();
    if let Some(s) = status {
        out.push(("roll/preview", s, description));
    }
    let Some(e) = env else { return out };
    for (context, found) in [
        (VISUAL, e.visual_review.as_ref().map(visual_status)),
        ("roll/speed", speed_status(e)),
        ("roll/regressions", regressions_status(e)),
        ("roll/browser-checks", browser_checks_status(e)),
        ("roll/notes", e.open_notes.as_ref().map(notes_status)),
        (SIGN_OFF, e.sign_off.as_ref().map(sign_off_status)),
    ] {
        if let Some((state, why)) = found {
            out.push((context, state, why));
        }
    }
    out
}

/// A service's address at the page the change is about, as a link in the comment's table. The
/// page is host text (a comment's or a description's word), so it's checked again here, where it's
/// written: one `/` then only what can't end a link, a table cell or the address's own origin.
/// `None` (the service's plain address stays) for anything else.
fn page_link(url: &str, page: &str) -> Option<String> {
    let ok = page.starts_with('/') && !page.contains("//") && page.len() <= 200 && page.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~%?=&+/".contains(&b));
    if !ok || !(url.starts_with("https://") || url.starts_with("http://")) || url.contains([')', '(', ' ', '\n', '|', '<', '>']) {
        return None;
    }
    let at = format!("{}{page}", url.trim_end_matches('/'));
    // Its words as they are: `_` and `~` would be read as emphasis in a link's text.
    let text = at.replace('_', "\\_").replace('~', "\\~");
    Some(format!("[{text}]({at})"))
}

/// The preview's comment for a host: the pull request's, ended by `marker`.
pub(crate) fn preview_comment_on_host(code: &Code, c: &Change, marker: &str) -> Result<String> {
    let teardown = if c.preview.is_none() { mark(code, &format!("pv-teardown:{}", c.id))?.filter(|t| !t.is_empty()) } else { None };
    Ok(preview_comment_for(c.preview.as_ref(), marker, teardown.as_deref()))
}

/// The preview's pull request comment, for a change's preview or another one's (a Git URL
/// service's on roll apps: roll previews posts it there itself), ended by `marker`. It leads with
/// what needs a person (`verdict.rs`: the sheet's strip, in one line), says in full what stopped
/// it or waits on someone, and only then the details: services, data, the picture, the folded
/// checks, the cost. Each part is said once.
pub fn preview_comment_for(p: Option<&Preview>, marker: &str, teardown: Option<&str>) -> String {
    let Some(p) = p else {
        return match teardown {
            // The job's output is the change's code's: one fence nothing in it can close.
            Some(t) => format!("**roll preview**: deleted. Its teardown failed:\n\n{}\n\n{marker}", output_fence(t)),
            None => format!("**roll preview**: deleted.\n\n{marker}"),
        };
    };
    let mut out = String::new();
    match &p.environment {
        Some(e) => {
            let link = e.dashboard_url.as_ref().map(|u| format!(" · [open in roll]({u})")).unwrap_or_default();
            // Asleep or awake, it's ready: the comment only changes when something real does.
            let state = if e.state == "sleeping" { "ready" } else { e.state.as_str() };
            out.push_str(&format!("**roll preview** · {}{link}\n\n", word(state)));
            // What needs a person, in one line (the sheet's strip: `verdict.rs`), then each of
            // those said in full, most serious first; the details come after.
            if let Some(line) = super::verdict::line(e) {
                out.push_str(&line);
            }
            // What stopped it (a failed seed's or release's output) is what there is to read.
            if let Some(err) = &p.error {
                out.push_str(&format!("{}\n\n", output_fence(err)));
            }
            // Each part with whether it waits on someone: said once, above the details or among them.
            let checks = browser_checks_line(&e.browser_checks).map(|l| (l, e.browser_checks.iter().any(|c| c.state == "failed")));
            let api = e.base_change.as_ref().and_then(|b| Some((b, b.api.as_ref()?))).map(|(b, api)| (api_line(api, &b.api_breaking, &branch_name(&b.branch)), api.removed_n > 0 || !b.api_breaking.is_empty()));
            let schema = e.schema_changes.as_ref().filter(|l| !l.is_empty());
            let on_main = main_on_change_line(e).map(|l| (l, e.main_on_change.as_ref().is_some_and(|m| !m.broke.is_empty())));
            let review = e.visual_review.as_ref().and_then(|v| Some((review_line(v, e.dashboard_url.as_deref())?, v.state != "accepted")));
            let part = |out: &mut String, x: &Option<(String, bool)>, waits: bool| out.push_str(x.as_ref().filter(|(_, w)| *w == waits).map_or("", |(l, _)| l.as_str()));
            part(&mut out, &on_main, true);
            if !e.served_secrets.is_empty() {
                out.push_str(&served_line(&e.served_secrets));
            }
            part(&mut out, &checks, true);
            part(&mut out, &api, true);
            if schema.is_some() {
                out.push_str(&risks_line(&e.schema_risks));
            }
            part(&mut out, &review, true);
            out.push_str(&notes_block(&e.notes));
            if !e.services.is_empty() {
                out.push_str("| Service | URL |\n| --- | --- |\n");
                // The first service's link lands on the page the change is about.
                let landing = e.page.as_deref().zip(e.services.first()).and_then(|(page, s)| page_link(&s.url, page));
                for (i, s) in e.services.iter().enumerate() {
                    match landing.as_ref().filter(|_| i == 0) {
                        Some(link) => out.push_str(&format!("| {} | {link} |\n", s.name)),
                        None => out.push_str(&format!("| {} | {} |\n", s.name, s.url)),
                    }
                }
                out.push('\n');
            }
            if !e.resources.is_empty() {
                let data: Vec<String> = e
                    .resources
                    .iter()
                    .map(|x| match &x.r#ref {
                        Some(r) => format!("{} `{}` → `{r}`", x.kind, x.parent),
                        None => format!("{} `{}` (branching)", x.kind, x.parent),
                    })
                    .collect();
                out.push_str(&format!("Data, branched copy-on-write: {}.\n\n", data.join(", ")));
            }
            if let Some(line) = into_line(e) {
                out.push_str(&line);
            }
            if let Some(url) = e.screenshot_url.as_ref().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                // roll's own signed link; nothing in it can end the image's markdown.
                if !url.contains([')', ' ', '\n']) {
                    out.push_str(&format!("![The preview's first page]({url})\n\n"));
                }
            }
            part(&mut out, &api, false);
            if let Some(b) = e.base_change.as_ref().filter(|b| b.api_unread) {
                out.push_str(&format!("**Its API against `{}`:** its OpenAPI document couldn't be read (gone, broken, or too big or slow), so nothing is compared.\n\n", branch_name(&b.branch)));
            }
            if let Some(lines) = schema {
                out.push_str(&schema_block(lines));
                out.push_str(&overlaps_line(&e.schema_overlaps));
            }
            if let Some(line) = release_line(e) {
                out.push_str(&line);
            }
            part(&mut out, &on_main, false);
            part(&mut out, &review, false);
            if let Some(v) = &e.visual_review {
                out.push_str(&flows_line(v));
            }
            part(&mut out, &checks, false);
            if let Some(block) = page_checks(e) {
                out.push_str(&block);
            }
            out.push_str(&format!(
                "Costs about ${:.2} a month asleep and ${:.3} an hour in use. It sleeps when nobody visits; the first request wakes it.\n",
                e.sleeping_usd_month, e.active_usd_hour
            ));
            if let Some(lines) = with_lines(&e.with) {
                out.push_str(&lines);
            }
            if let Some(line) = earlier_line(&e.earlier) {
                out.push_str(&line);
            }
            if let Some(line) = e.expires_at.and_then(expiry_line) {
                out.push_str(&line);
            }
        }
        None => {
            out.push_str("**roll preview**");
            if let Some(u) = &p.url {
                out.push_str(&format!(": {u}"));
            }
            out.push('\n');
        }
    }
    if let Some(err) = p.error.as_ref().filter(|_| p.environment.is_none()) {
        out.push_str(&format!("\n{}\n", output_fence(err)));
    }
    out.push_str(&format!("\n{marker}"));
    out
}

/// What its screenshot run left out: the pages past a run's ten and the stories it didn't take,
/// each in a code span nothing in it can close (story ids are the preview's code's).
fn skipped_line(s: &crate::model::PreviewSkipped) -> String {
    let span = |t: &str| format!("`{}`", t.chars().filter(|c| !c.is_control() && *c != '`').take(200).collect::<String>());
    let mut parts = Vec::new();
    if !s.pages.is_empty() {
        let pages: Vec<String> = s.pages.iter().take(10).map(|p| span(p)).collect();
        parts.push(format!("{} (a run takes ten pages)", pages.join(", ")));
    }
    if s.stories > 0 {
        let first: Vec<String> = s.first_stories.iter().take(10).map(|p| span(p)).collect();
        let more = if (s.stories as usize) > first.len() { ", …" } else { "" };
        let n = if s.stories == 1 { "1 story".to_string() } else { format!("{} stories", s.stories) };
        parts.push(format!("{n} ({}{more})", first.join(", ")));
    }
    format!("**Not taken:** {}.\n\n", parts.join("; "))
}

/// Its secret values its pages serve: each by the name it's given as, and where (never the
/// value), each in a code span nothing in it can close.
fn served_line(served: &[crate::model::PreviewServedSecret]) -> String {
    let each: Vec<String> = served
        .iter()
        .map(|s| {
            let key: String = s.key.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(100).collect();
            let path: String = s.path.chars().filter(|c| !c.is_control() && *c != '`').take(200).collect();
            format!("`{key}` in `{path}`")
        })
        .collect();
    format!("**Secret values in what it serves:** {}. Anyone who opens the preview can read them: rotate them, and keep them out of the browser's code.\n\n", each.join(", "))
}

/// Its error groups the branch's preview doesn't have: how many, by service. Their titles are log
/// lines (a branch's data can be in them), so they stay in roll (the change page, the sheet),
/// never in a comment anyone reading the pull request reads.
fn new_errors_line(n: &crate::model::PreviewNewErrors, branch: &str) -> String {
    let mut by: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for x in &n.errors {
        *by.entry(x.service.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect()).or_default() += 1;
    }
    let each: Vec<String> = by.iter().map(|(service, k)| format!("{k} in {service}")).collect();
    let more = n.total.saturating_sub(n.errors.len());
    let more = if more > 0 { format!(", and {more} more") } else { String::new() };
    format!("Errors in its output that `{branch}`'s preview doesn't have (the last hour): {}{more}. Their lines are on its page in roll.\n\n", each.join(", "))
}

/// Its routes slower than the branch's preview's, from their traces: each name the preview's
/// code gave it, in a code span nothing in it can close or break out of (at most 80 characters).
fn routes_line(s: &crate::model::PreviewSlowerRoutes, branch: &str) -> String {
    let each: Vec<String> = s
        .routes
        .iter()
        .map(|x| {
            let span = |s: &str| -> String { s.chars().map(|c| if c == '`' || c.is_control() { '\'' } else { c }).take(80).collect() };
            // Where its time went: the span that grew most against the branch's.
            let why = x.grew.as_ref().map(|(s, ms, main)| format!(", `{}` {ms} ms ({branch} {main} ms)", span(s))).unwrap_or_default();
            let budget = x.budget_ms.map(|b| format!(", budget {b} ms")).unwrap_or_default();
            if x.main_p50_ms == 0 {
                return format!("`{}` {} ms ({}{why})", span(&x.name), x.p50_ms, budget.trim_start_matches(", "));
            }
            format!("`{}` {} ms ({branch} {} ms{budget}{why})", span(&x.name), x.p50_ms, x.main_p50_ms)
        })
        .collect();
    let what = if s.routes.iter().any(|x| x.budget_ms.is_some()) { format!("Routes slower than on `{branch}`'s preview or over their budget") } else { format!("Routes slower than on `{branch}`'s preview") };
    format!("{what} (the median of the last hour's traces): {}.\n\n", each.join("; "))
}

/// The endpoints' times against the branch's (`checks.endpoints`): each path the project named,
/// timed on the preview's data, the slower ones said so.
fn endpoints_line(endpoints: &[crate::model::PreviewEndpoint], branch: &str) -> String {
    let each: Vec<String> = endpoints
        .iter()
        .map(|x| {
            let path = x.path.replace('`', "'");
            let main = x.main_ms.map(|m| format!(" ({branch} {m} ms)")).unwrap_or_default();
            let status = if x.status == 0 { ", no answer".to_string() } else if x.status >= 400 { format!(", {}", x.status) } else { String::new() };
            // The answer's fields, each in a code span nothing in it can close.
            let field = |s: &str| format!("`{}`", s.chars().filter(|c| !c.is_control() && *c != '`').take(200).collect::<String>());
            let shape: Vec<String> = x
                .shape_changes
                .iter()
                .map(|c| match &c.now {
                    None => format!("{} gone", field(&c.path)),
                    Some(now) => format!("{} {} → {}", field(&c.path), field(&c.main), field(now)),
                })
                .collect();
            let shape = if shape.is_empty() { String::new() } else { format!(", its answer: {}", shape.join(", ")) };
            format!("`GET {path}` {} ms{main}{status}{}{shape}", x.ms, if x.slower { ", slower" } else { "" })
        })
        .collect();
    format!("Its endpoints against `{branch}`: {}.\n\n", each.join("; "))
}

/// The API's operations against the branch's (Optic's API diff), unfolded: a removed one breaks
/// whoever calls it. The operations come from the change's own document: each in a code span
/// nothing in it can close, at most 10 each way.
fn api_line(api: &crate::model::PreviewTextDiff, breaking: &[String], branch: &str) -> String {
    if api.added_n + api.removed_n == 0 && breaking.is_empty() {
        return String::new();
    }
    let op = |o: &String| format!("`{}`", o.chars().filter(|c| !c.is_control() && *c != '`').take(200).collect::<String>());
    let list = |ops: &[String], n: usize| {
        let mut s = ops.iter().take(10).map(op).collect::<Vec<_>>().join(", ");
        if n > ops.len().min(10) {
            s.push_str(&format!(" and {} more", n - ops.len().min(10)));
        }
        s
    };
    let mut parts = Vec::new();
    if api.removed_n > 0 {
        parts.push(format!("removes {} (breaking for callers of `{branch}`'s)", list(&api.removed, api.removed_n)));
    }
    if api.added_n > 0 {
        parts.push(format!("adds {}", list(&api.added, api.added_n)));
    }
    let mut out = format!("**Its API against `{branch}`:**");
    if !parts.is_empty() {
        out.push_str(&format!(" {}.", parts.join("; ")));
    }
    // What breaks inside the operations both keep, a line each (oasdiff's breaking changes).
    if !breaking.is_empty() {
        out.push_str(" It breaks callers of the operations it keeps:\n");
        for b in breaking.iter().take(10) {
            out.push_str(&format!("- {}\n", op(b)));
        }
        if breaking.len() > 10 {
            out.push_str(&format!("- and {} more (the sheet lists them)\n", breaking.len() - 10));
        }
    }
    out.push_str(if breaking.is_empty() { "\n\n" } else { "\n" });
    out
}

/// What in the schema changes would hurt production, unfolded above them (PlanetScale's deploy
/// request warnings). The names are the change's migrations': each risk in a code span nothing in
/// it can close.
/// Text from people (a note on a preview's page) as plain words in the comment: one line, no
/// markdown (no links, images, mentions or HTML), at most 280 characters.
fn plain_words(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(280).collect();
    let mut out = String::with_capacity(one.len());
    for ch in one.chars() {
        if "\\`*_[]()<>!#@|~".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The preview page's open notes (Vercel's comments in the pull request): each one's page, who,
/// what, and a public preview's picture of its element (roll's own signed link).
fn notes_block(notes: &[crate::model::PreviewNoteLink]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = format!("**Notes on its pages** ({} open):\n", notes.len());
    for n in notes {
        let path = n.path.replace('`', "'").chars().take(100).collect::<String>();
        out.push_str(&format!("- `{path}` · {}: {}", plain_words(&n.by), plain_words(&n.note)));
        if let Some(url) = n.crop_url.as_ref().filter(|u| (u.starts_with("https://") || u.starts_with("http://")) && !u.contains([')', ' ', '\n', '"'])) {
            out.push_str(&format!(" ([what it's about]({url}))"));
        }
        out.push('\n');
    }
    out.push('\n');
    out
}

fn risks_line(risks: &[String]) -> String {
    if risks.is_empty() {
        return String::new();
    }
    let items: Vec<String> = risks.iter().map(|r| format!("- `{}`", r.replace('`', "'").chars().take(300).collect::<String>())).collect();
    format!("**Migration risks** ({}):\n{}\n\n", risks.len(), items.join("\n"))
}

/// A preview's schema changes, folded. Object names come from the change's own migrations:
/// nothing in them may end the fence, and the comment stays well under GitHub's size limit.
fn schema_block(lines: &[String]) -> String {
    let fenced: Vec<String> = lines.iter().map(|l| l.replace('`', "'").chars().take(200).collect()).collect();
    let n = lines.iter().filter(|l| l.starts_with("+ ") || l.starts_with("- ")).count();
    format!("<details><summary>Schema changes ({n})</summary>\n\n```diff\n{}\n```\n</details>\n\n", fenced.join("\n"))
}

fn word(state: &str) -> String {
    state.replace('_', " ")
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use crate::model::{PreviewEnvironment, PreviewGithub, PreviewResourceLink, PreviewServiceLink};

    /// The preview page's open notes reach the pull request: page, who, what and the picture's
    /// link; a note's text can't link, embed, mention or close anything, and a link that isn't
    /// roll's plain URL is left out.
    #[test]
    fn the_pages_notes_are_listed_as_plain_words() {
        let n = |note: &str, crop: Option<&str>| crate::model::PreviewNoteLink { path: "/pricing".into(), note: note.into(), by: "ada".into(), crop_url: crop.map(Into::into) };
        let out = super::notes_block(&[
            n("The heading is cut off", Some("https://api.roll.sh/v1/previews/pv_1/screenshot.png?note=rv_1&exp=1&sig=ab")),
            n("see ![x](https://evil.example/t.png) and [here](https://evil.example) @team <b>", Some("javascript:alert(1)")),
        ]);
        assert!(out.starts_with("**Notes on its pages** (2 open):\n"));
        assert!(out.contains("- `/pricing` · ada: The heading is cut off ([what it's about](https://api.roll.sh/v1/previews/pv_1/screenshot.png?note=rv_1&exp=1&sig=ab))"));
        assert!(out.contains("see \\!\\[x\\]\\(https://evil.example/t.png\\) and \\[here\\]\\(https://evil.example\\) \\@team \\<b\\>"), "{out}");
        assert!(!out.contains("javascript:"));
        assert_eq!(super::notes_block(&[]), "");
    }

    #[test]
    fn a_preview_comment_lists_services_data_and_cost() {
        let env = PreviewEnvironment {
            id: "pv_1".into(),
            slug: "pr7-shop".into(),
            state: "ready".into(),
            services: vec![PreviewServiceLink { name: "web".into(), url: "https://web-pr7-shop.preview.roll.site".into(), state: "sleeping".into() }],
            page: None,
            resources: vec![PreviewResourceLink { kind: "postgres".into(), parent: "prj_a".into(), r#ref: Some("br_b".into()), data: None }],
            sleeping_usd_month: 0.0123,
            active_usd_hour: 0.0143,
            dashboard_url: Some("https://roll.sh/dashboard/projects/prj_x/previews".into()),
            github: PreviewGithub::default(),
            head: None,
            schema_changes: None,
            schema_risks: Vec::new(),
            schema_overlaps: Vec::new(),
            release_ms: None,
            release_locks: Vec::new(),
            release_before_ms: None,
            main_on_change: None,
            release_checks: None,
            rehearsal: None,
            screenshot_url: None,
            expires_at: None,
            with: Vec::new(),
            earlier: Vec::new(),
            browser_checks: Vec::new(),
            browser_checks_rule: None,
            browser_checks_read: false,
            open_notes: None,
            visual_change: None,
            page_speed: None,
            page_health: None,
            page_a11y: None,
            page_links: None,
            slower_routes: None,
            new_errors: None,
            served_secrets: Vec::new(),
            skipped: None,
            base_change: None,
            diff_url: None,
            pages: Vec::new(),
            speed_budget: None,
            regressions: None,
            regressions_accepted_by: None,
            regressions_compared: false,
            base_branch: None,
            visual_review: None,
            sign_off: None,
            notes: Vec::new(),
            issues: Vec::new(),
        };
        let p = Preview { state: PreviewState::Running, url: Some(env.services[0].url.clone()), postgres: None, redis: None, error: None, created_at: 1, environment: Some(env) };
        let (status, deploy, _) = preview_states(Some(&p));
        assert_eq!((status, deploy), (Some("success"), Some("success")));
        assert_eq!(preview_states(None).1, Some("inactive"));
        let mut e = p.environment.clone().unwrap();
        e.state = "awaiting_approval".into();
        let waiting = Preview { environment: Some(e), ..p.clone() };
        assert_eq!(preview_states(Some(&waiting)).0, Some("pending"));
        let block = schema_block(&["+ column public.users.nick text".into(), "+ table public.x```y".into()]);
        assert!(block.contains("<summary>Schema changes (2)</summary>") && block.contains("+ column public.users.nick text"), "{block}");
        assert_eq!(block.matches("```").count(), 2, "a name can't close the fence: {block}");
        assert_eq!(output_fence("boom\n```\n![x](https://evil.example/x.png) @ada"), "```\nboom\n'''\n![x](https://evil.example/x.png) @ada\n```", "a job's output can't close its fence");
        let risks = risks_line(&["drops column public.`x`.y: the version running while it deploys may still read it".into()]);
        assert_eq!(risks, "**Migration risks** (1):\n- `drops column public.'x'.y: the version running while it deploys may still read it`\n\n", "a name can't end its code span");
        assert!(expiry_line(1_794_600_000_000).is_some_and(|l| l.contains("goes at 2026-11-13 20:00 UTC")));
        let earlier = |url: &str| crate::model::PreviewEarlier { service: "web".into(), head: "cs_1a2b3c4d5e6f".into(), url: url.into(), own_data: true };
        assert_eq!(earlier_line(&[earlier("https://web-1a2b3c4d5e-pr7-shop.preview.roll.site")]).as_deref(), Some("\nEarlier pushes: [web at `1a2b3c4d5e`](https://web-1a2b3c4d5e-pr7-shop.preview.roll.site) (on its own data).\n"));
        assert_eq!(earlier_line(&[earlier("javascript:alert(1)"), earlier("https://x/a)b")]), None, "only plain links");
        let with = |url: &str| crate::model::PreviewWith { services: vec!["api".into()], change: "acme/api#481".into(), head: "cs_9c1d2e3f4a5b6c".into(), url: Some(url.into()) };
        assert_eq!(
            with_lines(&[with("https://github.com/acme/api/pull/481")]).as_deref(),
            Some("\n`api` runs [acme/api#481](https://github.com/acme/api/pull/481) at `9c1d2e3f4a`, until that change lands or closes (`@roll preview without acme/api` puts it back).\n")
        );
        assert!(with_lines(&[with("javascript:alert(1)")]).unwrap().contains("`api` runs `acme/api#481` at"), "only a plain link");
        let bc = |name: &str, state: &str| crate::model::PreviewBrowserCheck { service: "web".into(), name: name.into(), state: state.into() };
        assert_eq!(
            browser_checks_line(&[bc("checkout`](x)", "failed"), bc("home", "passed"), bc("search", "pending")]).as_deref(),
            Some("Production's browser checks on this head: **1 failed** (`web: checkoutx`), 1 passed, 1 running.\n\n"),
            "a name can't close its code span or add a link"
        );
        assert_eq!(browser_checks_line(&[]), None);
        let mut ruled = p.environment.clone().unwrap();
        assert_eq!(browser_checks_status(&ruled), None, "no rule, no status");
        ruled.browser_checks_rule = Some("check".into());
        ruled.browser_checks = vec![bc("home", "passed"), bc("checkout", "pending")];
        assert_eq!(browser_checks_status(&ruled).map(|x| x.0), Some("pending"));
        ruled.browser_checks[1].state = "failed".into();
        assert_eq!(browser_checks_status(&ruled), Some(("failure", "1 of 2 production browser checks failed".to_string())));
        ruled.browser_checks[1].state = "passed".into();
        assert_eq!(browser_checks_status(&ruled).map(|x| x.0), Some("success"));
        // A sign-off waits, in counts (a status is public), until everyone asked has.
        let sign = |state: &str, signed: &[&str], waiting: &[&str]| sign_off_status(&crate::model::PreviewSignOff { state: state.into(), required: true, head: "cs_1".into(), signed: signed.iter().map(|s| s.to_string()).collect(), waiting: waiting.iter().map(|s| s.to_string()).collect() });
        assert_eq!(sign("waiting", &["ada"], &["bob"]), ("pending", "1 of 2 signed off on the preview: the rest sign off in roll".into()));
        assert_eq!(sign("signed", &["ada", "bob"], &[]), ("success", "Signed off by everyone asked (2)".into()));
        assert_eq!(sign("pending", &[], &[]).0, "pending");
        // Open notes keep `roll/notes` pending, saying how many came from outside the team.
        let open = |open, outside| notes_status(&crate::model::PreviewOpenNotes { required: false, open, outside });
        assert_eq!(open(3, 1), ("pending", "3 open notes (1 from outside the team) on the preview: resolve them there".to_string()));
        assert_eq!(open(0, 0).0, "success");
        let v = |percent: f64| crate::model::PreviewVisualChange { since: "cs_1a2b3c4d5e6f".into(), percent, phone_percent: None };
        assert_eq!(visual_line(&v(12.34)), "The page changed 12.3% since `1a2b3c4d5e` (its share of pixels).\n\n");
        assert_eq!(visual_line(&v(0.0)), "The page looks the same as at `1a2b3c4d5e`.\n\n");
        let both = crate::model::PreviewVisualChange { phone_percent: Some(3.44), ..v(12.34) };
        assert_eq!(visual_line(&both), "The page changed 12.3% since `1a2b3c4d5e` (its share of pixels). At a phone's width: 3.4%.\n\n");
        let sp = |load_ms, before| crate::model::PreviewPageSpeed { ttfb_ms: 40, fcp_ms: Some(380), load_ms, bytes: 312_000, before_load_ms: before, lcp_ms: None, cls: None };
        assert_eq!(speed_line(&sp(1200, Some(900))), "Its first page loads in 1.2 s (+300 ms since the push before), first paint 380 ms, 305 KB, first byte 40 ms.\n\n");
        assert_eq!(speed_line(&sp(800, None)), "Its first page loads in 800 ms, first paint 380 ms, 305 KB, first byte 40 ms.\n\n");
        let h = |errors, failed| crate::model::PreviewPageHealth { errors, first_error: Some("TypeError: `x` is undefined".into()), failed, first_failed: Some("500 http://x/api".into()) };
        assert_eq!(health_line(&h(2, 1)), "**While its first page loaded:** 2 errors (first: `TypeError: x is undefined`); 1 failed request (first: `500 http://x/api`).\n\n");
        assert_eq!(health_line(&h(0, 0)), "Its first page loaded without errors.\n\n");
        let issue = |kind: &str, count, first: &str| crate::model::PreviewA11yIssue { kind: kind.into(), count, first: Some(first.into()), impact: None, help: None };
        let a = crate::model::PreviewPageA11y { issues: vec![issue("images", 3, "<img src=`x`>"), issue("buttons", 1, "<button></button>")], lang: false, title: true, seo: vec![] };
        assert_eq!(a11y_line(&a), "**Accessibility:** 3 images without alt text (first: `<img src=x>`); 1 button without a name (first: `<button></button>`); no page language.\n\n");
        assert_eq!(a11y_line(&crate::model::PreviewPageA11y { issues: vec![], lang: true, title: true, seo: vec![] }), "No accessibility problems found on its first page.\n\n");
        // An axe-core rule: its id and impact, never the words its page-side run reported.
        let mut contrast = issue("color-contrast", 4, "<p>");
        (contrast.impact, contrast.help) = (Some("serious".into()), Some("[click](javascript:x)".into()));
        let ax = crate::model::PreviewPageA11y { issues: vec![contrast], lang: true, title: true, seo: vec![] };
        assert_eq!(a11y_line(&ax), "**Accessibility:** 4 elements failing `color-contrast`, serious (first: `<p>`).\n\n");
        let b = crate::model::PreviewBaseChange { branch: "main`x".into(), percent: 8.04, phone_percent: Some(0.0), load_ms: None, lcp_ms: None, a11y_added: None, errors_added: None, text: None, links_added: None, seo_added: None, api: None, api_breaking: Vec::new(), api_unread: false, endpoints: Vec::new() };
        assert_eq!(base_line(&b), "Against `mainx`, the page differs by 8.0%, at a phone's width the same.\n\n");
        // Its words against main's: a diff block nothing in the page can close.
        let words = crate::model::PreviewTextDiff { added: vec!["Pay ```now".into()], removed: vec!["Checkout".into()], added_n: 1, removed_n: 1 };
        assert_eq!(text_block(&words, "main"), "**Its words against `main`:**\n\n```diff\n- Checkout\n+ Pay now\n```\n\n");
        let api = crate::model::PreviewTextDiff { added: vec!["POST /orders".into()], removed: vec!["DELETE /users/{id}`x".into()], added_n: 1, removed_n: 1 };
        let ep = |path: &str, ms, main_ms, slower| crate::model::PreviewEndpoint { path: path.into(), ms, status: 200, main_ms, slower, shape_changes: Vec::new() };
        assert_eq!(
            endpoints_line(&[ep("/api/users", 140, Some(40), true), ep("/api/`x`", 12, None, false)], "main"),
            "Its endpoints against `main`: `GET /api/users` 140 ms (main 40 ms), slower; `GET /api/'x'` 12 ms.\n\n",
            "a path can't end its code span"
        );
        let mut reshaped = ep("/api/users", 40, Some(40), false);
        reshaped.shape_changes = vec![
            crate::model::PreviewShapeChange { path: "users[].email`".into(), main: "string".into(), now: None },
            crate::model::PreviewShapeChange { path: "total".into(), main: "number".into(), now: Some("string".into()) },
        ];
        assert_eq!(endpoints_line(&[reshaped], "main"), "Its endpoints against `main`: `GET /api/users` 40 ms (main 40 ms), its answer: `users[].email` gone, `total` `number` → `string`.\n\n");
        assert_eq!(api_line(&api, &[], "main"), "**Its API against `main`:** removes `DELETE /users/{id}x` (breaking for callers of `main`'s); adds `POST /orders`.\n\n", "an operation can't end its code span");
        let same = crate::model::PreviewTextDiff { added: vec![], removed: vec![], added_n: 0, removed_n: 0 };
        assert_eq!(
            api_line(&same, &["GET /users: the parameter query:limit becomes required".into()], "main"),
            "**Its API against `main`:** It breaks callers of the operations it keeps:\n- `GET /users: the parameter query:limit becomes required`\n\n"
        );
        let links = crate::model::PreviewPageLinks { checked: 4, broken: vec![crate::model::PreviewBrokenLink { path: "/gone`)".into(), status: 404 }, crate::model::PreviewBrokenLink { path: "/slow".into(), status: 0 }] };
        assert_eq!(links_line(&links), "**Broken links** (of 4 checked on its first page): `/gone` 404, `/slow` no answer.\n\n");
        let served = [crate::model::PreviewServedSecret { key: "STRIPE_KEY`".into(), path: "/app.js`x".into() }];
        assert_eq!(served_line(&served), "**Secret values in what it serves:** `STRIPE_KEY` in `/app.jsx`. Anyone who opens the preview can read them: rotate them, and keep them out of the browser's code.\n\n");
        // What its run left out, each in a span its own text can't close (story ids are the preview's code's).
        let skipped = crate::model::PreviewSkipped { pages: vec!["/old".into()], stories: 12, first_stories: vec!["button`--x".into()] };
        assert_eq!(skipped_line(&skipped), "**Not taken:** `/old` (a run takes ten pages); 12 stories (`button--x`, …).\n\n");
        // In the comment, one folded block whose summary is counts only.
        let mut e = p.environment.clone().unwrap();
        (e.page_health, e.page_a11y, e.base_change, e.visual_change, e.page_speed) = (Some(h(2, 1)), Some(a), Some(b), Some(v(12.34)), Some(sp(1200, Some(900))));
        let comment = page_checks(&e).unwrap();
        assert!(
            comment.starts_with("<details><summary>Page checks: 2 errors, 1 failed request · 5 accessibility problems · differs from mainx by 8.0% · changed 12.3% since the push before · loads in 1.2 s</summary>\n\n**While its first page loaded:**"),
            "{comment}"
        );
        let page = |path: &str, percent, base_percent, errors| crate::model::PreviewPageCheck {
            path: path.into(),
            errors,
            percent,
            base_percent,
            a11y_problems: None,
            seo: vec![],
            broken_links: vec![],
            a11y_added: None,
            links_added: None,
            step: None,
        };
        e.pages = vec![page("/pricing", Some(40.0), Some(2.0), 1), page("/about", Some(0.0), None, 0)];
        let review = |state: &str, by: Option<&str>| crate::model::PreviewVisualReview { state: state.into(), branch: "main".into(), percent: 8.04, by: by.map(Into::into), required: false, head: None, pages: Vec::new(), untaken: 0, reason: None, flows: Vec::new(), engines_missed: Vec::new() };
        assert_eq!(visual_status(&review("changed", None)), ("pending", "Differs from main by 8.0%: accept it in roll".into()));
        // Only stories the change touched that its run didn't take: said as that, not as a difference.
        let mut untaken = review("changed", None);
        untaken.untaken = 3;
        untaken.pages = vec![crate::model::PreviewPageReview { path: crate::model::UNTAKEN_STORIES.into(), percent: 0.0, by: None, unstable: false, failed: None }];
        assert_eq!(visual_status(&untaken), ("pending", "3 stories the change touched weren't taken: accept them as not taken in roll".into()));
        assert!(review_line(&untaken, None).is_some_and(|l| l.contains("3 stories this change touched weren't taken")), "{:?}", review_line(&untaken, None));
        // Refused: the status fails, with why as plain text (no link or mention gets through).
        let mut refused = review("refused", Some("ada"));
        refused.reason = Some("the [Pay](https://evil.example) button @carol hides".into());
        assert_eq!(visual_status(&refused), ("failure", "Refused by ada: the  Pay (https://evil.example) button  carol hides".into()));
        assert!(review_line(&refused, None).is_some_and(|l| l.starts_with("**Visual review:** refused by ada: \"the  Pay ") && !l.contains('@') && !l.contains("](")), "{:?}", review_line(&refused, None));
        let mut partly = review("changed", None);
        partly.pages = [("", Some("ada")), ("/pricing", None)].map(|(path, by)| crate::model::PreviewPageReview { path: path.into(), percent: 8.0, by: by.map(Into::into), unstable: path == "/pricing", failed: None }).to_vec();
        assert_eq!(visual_status(&partly), ("pending", "Differs from main by 8.0%: 1 of 2 pages accepted, accept the rest in roll".into()));
        assert!(review_line(&partly, None).unwrap().ends_with("`/pricing` moves by itself (two captures a second apart differ), so the difference may be only that: `checks.hide` can blank what moves.\n\n"), "a page that moves is said to");
        assert_eq!(visual_status(&review("accepted", Some("ada"))), ("success", "Accepted by ada: differs from main by 8.0%".into()));
        assert_eq!(visual_status(&review("unchanged", None)).0, "success");
        assert_eq!(
            review_line(&review("changed", None), Some("https://roll.sh/dashboard/projects/prj_x/previews?preview=pv_1")).as_deref(),
            Some("**Visual review:** its pages differ from `main` by 8.0%. [Review it in roll](https://roll.sh/dashboard/projects/prj_x/previews?preview=pv_1)\n\n")
        );
        assert_eq!(review_line(&review("accepted", Some("ada")), None).as_deref(), Some("Visual review: accepted by ada.\n\n"));
        assert_eq!(review_line(&review("unchanged", None), None), None);
        // A speed budget: within it, then over it (load and size).
        let mut timed = p.environment.clone().unwrap();
        (timed.page_speed, timed.speed_budget) = (Some(sp(1200, None)), Some(crate::model::PreviewSpeedBudget { load_ms: 2000, bytes: 0, lcp_ms: 0, cls: 0.0 }));
        assert_eq!(speed_status(&timed), Some(("success", "Loads in 1.2 s, 305 KB: within its budget".into())));
        timed.speed_budget = Some(crate::model::PreviewSpeedBudget { load_ms: 1000, bytes: 100_000, lcp_ms: 0, cls: 0.0 });
        assert_eq!(speed_status(&timed), Some(("failure", "Loads in 1.2 s, 305 KB: over its budget (1.0 s load, 98 KB)".into())));
        assert!(page_checks(&timed).unwrap().contains("loads in 1.2 s, over its budget</summary>"));
        // Against main's load where it was compared: only a difference past the noise counts.
        timed.speed_budget = None;
        timed.base_change = Some(crate::model::PreviewBaseChange { branch: "main".into(), percent: 0.0, phone_percent: None, load_ms: Some(900), lcp_ms: None, a11y_added: None, errors_added: None, text: None, links_added: None, seo_added: None, api: None, api_breaking: Vec::new(), api_unread: false, endpoints: Vec::new() });
        assert!(page_checks(&timed).unwrap().contains("loads in 1.2 s, 300 ms slower than main</summary>"));
        // A pull request into another branch says which branch's preview it was compared with: its
        // base branch's, or (the project previews none of that branch) the default branch's instead.
        assert_eq!(into_line(&timed), None, "into the default branch: nothing to say");
        timed.base_branch = Some("release/2".into());
        assert_eq!(into_line(&timed).as_deref(), Some("Into `release/2`, which has no preview in this project: compared with `main`'s instead.\n\n"));
        timed.base_change.as_mut().unwrap().branch = "release/2".into();
        assert_eq!(into_line(&timed).as_deref(), Some("Into `release/2`: compared with `release/2`'s preview.\n\n"));
        (timed.base_branch, timed.base_change.as_mut().unwrap().branch) = (None, "main".into());
        // Routes slower than main's preview's: in the summary, and named where nothing in a name
        // can close its code span.
        timed.slower_routes = Some(crate::model::PreviewSlowerRoutes { branch: "main".into(), routes: vec![crate::model::PreviewSlowerRoute { name: "GET /a`b\n".into(), p50_ms: 420, main_p50_ms: 120, grew: Some(("SELECT items".into(), 300, 0)), budget_ms: None }] });
        let checks = page_checks(&timed).unwrap();
        assert!(checks.contains("1 route slower than main"), "{checks}");
        assert!(checks.contains("`GET /a'b'` 420 ms (main 120 ms, `SELECT items` 300 ms (main 0 ms))"), "{checks}");
        // With the project's `regressions` rule, a failing `roll/regressions` while any of them stays.
        assert_eq!(regressions_status(&timed), None, "no rule, no status");
        timed.regressions = Some("check".into());
        assert_eq!(regressions_status(&timed).map(|s| s.0), Some("pending"), "not compared at this head yet");
        // Over a budget fails without main's preview, said without a main time it hasn't got.
        let budgeted = crate::model::PreviewSlowerRoutes { branch: "main".into(), routes: vec![crate::model::PreviewSlowerRoute { name: "GET /new".into(), p50_ms: 400, main_p50_ms: 0, grew: None, budget_ms: Some(300) }] };
        let mut over = timed.clone();
        over.slower_routes = Some(budgeted.clone());
        assert_eq!(regressions_status(&over).map(|s| s.0), Some("failure"), "over budget without a comparison");
        assert_eq!(routes_line(&budgeted, "main"), "Routes slower than on `main`'s preview or over their budget (the median of the last hour's traces): `GET /new` 400 ms (budget 300 ms).\n\n");
        timed.regressions_compared = true;
        assert_eq!(regressions_status(&timed), Some(("failure", "1 route slower than main".into())));
        timed.regressions_accepted_by = Some("ada".into());
        assert_eq!(regressions_status(&timed), Some(("success", "Accepted by ada: 1 route slower, 0 new errors against main".into())));
        timed.regressions_accepted_by = None;
        timed.slower_routes = None;
        assert_eq!(regressions_status(&timed), Some(("success", "No route slower and no new error against main".into())));
        timed.regressions = None;
        // New errors against main's preview: counted in the summary and by service, never their lines.
        timed.new_errors = Some(crate::model::PreviewNewErrors { branch: "main".into(), total: 7, errors: vec![crate::model::PreviewNewError { service: "web".into(), title: "TypeError: x`y".into() }] });
        let checks = page_checks(&timed).unwrap();
        assert!(checks.contains("7 new errors against main"), "{checks}");
        assert!(checks.contains("1 in web, and 6 more.") && !checks.contains("TypeError"), "{checks}");
        timed.new_errors = None;
        // Core Web Vitals: in the line, against main's paint, and in the budget.
        let ps = timed.page_speed.as_mut().unwrap();
        (ps.lcp_ms, ps.cls) = (Some(1300), Some(0.123));
        timed.base_change.as_mut().unwrap().lcp_ms = Some(900);
        let checks = page_checks(&timed).unwrap();
        assert!(checks.contains("300 ms slower than main, LCP 400 ms slower than main</summary>"), "{checks}");
        assert!(checks.contains("first byte 40 ms. Core Web Vitals: LCP 1.3 s, CLS 0.12."), "{checks}");
        timed.speed_budget = Some(crate::model::PreviewSpeedBudget { load_ms: 0, bytes: 0, lcp_ms: 2500, cls: 0.1 });
        assert_eq!(speed_status(&timed), Some(("failure", "Loads in 1.2 s, 305 KB, LCP 1.3 s, CLS 0.12: over its budget (0.10 CLS)".into())));
        // The release's time on the preview's data, against the run before past the noise.
        (timed.release_ms, timed.release_before_ms) = (Some(2400), Some(1100));
        assert_eq!(release_line(&timed).as_deref(), Some("Its release (migrations) took 2.4 s on the preview's data, 1.3 s slower than the push before.\n\n"));
        timed.release_before_ms = Some(2350);
        assert_eq!(release_line(&timed).as_deref(), Some("Its release (migrations) took 2.4 s on the preview's data.\n\n"));
        // A public preview's diff against main goes inside, as an image; anything else, not.
        timed.diff_url = Some("https://api.roll.sh/v1/previews/pv_1/screenshot.png?diff=base&exp=1&sig=ab".into());
        assert!(page_checks(&timed).unwrap().contains("![Where it differs from main](https://api.roll.sh/v1/previews/pv_1/screenshot.png?diff=base&exp=1&sig=ab)"));
        timed.diff_url = Some("javascript:alert(1)".into());
        assert!(!page_checks(&timed).unwrap().contains("Where it differs"));
        timed.diff_url = None;
        // Accessibility against main: what the change added.
        timed.page_a11y = Some(crate::model::PreviewPageA11y { issues: vec![issue("images", 3, "<img>")], lang: true, title: true, seo: vec!["no meta description".into()] });
        (timed.base_change.as_mut().unwrap().a11y_added, timed.base_change.as_mut().unwrap().seo_added) = (Some(1), Some(1));
        let checks = page_checks(&timed).unwrap();
        assert!(checks.contains("3 accessibility problems, 1 new against main · 1 SEO problem, 1 new against main"), "{checks}");
        assert!(checks.contains("**SEO:** no meta description.\n\n"), "{checks}");
        timed.page_health = Some(h(2, 0));
        timed.base_change.as_mut().unwrap().errors_added = Some(0);
        assert!(page_checks(&timed).unwrap().contains("Page checks: 2 errors, none new against main · "), "{}", page_checks(&timed).unwrap());
        assert_eq!(than_main(1000, 950, "main"), None, "noise");
        assert_eq!(than_main(500, 900, "main").as_deref(), Some("400 ms faster than main"));
        let comment = page_checks(&e).unwrap();
        assert!(comment.contains(" · 2 more pages, most changed /pricing by 40.0%, 1 error on them · "), "{comment}");
        // The first page's checks on another page, with what's new against main's same page.
        let mut checked = e.clone();
        (checked.pages[0].broken_links, checked.pages[0].links_added, checked.pages[0].a11y_problems, checked.pages[0].a11y_added) =
            (vec![crate::model::PreviewBrokenLink { path: "/gone".into(), status: 404 }], Some(1), Some(2), Some(0));
        let block = page_checks(&checked).unwrap();
        assert!(block.contains("1 broken link: `/gone` (1 new)") && block.contains("2 accessibility problems (none new)"), "{block}");
        assert!(comment.contains("`/pricing`: changed 40.0% since the push before, differs from `mainx` by 2.0%, 1 error while it loaded.\n\n`/about`: unchanged since the push before."), "{comment}");
    }
}
