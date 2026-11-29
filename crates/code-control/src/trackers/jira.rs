//! Jira's half of a note's tracker issue (docs/code/automations.md, "Jira"): two step kinds for
//! the gallery's templates. roll holds no Jira connection: the issue is made by the automation's
//! own `webhook` step with the owner's API token (an automation secret), and Jira says an issue
//! is done through a webhook its admin registers at an automation's `webhook` trigger, with that
//! automation's secret as Jira's (`X-Hub-Signature`, `X-Atlassian-Webhook-Identifier`:
//! `automations::triggers::verify`).
//!
//! - `jira.track` keeps the issue Jira answered a note's create with, by Jira's own id and the
//!   site it's on, and says so as the note's reply.
//! - `jira.note_done` reads a delivery of that webhook as Jira sends it (never a template of the
//!   owner's) and marks the kept issue done when Jira says its status is in the done category.
//!   It only acts on a run its automation's signed webhook started: a run made by hand, or by any
//!   other trigger, carries someone's words, not Jira's.

use super::{JIRA, NewIssue};
use crate::Code;
use crate::agents::automations::{OwnerRef, StepContext, StepKind, StepOutcome, props};
use crate::review::preview_note;
use agent_proto::automation::{LogLevel, Retry, StepInfo};
use axum::http::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// The integration's name and the prefix of its step kinds.
pub const SOURCE: &str = "jira";

/// Register Jira's step kinds (at `automations::register_integrations`).
pub fn register(code: &Arc<Code>) {
    let r = &code.automations.registry;
    r.register_step(Arc::new(Track));
    r.register_step(Arc::new(NoteDone));
}

fn info(kind: &str, title: &str, description: &str, config: Value, output: &[&str]) -> StepInfo {
    StepInfo { kind: kind.into(), title: title.into(), description: description.into(), config, output: output.iter().map(|s| s.to_string()).collect(), integration: Some(SOURCE.into()), needs_setup: false }
}

/// A Jira issue as its REST API and its webhooks name one: its id, its key, and the site it's on
/// (the host of `self`, an https address).
#[derive(Debug, PartialEq, Eq)]
struct Issue {
    site: String,
    id: String,
    key: String,
}

fn issue_of(v: &Value) -> Result<Issue, String> {
    let id = match &v["id"] {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    if id.is_empty() || id.len() > 32 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Jira's issue has no id".into());
    }
    let key = v["key"].as_str().unwrap_or_default().trim();
    let key_ok = (3..=64).contains(&key.len()) && key.contains('-') && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !key_ok {
        return Err("Jira's issue has no key".into());
    }
    let site = v["self"].as_str().and_then(|s| url::Url::parse(s).ok()).filter(|u| u.scheme() == "https").and_then(|u| u.host_str().map(str::to_ascii_lowercase)).ok_or("Jira's issue doesn't say its site (`self`)")?;
    Ok(Issue { site, id, key: key.to_string() })
}

// --- jira.track -------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackConfig {
    /// The note's review. Default: the event's (`event.data.id`).
    #[serde(default)]
    note: Option<String>,
    /// What Jira answered the create with: `{id, key, self}`.
    issue: Value,
}

struct Track;

#[async_trait::async_trait]
impl StepKind for Track {
    fn info(&self) -> StepInfo {
        info(
            "jira.track",
            "Keep a note's Jira issue",
            "Keep the Jira issue made from a preview note, so the note is resolved when Jira says it's done",
            json!({ "type": "object", "required": ["issue"], "properties": props!({
                "issue": { "type": "string", "title": "Issue", "description": "What Jira answered the create with (the webhook step's body)", "format": "template" },
                "note": { "type": "string", "title": "Note", "description": "The note's review. Default: the event's", "format": "template" },
            }) }),
            &["key", "url", "note", "kept"],
        )
    }

    fn check(&self, _owner: &OwnerRef, config: &Value) -> Result<(), String> {
        serde_json::from_value::<TrackConfig>(config.clone()).map(|_| ()).map_err(|e| e.to_string())
    }

    fn default_retry(&self) -> Retry {
        Retry { attempts: 3, backoff_s: 5 }
    }

