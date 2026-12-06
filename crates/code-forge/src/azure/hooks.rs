//! Service hooks: the subscriptions roll makes, and reading what they deliver.
//!
//! Azure DevOps doesn't sign deliveries. Each subscription's web hooks consumer sends HTTP Basic
//! credentials roll chose: the username [`HOOK_USER`] and the hook's secret as the password
//! (`basicAuthPassword`, which Azure keeps hidden from anyone reading the subscription; a custom
//! header would be readable by everyone who can see the project's service hooks). [`verify`]
//! checks the `Authorization` header, so the caller must pass that header through.

use super::wire::{self, PullRequest, Repo};
use crate::draft::{sha_side, PushCommit, PushDraft};
use crate::error::ForgeError;
use crate::event::{CommentDraft, Event, Headers, RepositoryChange, ReviewDraft};
use crate::forge::{Thread, Verdict};
use crate::Result;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;

/// The username every subscription's deliveries carry.
pub const HOOK_USER: &str = "roll";

/// One subscription per event, each pinned to the resource version whose payload shape [`parse`]
/// reads (the versions Microsoft's "Service hooks events" page documents for each event).
pub(crate) const EVENTS: [(&str, &str); 7] = [
    ("git.push", "2.0"),
    ("git.pullrequest.created", "2.0"),
    ("git.pullrequest.updated", "2.0"),
    ("git.pullrequest.merged", "1.0-preview.1"),
    ("ms.vss-code.git-pullrequest-comment-event", "2.0"),
    ("git.repo.renamed", "1.0-preview.1"),
    ("git.repo.deleted", "1.0-preview.1"),
];

/// Check a delivery's `Authorization: Basic` credentials against `secret`, in constant time.
pub fn verify(headers: &Headers, _body: &[u8], secret: &str) -> Result<()> {
    let refuse = || ForgeError::Invalid("the delivery's credentials didn't match the hook's".into());
    if secret.is_empty() {
        return Err(ForgeError::Invalid("the hook has no secret".into()));
    }
    let header = headers.get("authorization").ok_or_else(refuse)?;
    let (scheme, encoded) = header.trim().split_once(' ').ok_or_else(refuse)?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return Err(refuse());
    }
    let given = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).map_err(|_| refuse())?;
    let want = format!("{HOOK_USER}:{secret}");
    if constant_time_eq(&given, want.as_bytes()) { Ok(()) } else { Err(refuse()) }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    // The length isn't secret (the caller's secret has a fixed length); the bytes are.
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// What identifies a delivery, for the caller's log and de-duplication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    /// The event's `id`: the same on every retry of it, so it's the de-duplication key.
    pub id: String,
    pub event_type: String,
    /// The subscription that sent it (one of the ids `ensure_hook` joined).
    pub subscription_id: Option<String>,
    /// The repository's GUID, where the event has one: check it's the connected repository's
    /// before acting on [`parse`]'s event, since a project administrator's "Test" button sends
    /// sample payloads with made-up repositories.
    pub repository_id: Option<String>,
}

