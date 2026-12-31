//! Webhook deliveries from Gitea and Forgejo (docs/code/hosts/gitea.md, "What roll registers").
//!
//! Both sign the raw body with the hook's secret, HMAC-SHA256, and send the digest in several
//! headers at once: `X-Gitea-Signature` (bare hex; Gitea and Forgejo), `X-Forgejo-Signature`
//! (bare hex; Forgejo) and `X-Hub-Signature-256` (`sha256=<hex>`, GitHub's form; both).
//! Every one of those present must match, and at least one must be: a delivery with none, or a
//! hook with no secret (whose headers are empty), never verifies.
//!
//! The event is `X-Forgejo-Event` or `X-Gitea-Event` (the same value), the finer kind
//! `X-*-Event-Type`; each delivery's unique id is [`delivery_id`].

use super::api::{Issue, PullRequest, User, nullable};
use crate::draft::{PushCommit, PushDraft, sha_side};
use crate::error::ForgeError;
use crate::event::{CommentDraft, Event, Headers, RepositoryChange, ReviewDraft};
use crate::forge::{Thread, Verdict};
use crate::Result;
use roll_crypto::hmac::{Hmac, Mac};
use serde::Deserialize;
use roll_crypto::sha2::Sha256;

/// Signature headers and the prefix their hex digest carries.
const SIGNATURES: [(&str, &str); 3] = [("X-Forgejo-Signature", ""), ("X-Gitea-Signature", ""), ("X-Hub-Signature-256", "sha256=")];

fn bad(why: &str) -> ForgeError {
    ForgeError::Invalid(format!("webhook delivery refused: {why}"))
}

/// The digests a delivery is signed with: at least one, and each of them well-formed.
pub fn signatures(headers: &Headers) -> Result<Vec<[u8; 32]>> {
    let mut all = Vec::new();
    for (name, prefix) in SIGNATURES {
        let Some(value) = headers.get(name).map(str::trim).filter(|v| !v.is_empty()) else { continue };
        let mut digest = [0; 32];
        value.strip_prefix(prefix).and_then(|d| hex::decode_to_slice(d, &mut digest).ok()).ok_or_else(|| bad("a malformed signature"))?;
        all.push(digest);
    }
    if all.is_empty() { Err(bad("it isn't signed")) } else { Ok(all) }
}

/// Check a delivery's signature against `secret`, in constant time.
pub fn verify(headers: &Headers, body: &[u8], secret: &str) -> Result<()> {
    if secret.is_empty() {
        return Err(bad("no secret to check it with"));
    }
    let signatures = signatures(headers)?;
    // The body is hashed once, however many signatures there are.
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(body);
    if signatures.iter().all(|s| mac.clone().verify_slice(s).is_ok()) { Ok(()) } else { Err(bad("the signature doesn't match")) }
}

/// The delivery's unique id (`X-Forgejo-Delivery`, else `X-Gitea-Delivery`: the same UUID),
/// for de-duplicating. The host's retries and a redelivery from the hook's page keep it; the
/// body has no id of its own.
/// The repository a delivery is about: its numeric id, as [`crate::RemoteRepo::id`] has it.
pub fn repository_id(_headers: &Headers, body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    v["repository"]["id"].as_u64().map(|id| id.to_string())
}

pub fn delivery_id(headers: &Headers, _body: &[u8]) -> Option<String> {
    headers.get("X-Forgejo-Delivery").or_else(|| headers.get("X-Gitea-Delivery")).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// The event's name: `push`, `pull_request`, `issues`, `issue_comment`, …
pub fn event_name<'a>(headers: &Headers<'a>) -> Option<&'a str> {
    headers.get("X-Forgejo-Event").or_else(|| headers.get("X-Gitea-Event")).filter(|v| !v.is_empty())
}

/// Every event a verified delivery carries: always one here.
/// The headers [`parse_all`], [`delivery_id`] and [`repository_id`] read: all a recorded
/// delivery keeps.
pub const PARSE_HEADERS: &[&str] = &["X-Forgejo-Event", "X-Gitea-Event", "X-Forgejo-Delivery", "X-Gitea-Delivery"];