    async fn run(&self, ctx: &mut StepContext) -> StepOutcome {
        let c: TrackConfig = match ctx.config::<Value>().and_then(|raw| ctx.render_json(&raw)).and_then(|v| serde_json::from_value(v).map_err(|e| format!("jira.track config: {e}"))) {
            Ok(c) => c,
            Err(e) => return StepOutcome::Fail(e),
        };
        let issue = match issue_of(&c.issue) {
            Ok(i) => i,
            Err(e) => return StepOutcome::Fail(format!("{e}: set `issue` to the create's answer")),
        };
        let code = ctx.code.clone();
        let note = c.note.filter(|n| !n.trim().is_empty()).or_else(|| ctx.context()["event"]["data"]["id"].as_str().map(str::to_string)).unwrap_or_default();
        // Only a note of the team's, on a change of one of this owner's repos.
        let review = match code.db.review(note.trim()) {
            Ok(Some(r)) => r,
            Ok(None) => return StepOutcome::Fail(format!("no review {note}: set `note` to the note's")),
            Err(e) => return StepOutcome::Retry(e.to_string()),
        };
        if preview_note::parse(&review.body).is_none() || review.outside || review.dismissed {
            return StepOutcome::Fail("that review isn't a note of the team's on a preview".into());
        }
        let repo = match code.db.change(&review.change).map(|c| c.map(|c| c.repo_id)) {
            Ok(Some(repo_id)) => match code.db.repo_by_id(&repo_id) {
                Ok(Some(r)) if r.owner_id == ctx.owner().id => r,
                Ok(_) => return StepOutcome::Fail("the note isn't on one of this owner's repos".into()),
                Err(e) => return StepOutcome::Retry(e.to_string()),
            },
            Ok(None) => return StepOutcome::Fail("the note's change is gone".into()),
            Err(e) => return StepOutcome::Retry(e.to_string()),
        };
        let url = format!("https://{}/browse/{}", issue.site, issue.key);
        let new = NewIssue { owner_id: &ctx.owner().id, tracker: JIRA, site: &issue.site, issue_id: &issue.id, key: &issue.key, url: &url, repo_id: &repo.id, change_id: Some(&review.change), note: Some(&review.id), work_id: None };
        let kept = match super::record(code.db.sql(), &new) {
            Ok(k) => k,
            Err(e) => return StepOutcome::Retry(e.to_string()),
        };
        // Said once, as the note's reply (the page lists it under the note). Best effort: the
        // issue is kept either way.
        if kept {
            let body = preview_note::reply_body(&review.id, &format!("Sent to Jira as [{}]({url}).", issue.key));
            let a = ctx.api(Method::POST, &format!("/v1/code/changes/{}/reviews", review.change), Some(json!({ "verdict": "comment", "body": body }))).await;
            if !a.ok() {
                ctx.log(LogLevel::Warn, format!("the note's reply naming its issue wasn't made: {}", a.error()));
            }
        }
        StepOutcome::Done(json!({ "key": issue.key, "url": url, "note": review.id, "kept": kept }))
    }
}

// --- jira.note_done ---------------------------------------------------------------------------

struct NoteDone;

/// What a Jira delivery says of its issue: the issue, and whether its status is in Jira's done
/// category (`issue.fields.status.statusCategory.key`: `new`, `indeterminate` or `done`).
fn delivery_of(body: &Value) -> Result<(Issue, bool), String> {
    let event = body["webhookEvent"].as_str().unwrap_or_default();
    if !matches!(event, "jira:issue_updated" | "jira:issue_created") {
        return Err(format!("not an issue's update ({})", if event.is_empty() { "no webhookEvent" } else { event }));
    }
    let issue = issue_of(&body["issue"])?;
    let done = body["issue"]["fields"]["status"]["statusCategory"]["key"].as_str() == Some("done");
    Ok((issue, done))
}

#[async_trait::async_trait]
impl StepKind for NoteDone {
    fn info(&self) -> StepInfo {
        info(
            "jira.note_done",
            "Resolve a note when its Jira issue is done",
            "On a delivery of Jira's webhook to this automation: when the issue is one kept for a preview note and Jira says it's done, roll resolves the note",
            json!({ "type": "object", "properties": {} }),
            &["done", "key", "why"],
        )
    }

    fn check(&self, _owner: &OwnerRef, config: &Value) -> Result<(), String> {
        if config.as_object().is_some_and(|o| !o.is_empty()) { Err("jira.note_done takes no settings: it reads Jira's delivery as Jira sent it".into()) } else { Ok(()) }
    }

    fn default_retry(&self) -> Retry {
        Retry { attempts: 3, backoff_s: 5 }
    }

    async fn run(&self, ctx: &mut StepContext) -> StepOutcome {
        let event = &ctx.context()["event"];
        // Only the automation's own signed webhook: a run by hand, or from any other trigger,
        // would be resolving a note from what someone typed.
        if event["source"].as_str() != Some("webhook") {
            return StepOutcome::Fail("only Jira's own signed delivery says an issue is done: this run didn't start from the automation's webhook".into());
        }
        let skip = |why: String| StepOutcome::Done(json!({ "done": false, "key": Value::Null, "why": why }));
        let (issue, done) = match delivery_of(&event["data"]["body"]) {
            Ok(d) => d,
            Err(why) => return skip(why),
        };
        if !done {
            return skip(format!("{} isn't done", issue.key));
        }
        let code = ctx.code.clone();
        let owner = ctx.owner().id.clone();
        let closed = code.db.sql().write(|c| -> code_sql::Result<Option<bool>> {
            let Some(kept) = super::find(c, &owner, JIRA, &issue.site, &issue.id)? else { return Ok(None) };
            Ok(Some(super::close(c, &kept.id, "done")?))
        });
        match closed {
            Ok(Some(true)) => {
                code.notes_closed();
                StepOutcome::Done(json!({ "done": true, "key": issue.key, "why": "its note is resolved by roll" }))
            }
            Ok(Some(false)) => skip(format!("{} was done already", issue.key)),
            Ok(None) => skip(format!("{} isn't an issue roll kept for a note", issue.key)),
            Err(e) => StepOutcome::Retry(e.to_string()),
        }
    }
}