/// Read a delivery's identity without trusting anything else in it. `None`: not a service hook
/// payload.
pub fn delivery(body: &[u8]) -> Option<Delivery> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let r = &v["resource"];
    let repository_id = [&r["repository"]["id"], &r["pullRequest"]["repository"]["id"], &r["repositoryId"]]
        .into_iter()
        .find_map(|v| v.as_str())
        .map(str::to_owned);
    Some(Delivery {
        id: v["id"].as_str()?.to_owned(),
        event_type: v["eventType"].as_str()?.to_owned(),
        subscription_id: v["subscriptionId"].as_str().map(str::to_owned),
        repository_id,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    event_type: String,
    #[serde(default)]
    resource: Value,
}

/// The repository a delivery is about: its GUID, as [`crate::RemoteRepo::id`] has it.
pub fn repository_id(_headers: &Headers, body: &[u8]) -> Option<String> {
    delivery(body).and_then(|d| d.repository_id)
}

/// The delivery's unique id, the same on every retry of it: the event's `id` (as
/// [`delivery`] gives it).
pub fn delivery_id(_headers: &Headers, body: &[u8]) -> Option<String> {
    delivery(body).map(|d| d.id)
}

/// Read a delivery [`verify`] passed, as one event: for a push that moved several refs, the
/// default branch's update (else the first). [`parse_all`] gives every one.
pub fn parse(headers: &Headers, body: &[u8]) -> Result<Event> {
    let env = envelope(body)?;
    if env.event_type == "git.push" {
        let p: PushResource = serde_json::from_value(env.resource).map_err(invalid("push"))?;
        let default = p.repository.as_ref().and_then(|r| r.default_branch.clone());
        let mut pushes = pushes(p);
        let at = pushes.iter().position(|d| Some(&d.ref_name) == default.as_ref()).unwrap_or(0);
        return Ok(if pushes.is_empty() { no_refs() } else { Event::Push(pushes.swap_remove(at)) });
    }
    one(headers, env)
}

/// The headers [`parse_all`], [`delivery_id`] and [`repository_id`] read: none (everything is in
/// the body), so a recorded delivery keeps none (never `Authorization`, the secret).
pub const PARSE_HEADERS: &[&str] = &[];

/// Every event a delivery carries: one [`Event::Push`] per ref a push moved, in Azure's order;
/// one event for anything else.
pub fn parse_all(headers: &Headers, body: &[u8]) -> Result<Vec<Event>> {
    let env = envelope(body)?;
    if env.event_type == "git.push" {
        let p: PushResource = serde_json::from_value(env.resource).map_err(invalid("push"))?;
        let all: Vec<Event> = pushes(p).into_iter().map(Event::Push).collect();
        return Ok(if all.is_empty() { vec![no_refs()] } else { all });
    }
    let pr: Option<PullRequest> = matches!(env.event_type.as_str(), "git.pullrequest.created" | "git.pullrequest.updated").then(|| serde_json::from_value(env.resource.clone()).ok()).flatten();
    let mut out = vec![one(headers, env)?];
    // Every reviewer's vote as it is now: a reason to read them.
    if let Some(pr) = pr {
        let head = pr.last_merge_source_commit.as_ref().map(|c| c.commit_id.clone()).filter(|s| !s.is_empty());
        out.extend(votes(&pr).into_iter().map(|mut d| {
            d.head = head.clone();
            Event::Review(d)
        }));
    }
    Ok(out)
}

/// Every reviewer's vote on `pr` as it is now, each named after its reviewer (one vote per
/// person), with no head (a vote names none).
pub(crate) fn votes(pr: &super::wire::PullRequest) -> Vec<ReviewDraft> {
    pr.reviewers
        .iter()
        .filter(|r| !r.is_container)
        .take(crate::MAX_PAGE)
        .filter_map(|r| {
            let who = r.unique_name.clone().filter(|n| !n.is_empty())?;
            let verdict = match r.vote {
                v if v > 0 => Verdict::Approve,
                v if v < 0 => Verdict::RequestChanges,
                _ => Verdict::Comment,
            };
            Some(ReviewDraft {
                change: pr.pull_request_id,
                id: format!("vote:{}", who.to_lowercase()),
                author: Some(who),
                author_id: None,
                verdict,
                body: String::new(),
                // Azure can't say who may push: a vote never decides in roll.
                outside: true,
                head: None,
                url: None,
            })
        })
        .collect()
}

/// Azure sends no event header: the kind is the body's `eventType`.
fn envelope(body: &[u8]) -> Result<Envelope> {
    serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(format!("not a service hook payload: {e}")))
}

fn no_refs() -> Event {
    Event::Ignored("git.push without ref updates".into())
}

fn one(_headers: &Headers, env: Envelope) -> Result<Event> {
    let res = env.resource;
    match env.event_type.as_str() {
        "git.pullrequest.created" | "git.pullrequest.updated" | "git.pullrequest.merged" => {
            let pr: PullRequest = serde_json::from_value(res).map_err(invalid("pull request"))?;
            Ok(Event::Change(hook_change(&pr)))
        }
        "ms.vss-code.git-pullrequest-comment-event" => comment(serde_json::from_value(res).map_err(invalid("comment"))?),
        "git.repo.renamed" => {
            #[derive(Deserialize)]
            struct Renamed {
                repository: Repo,
            }
            let r: Renamed = serde_json::from_value(res).map_err(invalid("rename"))?;
            match repo_path(&r.repository) {
                Some(path) => Ok(Event::Repository(RepositoryChange::Renamed { path })),
                None => Ok(Event::Ignored("git.repo.renamed without the repository's organization".into())),
            }
        }
        "git.repo.deleted" => Ok(Event::Repository(RepositoryChange::Deleted)),
        other => Ok(Event::Ignored(other.chars().take(100).collect())),
    }
}

fn invalid(what: &'static str) -> impl Fn(serde_json::Error) -> ForgeError {
    move |e| ForgeError::Invalid(format!("{what} payload: {e}"))
}

/// An HTTPS URL from a payload, without credentials.
fn https(raw: &str) -> Option<url::Url> {
    let mut u = url::Url::parse(raw).ok()?;
    if u.scheme() != "https" {
        return None;
    }
    let _ = u.set_username("");
    let _ = u.set_password(None);
    Some(u)
}

/// A payload repository's URL (`remoteUrl`, else the API `url`): where its host and organization
/// are read from.
fn repo_base(r: &Repo) -> Option<url::Url> {
    https(r.remote_url.as_deref().or(r.url.as_deref())?)
}

/// `organization/project/repository` for a payload's repository.
fn repo_path(r: &Repo) -> Option<String> {
    let org = wire::organization_of(&repo_base(r)?)?;
    Some(format!("{org}/{}/{}", r.project_name(), r.name))
}

/// Where people and git reach a payload's repository: its `remoteUrl` (the API `url` is neither).
fn repo_web(r: &Repo) -> Option<String> {
    https(r.remote_url.as_deref()?).map(|u| u.as_str().trim_end_matches('/').to_owned())
}

