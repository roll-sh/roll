//! Data Center's webhook deliveries (confluence.atlassian.com/bitbucketserver, "Event payload"
//! and "Manage webhooks"). A hook with a secret signs each body:
//! `X-Hub-Signature: sha256=<hex HMAC-SHA256 of the body>`. `X-Event-Key` names the event and
//! `X-Request-Id` is the delivery's id. The "Test connection" button sends `diagnostics:ping`.

use super::model::{Comment, PullRequest, PushedCommit, RefChange, Repository, User, Participant};
use crate::error::ForgeError;
use crate::event::{CommentDraft, Event, Headers, RepositoryChange};
use crate::forge::{Thread, Verdict};
use crate::Result;
use roll_crypto::hmac::{Hmac, Mac};
use serde::Deserialize;
use roll_crypto::sha2::Sha256;

/// What roll subscribes a repository's hook to. Data Center has no event for a repository's
/// deletion, its visibility or its default branch: roll's reconcile reads those.
pub const HOOK_EVENTS: [&str; 13] = [
    "repo:refs_changed",
    "repo:modified",
    "pr:opened",
    "pr:from_ref_updated",
    "pr:modified",
    "pr:merged",
    "pr:declined",
    "pr:deleted",
    "pr:comment:added",
    "pr:comment:edited",
    "pr:reviewer:approved",
    "pr:reviewer:unapproved",
    "pr:reviewer:needs_work",
];

/// The headers [`parse_all`], [`delivery_id`] and [`repository_id`] read: all a recorded delivery
/// keeps.
pub const PARSE_HEADERS: &[&str] = &["X-Event-Key", "X-Request-Id"];