/// A review's approval or request for changes comes with the pull request's state, then its
/// verdict.
pub fn parse_all(headers: &Headers, body: &[u8]) -> Result<Vec<Event>> {
    let mut out = vec![parse(headers, body)?];
    let verdict = match event_name(headers) {
        Some("pull_request_approved") => Verdict::Approve,
        Some("pull_request_rejected") => Verdict::RequestChanges,
        _ => return Ok(out),
    };
    let p: ReviewPayload = read(body)?;
    let author_id = p.sender.as_ref().map(|u| u.id).filter(|id| *id > 0).map(|id| id.to_string());
    if let Some(who) = p.sender.map(|u| u.login).filter(|l| !l.is_empty()) {
        out.push(Event::Review(ReviewDraft {
            change: p.pull_request.number,
            // The delivery names no review: each person's latest verdict counts, the person by their
            // account's id where it's given (as a read keys them).
            id: format!("verdict:{}", author_id.as_deref().unwrap_or(&who)),
            author: Some(who),
            author_id,
            verdict,
            body: p.review.map(|r| r.content).unwrap_or_default(),
            // Deliveries don't say whether the reviewer can push; `Forge::can_push` does.
            outside: true,
            head: Some(p.pull_request.head.sha.clone()).filter(|s| !s.is_empty()),
            url: p.pull_request.html_url.clone(),
        }));
    }
    Ok(out)
}

/// Read a verified delivery.
pub fn parse(headers: &Headers, body: &[u8]) -> Result<Event> {
    let Some(event) = event_name(headers) else {
        return Err(ForgeError::Invalid("not a Gitea or Forgejo delivery: no X-Gitea-Event".into()));
    };
    match event {
        "push" => Ok(Event::Push(read::<PushPayload>(body)?.draft())),
        // Gitea sends no push when a branch or tag is deleted, only this.
        "delete" => Ok(read::<DeletePayload>(body)?.draft().map_or_else(|| Event::Ignored("delete".into()), Event::Push)),
        // Any change to a pull request (`pull_request` covers opened, edited, closed, reopened,
        // synchronized, labels, assignees, review requests) and its reviews: its state now.
        "pull_request" | "pull_request_approved" | "pull_request_rejected" | "pull_request_comment" => {
            Ok(Event::Change(read::<PullPayload>(body)?.pull_request.draft()))
        }
        "issues" => {
            let p: IssuePayload = read(body)?;
            if p.action == "deleted" {
                return Ok(Event::Ignored("issues deleted".into()));
            }
            Ok(Event::Issue(p.issue.draft()))
        }
        "issue_comment" => {
            let p: CommentPayload = read(body)?;
            if !matches!(p.action.as_str(), "created" | "edited") {
                return Ok(Event::Ignored(format!("issue_comment {}", p.action)));
            }
            let on = if p.is_pull || p.issue.is_pull() { Thread::Change(p.issue.number) } else { Thread::Issue(p.issue.number) };
            let user = p.comment.user;
            Ok(Event::Comment(CommentDraft {
                id: p.comment.id.to_string(),
                on,
                body: p.comment.body,
                author_id: user.as_ref().map(|u| u.id).filter(|id| *id > 0).map(|id| id.to_string()),
                author: user.map(|u| u.login).filter(|l| !l.is_empty()),
                // An edit names the comment's author, not its editor.
                edited: p.action == "edited",
                // Deliveries don't say whether the author can push; `Forge::can_push` does.
                outside: true,
                url: p.comment.html_url,
                // Line comments come only as a review's delivery, without their lines.
                at: None,
                thread: None,
            }))
        }
        "repository" => {
            let p: RepositoryPayload = read(body)?;
            match p.action.as_str() {
                // Gitea only; Forgejo sends nothing on a rename.
                "renamed" => Ok(Event::Repository(RepositoryChange::Renamed { path: p.repository.full_name })),
                "deleted" => Ok(Event::Repository(RepositoryChange::Deleted)),
                other => Ok(Event::Ignored(format!("repository {other}"))),
            }
        }
        other => Ok(Event::Ignored(other.to_owned())),
    }
}

