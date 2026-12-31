//! Bitbucket's webhook deliveries (support.atlassian.com/bitbucket-cloud/docs/event-payloads/).
//! A hook with a secret signs each body: `X-Hub-Signature: sha256=<hex HMAC-SHA256 of the body>`
//! (docs/manage-webhooks). `X-Event-Key` names the event; `X-Request-UUID` is the delivery's id,
//! the same on Bitbucket's retries (`X-Attempt-Number` counts those).

use super::model::{Account, Comment, PullRequest, RefChange, Repository};
use crate::error::ForgeError;
use crate::event::{CommentDraft, Event, Headers, RepositoryChange, ReviewDraft};
use crate::forge::{Thread, Verdict};
use crate::Result;
use roll_crypto::hmac::{Hmac, Mac};
use serde::Deserialize;
use roll_crypto::sha2::Sha256;

/// What roll subscribes a repository's hook to. Issue events aren't here: Atlassian removed
/// Bitbucket Cloud's issue tracker on 2026-08-20.
pub const HOOK_EVENTS: [&str; 15] = [
    "repo:push",
    "repo:updated",
    "repo:transfer",
    "repo:deleted",
    "pullrequest:created",
    "pullrequest:updated",
    "pullrequest:fulfilled",
    "pullrequest:rejected",
    "pullrequest:comment_created",
    "pullrequest:comment_resolved",
    "pullrequest:comment_reopened",
    "pullrequest:approved",
    "pullrequest:unapproved",
    "pullrequest:changes_request_created",
    "pullrequest:changes_request_removed",
];

