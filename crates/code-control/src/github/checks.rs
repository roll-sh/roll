//! roll's checks on a pull request, as GitHub shows them (docs/code/github-app.md, "Checks").
//!
//! - **`roll`** says them all, with the change's receipt under it: the one a branch protection rule
//!   requires, whatever checks the repo's `roll.toml` has. A check roll didn't have to run never
//!   leaves the pull request waiting.
//! - A check of roll's own has a line of its own once it ended, on a change with at most
//!   [`OWN_LINES`] of them; on a bigger one only when it failed. One an outside system reported to
//!   roll has its line whatever it is.
//! - GitHub counts requests, and lets an app make few writes a minute: a delivery is about a change,
//!   not a check, and those due together for a repo go out in one request ([`send`]), each only when
//!   what it says changed.

use super::notify::{connected, fnv};
use super::{Hub, Link, marks, set_mark_in};
use crate::model::{Change, Check, CheckStatus, DecisionKind, RepoRow};
use crate::{Code, Error, Result};
use code_github::model::{CheckConclusion, CheckOutput, CheckRunRequest, CheckRunWrite, CheckStatus as GhStatus};

/// The one check run that says it all, for a branch protection rule to require.
pub(super) const ALL: &str = "roll";
/// The most checks of roll's own a change has a line each for.
const OWN_LINES: usize = 20;
/// The most check runs in one request: GitHub makes them one after another while it's waited for.
const TOGETHER: usize = 25;

/// A check run that isn't on GitHub as it is now.
struct Owed {
    /// Its mark: `<GraphQL id> <what it said>`.
    key: String,
    says: String,
    write: CheckRunWrite,
}

impl Owed {
    /// `None` when GitHub was told the same. `says`: what decides that, when it isn't all of it.
    fn of(key: String, had: Option<&str>, sha: &str, change: &str, name: &str, says: Option<String>, run: CheckRunRequest) -> Option<Owed> {
        let says = says.unwrap_or_else(|| format!("{run:?}"));
        let says = format!("{:016x}", fnv(says.as_bytes()));
        let (id, told) = had.and_then(|v| v.split_once(' ')).map_or((None, ""), |(id, told)| (Some(id.to_string()), told));
        if told == says {
            return None;
        }
        let run = match id {
            Some(_) => run,
            None => CheckRunRequest { name: Some(name.into()), head_sha: Some(sha.into()), external_id: Some(change.into()), ..run },
        };
        Some(Owed { key, says, write: CheckRunWrite { id, run } })
    }
}

/// Bring the checks of `changes` (pull requests of one repo) up to date on GitHub: how each went.
pub(super) async fn send(code: &Code, hub: &Hub, repo_id: &str, changes: &[String]) -> Vec<Result<()>> {
    let Some((r, l)) = connected(code, repo_id) else { return changes.iter().map(|_| Ok(())).collect() };
    let mut out: Vec<Result<()>> = Vec::with_capacity(changes.len());
    let mut owed: Vec<(usize, Owed)> = Vec::new();
    for (i, change) in changes.iter().enumerate() {
        match owes(code, &r, change).await {
            Ok(some) => {
                owed.extend(some.into_iter().map(|o| (i, o)));
                out.push(Ok(()));
            }
            Err(e) => out.push(Err(e)),
        }
    }
    if owed.is_empty() {
        return out;
    }
    let node = match repository(code, hub, &r, &l).await {
        Ok(n) => n,
        Err(e) => {
            fail(&mut out, owed.iter().map(|(i, _)| *i), &e);
            return out;
        }
    };
    let mut rest = owed.as_slice();
    while !rest.is_empty() {
        let (now, later) = rest.split_at(rest.len().min(TOGETHER));
        let runs: Vec<CheckRunWrite> = now.iter().map(|(_, o)| o.write.clone()).collect();
        let answers = match hub.client.check_runs(l.installation_id, &node, &runs).await {
            Ok(a) => a,
            // GitHub is down, or says to wait: what's left waits with it.
            Err(e) => {
                fail(&mut out, rest.iter().map(|(i, _)| *i), &Error::Internal(e.into()));
                return out;
            }
        };
        let kept = code.db.write(|c| {
            for ((_, o), a) in now.iter().zip(&answers) {
                match a {
                    Ok(id) => set_mark_in(c, &o.key, &format!("{id} {}", o.says))?,
                    // Refused to change one it doesn't have (any more): the next try makes it.
                    Err(_) if o.write.id.is_some() => {
                        c.execute("DELETE FROM github_marks WHERE key = ?", [&o.key])?;
                    }
                    Err(_) => {}
                }
            }
            Ok(())
        });
        if let Err(e) = kept {
            fail(&mut out, now.iter().map(|(i, _)| *i), &e.into());
        }
        for ((i, _), a) in now.iter().zip(answers) {
            if let Err(message) = a {
                fail(&mut out, [*i], &Error::Internal(code_github::Error::Status { status: 422, message }.into()));
            }
        }
        rest = later;
    }
    out
}