/// The delivery's id, for de-duplication: `X-Request-Id`.
pub fn delivery_id(headers: &Headers, _body: &[u8]) -> Option<String> {
    headers.get("X-Request-Id").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The repository a delivery is about: its numeric id, as [`crate::RemoteRepo::id`] has it.
pub fn repository_id(_headers: &Headers, body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    [&v["repository"]["id"], &v["new"]["id"], &v["pullRequest"]["toRef"]["repository"]["id"]].into_iter().find_map(|id| id.as_u64()).map(|id| id.to_string())
}

fn bad(why: &str) -> ForgeError {
    ForgeError::Invalid(format!("Bitbucket Data Center webhook: {why}"))
}

/// The digest in `X-Hub-Signature`. A hook without a secret sends no signature, so a missing one is an error too.
pub fn signature(headers: &Headers) -> Result<[u8; 32]> {
    let header = headers.get("X-Hub-Signature").ok_or_else(|| bad("no X-Hub-Signature"))?;
    // HMAC-SHA256 is the default; a hook set to another algorithm isn't one roll made.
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

/// A verified delivery as events: one per ref for a `repo:refs_changed`, one for anything else.
pub fn parse_all(headers: &Headers, body: &[u8]) -> Result<Vec<Event>> {
    let Some(key) = headers.get("X-Event-Key").map(str::trim).filter(|k| !k.is_empty()) else {
        return Err(ForgeError::Invalid("Bitbucket Data Center webhook: no X-Event-Key".into()));
    };
    let one = |e: Event| Ok(vec![e]);
    // The "Event payload" page's sample of "Changes requested" carries this key (its text says
    // `pr:reviewer:needs_work`), and the target-branch event isn't subscribed but means the same.
    let known = HOOK_EVENTS.contains(&key) || matches!(key, "diagnostics:ping" | "pr:reviewer:changes_requested" | "pr:to_ref_updated");
    if !known {
        return one(Event::Ignored(key.into()));
    }
    if key == "diagnostics:ping" {
        return one(Event::Ping);
    }
    let d: Delivery = serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(format!("Bitbucket Data Center {key} delivery: {e}")))?;
    let pr = || d.pull_request.as_ref().ok_or_else(|| missing(key, "pullRequest"));
    match key {
        "repo:refs_changed" => {
            let sender = d.actor.as_ref().and_then(User::login);
            let pushes: Vec<Event> = d.changes.iter().filter_map(|c| c.draft(sender.clone(), &d.commits)).map(Event::Push).collect();
            if pushes.is_empty() {
                return one(Event::Ignored(key.into()));
            }
            Ok(pushes)
        }
        "repo:modified" => {
            let (Some(old), Some(new)) = (&d.old, &d.new) else { return Err(missing(key, "old or new")) };
            let mut out = Vec::new();
            if !new.slug.is_empty() && !new.project.key.is_empty() && new.path() != old.path() {
                out.push(Event::Repository(RepositoryChange::Renamed { path: new.path() }));
            }
            let public = |r: &Repository| r.public || r.project.public;
            if public(new) != public(old) {
                out.push(Event::Repository(RepositoryChange::Visibility { private: !public(new) }));
            }
            if out.is_empty() {
                out.push(Event::Ignored(key.into()));
            }
            Ok(out)
        }
        "pr:opened" | "pr:from_ref_updated" | "pr:to_ref_updated" | "pr:modified" | "pr:merged" | "pr:declined" => one(Event::Change(pr()?.draft())),
        // A deleted pull request's payload still says OPEN: it's gone, so closed.
        "pr:deleted" => {
            let mut draft = pr()?.draft();
            draft.state = crate::ChangeState::Closed;
            one(Event::Change(draft))
        }
        "pr:comment:added" | "pr:comment:edited" => {
            let pr = pr()?;
            let c = d.comment.as_ref().ok_or_else(|| missing(key, "comment"))?;
            let edited = key == "pr:comment:edited";
            // The comment's own author: on an edit the actor may be someone else (an admin).
            let author = c.author.as_ref().or(d.actor.as_ref());
            one(Event::Comment(CommentDraft {
                id: c.id.to_string(),
                on: Thread::Change(pr.id),
                body: c.text.clone(),
                author: author.and_then(User::login),
                // A comment says nothing of its author's rights: the caller asks `can_push`.
                outside: true,
                url: pr.url().map(|u| format!("{u}/overview?commentId={}", c.id)),
                at: c.anchor.as_ref().and_then(|a| a.at()),
                // A reply names the comment it answers; the caller finds that one's thread.
                thread: d.comment_parent_id.or(c.parent.as_ref().map(|p| p.id)).map(|p| p.to_string()),
                edited,
                author_id: author.and_then(User::key),
            }))
        }
        "pr:reviewer:approved" | "pr:reviewer:unapproved" | "pr:reviewer:needs_work" | "pr:reviewer:changes_requested" => {
            let pr = pr()?;
            // The participant's status now decides; the key only where a payload has none.
            let participant = d.participant.as_ref();
            let verdict = participant.and_then(Participant::verdict).unwrap_or(match key {
                "pr:reviewer:approved" => Verdict::Approve,
                "pr:reviewer:unapproved" => Verdict::Comment,
                _ => Verdict::RequestChanges,
            });
            let fallback;
            let who = match participant {
                Some(p) if p.user.login().is_some() => p,
                _ => match &d.actor {
                    Some(a) => {
                        fallback = Participant { user: a.clone(), ..Default::default() };
                        &fallback
                    }
                    None => return one(Event::Ignored(key.into())),
                },
            };
            match who.review(pr.id, pr.url(), verdict) {
                Some(r) => one(Event::Review(r)),
                None => one(Event::Ignored(key.into())),
            }
        }
        other => one(Event::Ignored(other.into())),
    }
}

fn missing(key: &str, field: &str) -> ForgeError {
    ForgeError::Invalid(format!("Bitbucket Data Center {key} delivery has no {field}"))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Delivery {
    actor: Option<User>,
    changes: Vec<RefChange>,
    commits: Vec<PushedCommit>,
    pull_request: Option<PullRequest>,
    comment: Option<Comment>,
    comment_parent_id: Option<u64>,
    participant: Option<Participant>,
    old: Option<Repository>,
    new: Option<Repository>,
}