/// The delivery's id, for de-duplication: `X-Request-UUID`.
pub fn delivery_id(headers: &Headers, _body: &[u8]) -> Option<String> {
    headers.get("X-Request-UUID").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The repository a delivery is about: its `{uuid}`, as [`crate::RemoteRepo::id`] has it.
pub fn repository_id(_headers: &Headers, body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    v["repository"]["uuid"].as_str().map(str::to_owned)
}

fn bad(why: &str) -> ForgeError {
    ForgeError::Invalid(format!("bitbucket webhook: {why}"))
}

/// The digest in `X-Hub-Signature`. A hook without a secret sends no signature, so a missing one is an error too.
pub fn signature(headers: &Headers) -> Result<[u8; 32]> {
    let header = headers.get("X-Hub-Signature").ok_or_else(|| bad("no X-Hub-Signature"))?;
    // Atlassian may add methods; sha256 is the only one it sends today.
    let sig = header.trim().strip_prefix("sha256=").ok_or_else(|| bad("signature isn't sha256"))?;
    let mut digest = [0; 32];
    hex::decode_to_slice(sig, &mut digest).map_err(|_| bad("signature isn't hex"))?;
    Ok(digest)
}

/// Check `X-Hub-Signature` against `secret`, in constant time.
pub fn verify(headers: &Headers, body: &[u8], secret: &str) -> Result<()> {
    let sig = signature(headers)?;
    if secret.is_empty() {
        return Err(bad("no secret to check against"));
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac takes any key length");
    mac.update(body);
    mac.verify_slice(&sig).map_err(|_| bad("signature doesn't match"))
}

/// The `X-Hub-Signature` value for `body` (tests, replays).
pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac takes any key length");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// A verified delivery as one [`Event`]. A `repo:push` can move several refs at once: this is the
/// first branch or tag it moved; [`parse_all`] has every one.
pub fn parse(headers: &Headers, body: &[u8]) -> Result<Event> {
    Ok(parse_all(headers, body)?.into_iter().next().unwrap_or_else(|| Event::Ignored(event_key(headers).unwrap_or_default().to_owned())))
}

/// A verified delivery as events: one per ref for a `repo:push`, one for anything else.
/// The headers [`parse_all`], [`delivery_id`] and [`repository_id`] read: all a recorded
/// delivery keeps.
pub const PARSE_HEADERS: &[&str] = &["X-Event-Key", "X-Request-UUID"];

pub fn parse_all(headers: &Headers, body: &[u8]) -> Result<Vec<Event>> {
    let Some(key) = event_key(headers) else {
        return Err(ForgeError::Invalid("bitbucket webhook: no X-Event-Key".into()));
    };
    // Only what roll subscribes to is read; anything else is logged by its key.
    if !HOOK_EVENTS.contains(&key) {
        return Ok(vec![Event::Ignored(key.into())]);
    }
    let d: Delivery = serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(format!("bitbucket {key} delivery: {e}")))?;
    let one = |e: Event| Ok(vec![e]);
    match key {
        "repo:push" => {
            let sender = d.actor.as_ref().and_then(Account::id);
            let pushes: Vec<Event> = d.push.changes.iter().filter_map(|c| c.draft(sender.clone())).map(Event::Push).collect();
            if pushes.is_empty() {
                return one(Event::Ignored(key.into()));
            }
            Ok(pushes)
        }
        "pullrequest:created" | "pullrequest:updated" | "pullrequest:fulfilled" | "pullrequest:rejected" => {
            one(Event::Change(d.pullrequest.ok_or_else(|| missing(key, "pullrequest"))?.draft()))
        }
        "pullrequest:comment_created" => {
            let pr = d.pullrequest.ok_or_else(|| missing(key, "pullrequest"))?;
            let c = d.comment.ok_or_else(|| missing(key, "comment"))?;
            one(Event::Comment(CommentDraft {
                id: c.id.to_string(),
                on: Thread::Change(pr.id),
                body: c.content.raw.clone(),
                author: d.actor.as_ref().and_then(Account::id),
                // A comment says nothing of its author's rights: the caller asks `can_push`.
                outside: true,
                url: c.url(),
                at: c.inline.as_ref().and_then(|i| i.at()),
                // A reply names the comment it answers; the caller finds that one's thread.
                thread: c.parent.as_ref().map(|p| p.id.to_string()),
                // roll subscribes to new comments only.
                edited: false,
                // The author is the account's uuid already.
                author_id: None,
            }))
        }
        "pullrequest:comment_resolved" | "pullrequest:comment_reopened" => {
            let pr = d.pullrequest.ok_or_else(|| missing(key, "pullrequest"))?;
            let c = d.comment.ok_or_else(|| missing(key, "comment"))?;
            one(Event::Resolved { change: pr.id, thread: c.id.to_string(), resolved: key.ends_with("resolved"), by: d.actor.as_ref().and_then(Account::id) })
        }
        // Bitbucket keeps one approval and one request for changes per person: the verdict is
        // named after them, so the next replaces it.
        "pullrequest:approved" | "pullrequest:unapproved" | "pullrequest:changes_request_created" | "pullrequest:changes_request_removed" => {
            let pr = d.pullrequest.ok_or_else(|| missing(key, "pullrequest"))?;
            let Some(who) = d.actor.as_ref().and_then(Account::id) else { return one(Event::Ignored(key.into())) };
            let verdict = match key {
                "pullrequest:approved" => Verdict::Approve,
                "pullrequest:changes_request_created" => Verdict::RequestChanges,
                _ => Verdict::Comment,
            };
            one(Event::Review(ReviewDraft {
                change: pr.id,
                id: format!("verdict:{who}"),
                author: Some(who),
                author_id: None,
                verdict,
                body: String::new(),
                outside: true,
                // A 12-character hash: the caller compares it with the change's head.
                head: Some(pr.source.hash().to_string()).filter(|h| !h.is_empty()),
                url: pr.links.html(),
            }))
        }
        // Only the details Bitbucket lists (name, description, website, language) send this; a
        // rename is the one roll follows.
        "repo:updated" => match d.changes.and_then(|c| c.full_name).map(|f| f.new).filter(|n| !n.is_empty()) {
            Some(path) => one(Event::Repository(RepositoryChange::Renamed { path })),
            None => one(Event::Ignored(key.into())),
        },
        // Moved to another workspace: its path now.
        "repo:transfer" => match d.repository.map(|r| r.full_name).filter(|n| !n.is_empty()) {
            Some(path) => one(Event::Repository(RepositoryChange::Renamed { path })),
            None => Err(missing(key, "repository")),
        },
        "repo:deleted" => one(Event::Repository(RepositoryChange::Deleted)),
        other => one(Event::Ignored(other.into())),
    }
}

fn event_key<'a>(headers: &Headers<'a>) -> Option<&'a str> {
    headers.get("X-Event-Key").map(str::trim).filter(|k| !k.is_empty())
}

fn missing(key: &str, field: &str) -> ForgeError {
    ForgeError::Invalid(format!("bitbucket {key} delivery has no {field}"))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Delivery {
    actor: Option<Account>,
    repository: Option<Repository>,
    push: Push,
    pullrequest: Option<PullRequest>,
    comment: Option<Comment>,
    changes: Option<RepoChanges>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Push {
    changes: Vec<RefChange>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RepoChanges {
    full_name: Option<OldNew>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OldNew {
    new: String,
}