fn hook_change(pr: &PullRequest) -> crate::draft::ChangeDraft {
    let base = pr.repository.as_ref();
    let web = base.and_then(repo_web);
    let host = base.and_then(repo_base).and_then(|u| u.host_str().map(str::to_owned));
    let org = base.and_then(repo_base).and_then(|u| wire::organization_of(&u)).unwrap_or_default();
    let fork = |f: &Repo| {
        let f_org = repo_base(f).and_then(|u| wire::organization_of(&u)).unwrap_or_else(|| org.clone());
        let path = format!("{f_org}/{}/{}", f.project_name(), f.name);
        // Only a clone URL on the base repository's own host: the caller fetches it with the
        // connection's credentials.
        let clone = repo_base(f).filter(|u| u.host_str().map(str::to_owned) == host).and_then(|_| repo_web(f));
        (path, clone)
    };
    wire::change_draft(pr, &wire::Place { web: web.as_deref(), fork: &fork })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushResource {
    #[serde(default)]
    commits: Vec<HookCommit>,
    #[serde(default)]
    ref_updates: Vec<RefUpdate>,
    repository: Option<Repo>,
    pushed_by: Option<wire::Identity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefUpdate {
    name: String,
    #[serde(default)]
    old_object_id: String,
    #[serde(default)]
    new_object_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookCommit {
    commit_id: String,
    #[serde(default)]
    comment: String,
    author: Option<GitUser>,
}

#[derive(Deserialize)]
struct GitUser {
    name: Option<String>,
    email: Option<String>,
    date: Option<String>,
}

/// One draft per ref the push moved, in Azure's order. Azure lists the push's commits without
/// saying which ref each went to: with one ref they're all its; with several, each ref gets only
/// its new tip when listed, and the caller's fetch reads the rest.
fn pushes(p: PushResource) -> Vec<PushDraft> {
    let default = p.repository.as_ref().and_then(|r| r.default_branch.clone());
    let sender = p.pushed_by.as_ref().and_then(wire::Identity::login);
    let commits: Vec<PushCommit> = p
        .commits
        .into_iter()
        .take(crate::MAX_PAGE)
        .map(|c| PushCommit {
            id: c.commit_id,
            message: c.comment,
            author_name: c.author.as_ref().and_then(|a| a.name.clone()),
            author_email: c.author.as_ref().and_then(|a| a.email.clone()),
            timestamp: c.author.and_then(|a| a.date),
        })
        .collect();
    let several = p.ref_updates.len() > 1;
    p.ref_updates
        .into_iter()
        .take(crate::MAX_PAGE)
        .map(|u| PushDraft {
            before: sha_side(&u.old_object_id),
            after: sha_side(&u.new_object_id),
            // Azure doesn't say; the caller's fetch sees a rewrite for itself.
            forced: false,
            default_branch: default.as_deref() == Some(u.name.as_str()),
            commits: if several { commits.iter().filter(|c| c.id.eq_ignore_ascii_case(&u.new_object_id)).cloned().collect() } else { commits.clone() },
            sender: sender.clone(),
            ref_name: u.name,
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentResource {
    comment: HookComment,
    pull_request: PullRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookComment {
    id: u64,
    #[serde(default)]
    content: String,
    author: Option<wire::Identity>,
    comment_type: Option<String>,
    #[serde(default)]
    is_deleted: bool,
    #[serde(default)]
    published_date: Option<String>,
    #[serde(default)]
    last_content_updated_date: Option<String>,
    #[serde(rename = "_links", default)]
    links: Value,
}

fn comment(c: CommentResource) -> Result<Event> {
    let HookComment { id, content, author, comment_type, is_deleted, links, published_date: published, last_content_updated_date: content_updated } = c.comment;
    if is_deleted || comment_type.as_deref() == Some("system") {
        return Ok(Event::Ignored("a deleted or system pull request comment".into()));
    }
    // The thread's id is only in the links: `…/pullRequests/1/threads/5/comments/2`.
    let thread = ["self", "threads"].iter().find_map(|k| links[k]["href"].as_str().and_then(thread_of));
    let Some(thread) = thread else {
        return Ok(Event::Ignored("a pull request comment without its thread".into()));
    };
    let pr = &c.pull_request;
    let url = pr
        .repository
        .as_ref()
        .and_then(repo_web)
        .map(|w| format!("{w}/pullrequest/{}?discussionId={thread}", pr.pull_request_id));
    Ok(Event::Comment(CommentDraft {
        id: super::comment_id(thread, id),
        on: Thread::Change(pr.pull_request_id),
        body: content,
        author: author.as_ref().and_then(wire::Identity::login),
        // Azure can't say whether someone can push (permissions are ACLs on security
        // namespaces, readable only for the caller): every commenter is outside.
        outside: true,
        url,
        // The event doesn't carry the thread's file and lines: a reply in a thread roll started
        // finds it by its id.
        at: None,
        thread: Some(thread.to_string()),
        // Azure sends this event for an edit too: its content changed after it was published.
        edited: matches!((&published, &content_updated), (Some(p), Some(u)) if p != u),
        author_id: None,
    }))
}

fn thread_of(href: &str) -> Option<u64> {
    let (_, rest) = href.split_once("/threads/")?;
    rest.split(['/', '?']).next()?.parse().ok()
}