fn read<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(format!("unreadable webhook payload: {e}")))
}

#[derive(Deserialize)]
struct PushPayload {
    #[serde(rename = "ref")]
    ref_name: String,
    #[serde(default, deserialize_with = "nullable")]
    before: String,
    #[serde(default, deserialize_with = "nullable")]
    after: String,
    #[serde(default, deserialize_with = "nullable")]
    commits: Vec<PushCommitPayload>,
    #[serde(default)]
    repository: Option<RepositoryLite>,
    #[serde(default)]
    pusher: Option<User>,
    #[serde(default)]
    sender: Option<User>,
}

#[derive(Deserialize)]
struct PushCommitPayload {
    id: String,
    #[serde(default, deserialize_with = "nullable")]
    message: String,
    #[serde(default)]
    author: Option<GitUser>,
    #[serde(default)]
    timestamp: Option<String>,
}

#[derive(Deserialize)]
struct GitUser {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct RepositoryLite {
    #[serde(default, deserialize_with = "nullable")]
    full_name: String,
    #[serde(default, deserialize_with = "nullable")]
    default_branch: String,
}

fn login(user: Option<User>) -> Option<String> {
    user.map(|u| u.login).filter(|l| !l.is_empty())
}

impl PushPayload {
    fn draft(self) -> PushDraft {
        let default_branch = self.repository.is_some_and(|r| !r.default_branch.is_empty() && self.ref_name == format!("refs/heads/{}", r.default_branch));
        PushDraft {
            ref_name: self.ref_name,
            before: sha_side(&self.before),
            after: sha_side(&self.after),
            // Neither host says whether a push was forced; git tells, from `before` and `after`.
            forced: false,
            default_branch,
            commits: self
                .commits
                .into_iter()
                .map(|c| PushCommit {
                    id: c.id,
                    message: c.message,
                    author_name: c.author.as_ref().and_then(|a| a.name.clone()),
                    author_email: c.author.and_then(|a| a.email),
                    timestamp: c.timestamp,
                })
                .collect(),
            sender: login(self.pusher).or_else(|| login(self.sender)),
        }
    }
}

#[derive(Deserialize)]
struct DeletePayload {
    /// The short name: `feature`, `v1.0`.
    #[serde(rename = "ref")]
    ref_name: String,
    #[serde(default, deserialize_with = "nullable")]
    ref_type: String,
    #[serde(default)]
    sender: Option<User>,
}

impl DeletePayload {
    fn draft(self) -> Option<PushDraft> {
        let prefix = match self.ref_type.as_str() {
            "branch" => "refs/heads/",
            "tag" => "refs/tags/",
            _ => return None,
        };
        Some(PushDraft {
            ref_name: format!("{prefix}{}", self.ref_name),
            // The delivery doesn't say what the ref pointed at.
            before: None,
            after: None,
            forced: false,
            default_branch: false,
            commits: Vec::new(),
            sender: login(self.sender),
        })
    }
}

#[derive(Deserialize)]
struct PullPayload {
    pull_request: PullRequest,
}

#[derive(Deserialize)]
struct IssuePayload {
    #[serde(default, deserialize_with = "nullable")]
    action: String,
    issue: Issue,
}

#[derive(Deserialize)]
struct CommentPayload {
    #[serde(default, deserialize_with = "nullable")]
    action: String,
    issue: Issue,
    comment: super::api::Comment,
    #[serde(default)]
    is_pull: bool,
}

#[derive(Deserialize)]
struct ReviewPayload {
    pull_request: PullRequest,
    #[serde(default)]
    review: Option<ReviewBody>,
    #[serde(default)]
    sender: Option<User>,
}

#[derive(Deserialize)]
struct ReviewBody {
    #[serde(default, deserialize_with = "nullable")]
    content: String,
}

#[derive(Deserialize)]
struct RepositoryPayload {
    #[serde(default, deserialize_with = "nullable")]
    action: String,
    repository: RepositoryLite,
}