/// Those that went well so far didn't after all.
fn fail(out: &mut [Result<()>], which: impl IntoIterator<Item = usize>, e: &Error) {
    for i in which {
        if out[i].is_ok() {
            out[i] = Err(again(e));
        }
    }
}

/// An error said again, for each delivery it held up: GitHub's as GitHub's, so its wait and its
/// refusals count as they do ([`super::outbox::Failure`]).
fn again(e: &Error) -> Error {
    let gh = match e {
        Error::Internal(a) => a.downcast_ref::<code_github::Error>(),
        _ => None,
    };
    match gh {
        Some(code_github::Error::RateLimited { reset }) => Error::Internal(code_github::Error::RateLimited { reset: *reset }.into()),
        Some(code_github::Error::Status { status, message }) => Error::Internal(code_github::Error::Status { status: *status, message: message.clone() }.into()),
        Some(code_github::Error::Config(s)) => Error::Internal(code_github::Error::Config(s.clone()).into()),
        Some(code_github::Error::Auth(s)) => Error::Internal(code_github::Error::Auth(s.clone()).into()),
        _ => Error::Internal(anyhow::anyhow!("{e}")),
    }
}

/// The repository's GraphQL id, kept: it never changes.
async fn repository(code: &Code, hub: &Hub, r: &RepoRow, l: &Link) -> Result<String> {
    // By its name there too: a repo connected to another one starts again.
    let key = format!("node:{}:{}/{}", r.id, l.owner, l.repo);
    if let Some(node) = super::mark(code, &key)? {
        return Ok(node);
    }
    let node = hub.client.repository_node(l.installation_id, &l.owner, &l.repo).await.map_err(|e| Error::Internal(e.into()))?;
    super::set_mark(code, &key, &node)?;
    Ok(node)
}

/// What a change's head has to say on GitHub and hasn't.
async fn owes(code: &Code, r: &RepoRow, change: &str) -> Result<Vec<Owed>> {
    let Some(c) = code.db.change(change)? else { return Ok(Vec::new()) };
    if c.github_pr.is_none() || c.repo_id != r.id {
        return Ok(Vec::new());
    }
    let Some(cs) = code.store.resolve(&r.id, &c.head)? else { return Ok(Vec::new()) };
    let (commit, _) = code.store.derive_git(&r.id, &cs)?;
    let sha = commit.hex();
    let key = |name: &str| format!("check-run:{}:{name}:{sha}", c.id);
    let theirs: Vec<&Check> = c.checks.iter().filter(|k| k.source != "github").collect();
    let ours: Vec<&Check> = theirs.iter().copied().filter(|k| k.source == "runner").collect();
    let keys: Vec<String> = theirs.iter().map(|k| key(&k.name)).chain([key(ALL)]).collect();
    let had = marks(code, &keys)?;
    let mut out = Vec::new();
    for k in &theirs {
        let key = key(&k.name);
        let had = had.get(&key).map(String::as_str);
        let shown = k.source != "runner" || had.is_some() || k.status == CheckStatus::Failure || (k.status.finished() && ours.len() <= OWN_LINES);
        if shown && let Some(o) = Owed::of(key, had, &sha, &c.id, &k.name, None, one(code, r, &c, k)) {
            out.push(o);
        }
    }
    if !ours.is_empty() {
        let key = key(ALL);
        let had = had.get(&key).map(String::as_str);
        if let Some((says, run)) = all(code, r, &c, &ours, had).await?
            && let Some(o) = Owed::of(key, had, &sha, &c.id, ALL, Some(says), run)
        {
            out.push(o);
        }
    }
    Ok(out)
}

/// One check's run.
fn one(code: &Code, r: &RepoRow, c: &Change, check: &Check) -> CheckRunRequest {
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
    let details = check.url.clone().unwrap_or_else(|| format!("{}/changes/{}", code.web_url(r), c.number));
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
    CheckRunRequest { status: Some(status), conclusion, details_url: Some(details), started_at: ts(check.started_at), completed_at: ts(check.finished_at), output, ..Default::default() }
}

/// `roll`: every check of roll's own on the head in one, and what makes it worth saying again. The
/// receipt is read when it's shown: once something failed, and once they all ended.
async fn all(code: &Code, r: &RepoRow, c: &Change, ours: &[&Check], had: Option<&str>) -> Result<Option<(String, CheckRunRequest)>> {
    let failed: Vec<&str> = ours.iter().filter(|k| k.status == CheckStatus::Failure).map(|k| k.name.as_str()).collect();
    let going = ours.iter().any(|k| !k.status.finished());
    let (status, conclusion) = match () {
        () if !failed.is_empty() => (GhStatus::Completed, Some(CheckConclusion::Failure)),
        () if going => (GhStatus::InProgress, None),
        () if ours.iter().all(|k| k.satisfied()) => (GhStatus::Completed, Some(CheckConclusion::Success)),
        // One left for a later stage, stopped, or blocked: it hasn't passed.
        () => (GhStatus::Completed, Some(CheckConclusion::ActionRequired)),
    };
    let url = format!("{}/changes/{}", code.web_url(r), c.number);
    let run = |title: &str, summary: String| CheckRunRequest {
        status: Some(status),
        conclusion,
        details_url: Some(url.clone()),
        output: Some(CheckOutput { title: title.into(), summary: format!("{summary}\n[What was checked, and why]({url})"), text: None }),
        ..Default::default()
    };
    if failed.is_empty() && going {
        let n = ours.len();
        return Ok(Some(("going".into(), run("Checking", format!("roll is running this change's checks ({n}).\n")))));
    }
    // While others still run, it's said again only when one more fails.
    let so_far = format!("failed: {}", failed.join("\n"));
    if going && had.and_then(|v| v.split_once(' ')).is_some_and(|(_, told)| told == format!("{:016x}", fnv(so_far.as_bytes()))) {
        return Ok(None);
    }
    let Some(code2) = code.me.upgrade() else { return Ok(None) };
    let (repo, of) = (r.clone(), crate::preview_readers::on_host(r, c));
    // Reads trees and kept passes: off the async threads.
    let v = tokio::task::spawn_blocking(move || code2.change_receipt(&repo, &of)).await.map_err(|e| Error::Internal(e.into()))??;
    let name = |v: &serde_json::Value| format!("`{}`", v.as_str().unwrap_or_default().replace(['`', '\n', '\r'], "'"));
    let mut summary = format!("{}\n", v["said"].as_str().unwrap_or_default());
    let unchecked: Vec<String> = v["files"].as_array().into_iter().flatten().filter(|f| f["state"] == "unchecked").map(|f| format!("- {}", name(&f["path"]))).collect();
    if !unchecked.is_empty() {
        let more = unchecked.len().saturating_sub(10);
        summary.push_str(&format!("\nNo check looks at:\n{}{}\n", unchecked[..unchecked.len() - more].join("\n"), if more > 0 { format!("\n- and {more} more") } else { String::new() }));
    }
    let reasons: Vec<String> = v["risk"]["reasons"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|x| x.replace('`', "'")).collect();
    if v["risk"]["level"] != "low" && !reasons.is_empty() {
        summary.push_str(&format!("\n{} risk:\n```text\n{}\n```\n", if v["risk"]["level"] == "high" { "High" } else { "Medium" }, reasons.join("\n")));
    }
    if let Some(n) = v["preview"]["new_errors"].as_u64() {
        let slower = v["preview"]["slower_routes"].as_array().map_or(0, Vec::len);
        let main = name(&v["preview"]["against"]);
        summary.push_str(&match (n, slower) {
            (0, 0) => format!("\nIts preview has no new errors and no slower routes than {main}'s.\n"),
            _ => format!("\nIts preview against {main}'s: new errors {n}, slower routes {slower}.\n"),
        });
        // The paths and fields are the app's own words: in code, one line each.
        if let Some(asked) = v["preview"]["replay"]["asked"].as_u64() {
            let differs = v["preview"]["replay"]["differs"].as_u64().unwrap_or_default();
            if differs == 0 {
                summary.push_str(&format!("\nroll asked both for the same {asked} requests: the answers match.\n"));
            } else {
                let lines: Vec<String> = v["preview"]["replay"]["differ"].as_array().into_iter().flatten().map(|q| {
                    let lost: Vec<String> = q["removed"].as_array().into_iter().flatten().map(&name).collect();
                    let lost = if lost.is_empty() { String::new() } else { format!(", without {}", lost.join(", ")) };
                    format!("- {} {}: {} here, {} there{lost}", q["method"].as_str().unwrap_or_default(), name(&q["path"]), q["status"], q["main_status"])
                }).collect();
                // Where anybody reads it there, only how many.
                let which = if lines.is_empty() { ".".to_string() } else { format!(":\n{}", lines.join("\n")) };
                summary.push_str(&format!("\nroll asked both for the same {asked} requests, and {differs} answer differently{which}\n"));
            }
        }
    }
    let title = match conclusion {
        Some(CheckConclusion::Success) => "Passed",
        Some(CheckConclusion::Failure) => "Failed",
        _ => "Not finished",
    };
    let says = if going { so_far } else { format!("{conclusion:?}{summary}") };
    Ok(Some((says, run(title, summary))))
}
