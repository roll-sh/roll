//! Reviews (docs/code/reviews.md): verdicts and inline threads from people, agents, review apps,
//! GitHub (Greptile, CodeRabbit, … on connected repos) and roll's own reviewer, all one kind of
//! record, so all of them can count toward a repo's rules. The rules ([`rules`]) come from the
//! repo's settings plus `.roll/review.yaml` and CODEOWNERS at the default branch's head, and add
//! blockers to [`Code::mergeable`].
//!
//! Who a reviewer is:
//! - a review app's token: the app (`kind: app`);
//! - a writer's token with `X-Roll-Agent: name` (or a token named `agent:name`): that agent;
//! - an owner's token: the owner (a user, or an org acting as itself);
//! - the admin token (and every caller of an open local daemon): `X-Roll-Agent`, else
//!   `X-Roll-User`, else `admin`.
//!
//! Anyone signed in who can read the repo can comment; approving or requesting changes needs
//! write access (or an app installed on the repo, or roll).

pub mod api;
pub mod apps;
pub mod codeowners;
mod comments;
pub mod lines;
pub mod pattern;
pub mod preview_note;
pub mod rules;
pub mod store;

use crate::apart::off;
use crate::change_reads::Reads;
use crate::model::{Blocker, Change, ChangeState, RepoRow};
use crate::places::{Asker, WAITS};
use crate::reads::LOOK_FREE;
use crate::service::{FileWrite, WriteFiles};
use crate::{Caller, Code, Error, Result, cs_id, new_id};
use axum::http::HeaderMap;
use code_store::{ChangesetId, FileStatus, Mode, RepoPath, Within};
use codeowners::Codeowners;
use rules::{ByPaths, FEW_STEPS, Facts, MOST_STEPS, ReviewFile, Rules, RulesPatch, Status};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub use apps::Deliveries;

/// The blocker kinds reviews add (an admin can land around these with `bypass`, audited).
pub const REVIEW_BLOCKERS: [&str; 8] =
    ["needs_approval", "needs_codeowner", "paths_unknown", "changes_requested", "unresolved_threads", "review_pending", "review_required", "review"];

const MAX_BODY: usize = 64 << 10;
/// How long a request waits for its turn to work out a large change's code owners.
const TURN_WAIT: Duration = Duration::from_secs(10);
/// Most suggestions one revision applies.
pub(crate) const MAX_SUGGESTIONS: usize = 50;
const MAX_REVIEW_COMMENTS: usize = 200;
/// Files beyond this aren't read for comment-only detection (the change just isn't auto-approved).
const MAX_COMMENT_ONLY_FILES: usize = 200;
const MAX_COMMENT_ONLY_BYTES: u64 = 1 << 20;
/// Files a thread can be put on (larger ones can't be mapped across revisions).
const MAX_THREAD_FILE: u64 = 4 << 20;
/// How far back a merge base is looked for: the branch's own commits a walk reads at most
/// (`Config::merge_base_walk`).
pub const MAX_MERGE_BASE_WALK: usize = 5000;

/// The most commits [`crate::Code::meet`] reads in all (both sides) before it says [`MergeBase::TooFar`].
pub const MAX_MEET_VISITS: usize = 200_000;

impl From<&code_store::Meeting> for MergeBase {
    fn from(m: &code_store::Meeting) -> Self {
        match (m.too_far, m.base) {
            (true, _) => MergeBase::TooFar,
            (false, Some(id)) => MergeBase::At(id),
            (false, None) => MergeBase::Unrelated,
        }
    }
}

/// Where a change's head left the default branch ([`crate::Code::merge_base_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MergeBase {
    /// The newest commit both have.
    At(ChangesetId),
    /// No common history (or no default branch yet): the branch's own commits are all it has.
    Unrelated,
    /// The walk read `Config::merge_base_walk` of the branch's own commits (ones the default
    /// branch doesn't have) before it found either: what the change changes isn't known, and
    /// nothing may act as if it were. An unrelated history longer than the walk is this too.
    TooFar,
}

impl MergeBase {
    /// The merge base's id, when there's one.
    pub fn id(self) -> Option<ChangesetId> {
        match self {
            MergeBase::At(id) => Some(id),
            MergeBase::Unrelated | MergeBase::TooFar => None,
        }
    }
}

/// The blocker of a change whose paths aren't known ([`MergeBase::TooFar`]).
pub(crate) const PATHS_UNKNOWN: &str = "roll can't tell what this change changes: it's too far from the default branch, or shares no history with it that roll can find. Merging the default branch into it fixes the first";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewerKind {
    User,
    Agent,
    App,
    /// roll's own reviewer.
    Roll,
}

impl ReviewerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReviewerKind::User => "user",
            ReviewerKind::Agent => "agent",
            ReviewerKind::App => "app",
            ReviewerKind::Roll => "roll",
        }
    }
    pub fn parse(s: &str) -> ReviewerKind {
        match s {
            "agent" => ReviewerKind::Agent,
            "app" => ReviewerKind::App,
            "roll" => ReviewerKind::Roll,
            _ => ReviewerKind::User,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewer {
    pub kind: ReviewerKind,
    pub name: String,
    /// The review app's id (`kind: app` from a roll review app).
    pub app: Option<String>,
}

impl Reviewer {
    pub fn user(name: &str) -> Reviewer {
        Reviewer { kind: ReviewerKind::User, name: name.into(), app: None }
    }
    pub fn agent(name: &str) -> Reviewer {
        Reviewer { kind: ReviewerKind::Agent, name: name.into(), app: None }
    }
    /// roll's own reviewer.
    pub fn roll() -> Reviewer {
        Reviewer { kind: ReviewerKind::Roll, name: "roll".into(), app: None }
    }

    pub fn same(&self, o: &Reviewer) -> bool {
        self.kind == o.kind && self.name.eq_ignore_ascii_case(&o.name) && self.app == o.app
    }

    /// `@alice`, `agent:fixer`, `app:greptile`, `roll`.
    pub fn display(&self) -> String {
        match self.kind {
            ReviewerKind::User => format!("@{}", self.name),
            ReviewerKind::Agent => format!("agent:{}", self.name),
            ReviewerKind::App => format!("app:{}", self.name),
            ReviewerKind::Roll => "roll".into(),
        }
    }

    /// Parse `@name`, `user:name`, `agent:name`, `app:name` or `roll`.
    pub fn parse(s: &str) -> Option<Reviewer> {
        let s = s.trim();
        let (kind, name) = if s == "roll" {
            (ReviewerKind::Roll, "roll")
        } else if let Some(n) = s.strip_prefix("agent:") {
            (ReviewerKind::Agent, n)
        } else if let Some(n) = s.strip_prefix("app:") {
            (ReviewerKind::App, n)
        } else if let Some(n) = s.strip_prefix("user:").or_else(|| s.strip_prefix('@')) {
            (ReviewerKind::User, n)
        } else {
            (ReviewerKind::User, s)
        };
        valid_name(name).then(|| Reviewer { kind, name: name.to_string(), app: None })
    }
}

/// A reviewer or agent name from a header or a request: 1-100 of `[A-Za-z0-9._@/:+-]` (and
/// `[bot]` for GitHub Apps).
fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._@/:+-[]".contains(c))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approve,
    RequestChanges,
    Comment,
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::Approve => "approve",
            Verdict::RequestChanges => "request_changes",
            Verdict::Comment => "comment",
        }
    }
    pub fn parse(s: &str) -> Option<Verdict> {
        Some(match s {
            "approve" | "approved" => Verdict::Approve,
            "request_changes" | "changes_requested" => Verdict::RequestChanges,
            "comment" | "commented" => Verdict::Comment,
            _ => return None,
        })
    }
}

/// Whether reviews from `source` decide. Bitbucket Data Center's (`bitbucket-dc`) are shown but
/// don't, until a real server confirms two things its documents don't say: that finishing a review
/// doesn't move a reviewer's `lastReviewedCommit`, and that a pull request's `reviewers` come whole
/// (docs/code/hosts/bitbucket-dc.md). Gitea's and Forgejo's decide: their list is read as two
/// whole reads that agree (`code_forge::gitea`, docs/code/hosts/gitea.md). Every rule reads
/// verdicts through [`Review::decides`], set from this one place.
pub fn decides(source: &str) -> bool {
    source != "bitbucket-dc"
}

#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub id: String,
    pub change: String,
    /// The change revision it reviewed.
    pub revision: u64,
    pub head: String,
    pub reviewer: Reviewer,
    pub verdict: Verdict,
    pub body: String,
    /// `roll` (made in roll) or `github` (ingested from a pull request).
    pub source: String,
    /// Written by someone who can't push to the repo: roll's MCP server in lockdown withholds it.
    pub outside: bool,
    /// Its verdict counts toward the change's rules. `false` for reviews shown for information
    /// only ([`decides`]).
    pub decides: bool,
    pub url: Option<String>,
    /// It reviewed an older revision than the change's current one.
    pub stale: bool,
    pub dismissed: bool,
    pub dismissed_by: Option<String>,
    pub dismiss_reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// roll's reviewer only: how the review was made and what it cost (docs/code/http-api.md).
    pub ai: Option<Value>,
    #[serde(skip)]
    pub external_id: Option<String>,
    #[serde(skip)]
    pub seq: i64,
    /// The threads it opened (only when it's just been submitted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<Vec<Thread>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Thread {
    pub id: String,
    pub change: String,
    /// The review it was opened in, if any.
    pub review: Option<String>,
    pub path: String,
    /// `new` (the change's version of the file) or `old` (the version it changes).
    pub side: String,
    /// The lines it's on now (`start_line..=line`, 1-based), in `revision`.
    pub line: u64,
    pub start_line: u64,
    pub revision: u64,
    /// Where it was opened.
    pub original_line: u64,
    pub original_start_line: u64,
    pub original_revision: u64,
    /// Its lines changed in a later revision: it no longer points anywhere.
    pub outdated: bool,
    pub resolved: bool,
    pub resolved_by: Option<String>,
    pub resolved_at: Option<i64>,
    pub source: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub comments: Vec<Comment>,
    /// The changeset its current lines are in.
    #[serde(skip)]
    pub at: String,
    #[serde(skip)]
    pub external_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Comment {
    pub id: String,
    pub thread: String,
    pub author: Reviewer,
    pub body: String,
    /// The replacement lines of a ```` ```suggestion ```` block in the body.
    pub suggestion: Option<String>,
    pub source: String,
    /// Written by someone who can't push to the repo: roll's MCP server in lockdown withholds it.
    pub outside: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip)]
    pub external_id: Option<String>,
    /// It's on the pull request's host too (posted there, or from there): changed there, not here.
    pub mirrored: bool,
    /// On roll's own finding comments: `{severity, title, confidence}` (the body keeps the text).
    pub finding: Option<serde_json::Value>,
}

/// A change's review state, on every [`Change`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReviewSummary {
    /// `approved`, `changes_requested`, `pending` or `auto_approved`.
    pub state: String,
    /// Approvals that count.
    pub approvals: u32,
    pub required: u32,
}

/// `.roll/review.yaml` and CODEOWNERS at a default-branch head.
#[derive(Clone, Debug, Default)]
pub struct ReviewConfig {
    pub at: Option<ChangesetId>,
    pub file: Option<ReviewFile>,
    pub codeowners: Codeowners,
    /// `.roll/review.yaml` or CODEOWNERS couldn't be read (object storage down): the rules aren't
    /// known, so every landing they could govern is blocked until they are (`rules_unread`).
    pub failed: bool,
}

/// What a change, or a direct landing, can't pass while its repo's review files can't be read.
fn rules_unread() -> Blocker {
    Blocker::new(UNREAD, "couldn't read the review rules (.roll/review.yaml, CODEOWNERS) at the default branch's head: try again in a moment")
}

/// A landing rule whose facts can't be read just now: nothing lands past it until they can.
pub(crate) fn unread(what: &str) -> Blocker {
    Blocker::new(UNREAD, format!("couldn't read {what} just now: try again in a moment"))
}

/// A blocker's kind when a rule can't be read ([`unread`], [`rules_unread`]).
pub(crate) const UNREAD: &str = "rules_unread";

/// A blocker's kind while roll secrets can't say whether a change adds the value of a secret. The operator alone lands over it,
/// saying so (`bypass`), and it's in the audit log.
pub(crate) const UNASKED: &str = "secret_unread";

/// Whether a blocker says that something can't be read, not that the change may not land.
pub(crate) fn is_unread(b: &Blocker) -> bool {
    b.kind == UNREAD || b.kind == UNASKED
}

/// A thread to open: on `path`, lines `start_line..=line` of `side`, or (`subject: "file"`) the
/// whole file, kept as line 0.
#[derive(Clone, Debug, Deserialize)]
pub struct ThreadInput {
    pub path: String,
    #[serde(default)]
    pub line: u64,
    pub start_line: Option<u64>,
    pub side: Option<String>,
    pub body: String,
    /// `"line"` (the default) or `"file"`: a comment on the whole file (GitHub's file comment).
    #[serde(default)]
    pub subject: Option<String>,
}

impl ThreadInput {
    /// On the whole file rather than lines.
    pub fn on_file(&self) -> Result<bool> {
        match self.subject.as_deref() {
            None | Some("line") => Ok(false),
            Some("file") => Ok(true),
            Some(s) => Err(Error::Invalid(format!("subject is line or file, not {s}"))),
        }
    }
}

/// Where a review, thread or comment comes from: `roll` (made in roll, through the API or by
/// roll's reviewer) or an outside source (`github`) with its id there.
pub struct Origin<'a> {
    pub source: &'a str,
    pub external_id: Option<&'a str>,
    /// Its author can't push to the repo (GitHub's `author_association`, or a roll caller without
    /// write access): stored on what it writes, for MCP's lockdown.
    pub outside: bool,
    /// Check the path and lines against the change's files (GitHub's lines may be from a
    /// commit roll doesn't consider the head).
    pub validate: bool,
}

/// Whether a comment's side is the version the change began from.
fn is_old(side: &str) -> bool {
    matches!(side, "old" | "left" | "LEFT")
}

impl Origin<'_> {
    pub const ROLL: Origin<'static> = Origin { source: "roll", external_id: None, outside: false, validate: true };
}

fn header<'a>(h: &'a HeaderMap, k: &str) -> Option<&'a str> {
    h.get(k).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty())
}

fn body_text(v: Option<&Value>, what: &str) -> Result<String> {
    match v {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) if s.len() <= MAX_BODY => Ok(s.clone()),
        Some(Value::String(_)) => Err(Error::Invalid(format!("{what} is longer than {} KiB", MAX_BODY >> 10))),
        Some(_) => Err(Error::Invalid(format!("{what} must be a string"))),
    }
}

impl Code {
    // ── identity and access ──

    /// Who a request reviews as (see the module doc).
    pub fn reviewer(&self, caller: &Caller, headers: &HeaderMap) -> Result<Reviewer> {
        let agent = header(headers, "x-roll-agent");
        if let Some(a) = agent
            && !valid_name(a)
        {
            return Err(Error::Invalid("X-Roll-Agent: 1-100 of [A-Za-z0-9._@/:+-]".into()));
        }
        Ok(match caller {
            Caller::Anonymous => return Err(Error::Unauthorized),
            Caller::App { id, name, .. } => Reviewer { kind: ReviewerKind::App, name: name.clone(), app: Some(id.clone()) },
            // A token bound to an agent reviews as that agent and nobody else.
            Caller::Owner { .. } if caller.agent().is_some() => {
                let bound = caller.agent().unwrap_or_default();
                if !valid_name(bound) {
                    return Err(Error::Forbidden(format!("token agent name {bound:?} isn't valid; rename the token")));
                }
                if let Some(a) = agent
                    && a != bound
                {
                    return Err(Error::Forbidden(format!("this token is bound to agent {bound}; it can't act as {a}")));
                }
                Reviewer::agent(bound)
            }
            Caller::Owner { name, .. } => match agent {
                Some(a) => Reviewer::agent(a),
                None => Reviewer::user(name),
            },
            Caller::Admin => match (agent, header(headers, "x-roll-user")) {
                (Some(a), _) => Reviewer::agent(a),
                (None, Some(u)) if valid_name(u) => Reviewer::user(u),
                (None, Some(_)) => return Err(Error::Invalid("X-Roll-User: 1-100 of [A-Za-z0-9._@/:+-]".into())),
                (None, None) => Reviewer::user("admin"),
            },
        })
    }

    /// Can `caller` approve or request changes on `r`'s changes?
    pub fn may_decide(caller: &Caller, r: &RepoRow) -> bool {
        match caller {
            // Only on repos it's installed on: every app can read public repos, but an app of
            // another owner approving (or blocking) them must not count.
            Caller::App { owner_id, repos, .. } => *owner_id == r.owner_id && (repos.is_empty() || repos.contains(&r.id)),
            _ => Self::permission_on(caller, r) >= Some(crate::RepoPermission::Write),
        }
    }

    /// Can `caller` comment on `r`'s changes (anyone signed in who can read it)?
    pub fn check_comment(&self, caller: &Caller, r: &RepoRow) -> Result<()> {
        match caller {
            Caller::Anonymous => Err(Error::Unauthorized),
            _ if Self::can_read(caller, r) => Ok(()),
            _ => Err(Error::NotFound(format!("repository {}", r.full_name()))),
        }
    }

    // ── settings ──

    /// `.roll/review.yaml` and CODEOWNERS at the default branch's head (cached per head).
    pub async fn review_config(&self, r: &RepoRow) -> Arc<ReviewConfig> {
        let head = self.head(r).ok().flatten();
        if let Some(c) = self.review_configs.lock().get(&r.id)
            && c.at == head
            && !c.failed
        {
            return c.clone();
        }
        let mut cfg = ReviewConfig { at: head, ..Default::default() };
        // A file that couldn't be read (object storage down) isn't remembered as absent for the head.
        let mut failed = false;
        if let Some(h) = head {
            match self.store.read_file_within(&r.id, &h, rules::FILE, rules::MAX_BYTES as u64).await {
                Ok(Within::None) => {}
                Ok(Within::Longer(_)) => cfg.file = Some(rules::too_long()),
                Ok(Within::File(f)) if f.mode != Mode::Regular => {
                    cfg.file = Some(ReviewFile { path: rules::FILE.into(), errors: vec![format!("{} must be a regular file", rules::FILE)], ..Default::default() })
                }
                Ok(Within::File(f)) => cfg.file = Some(rules::parse_file(&String::from_utf8_lossy(&f.data))),
                Err(e) => {
                    failed = true;
                    cfg.file = Some(ReviewFile { path: rules::FILE.into(), errors: vec![format!("{}: {e}", rules::FILE)], ..Default::default() })
                }
            }
            for path in codeowners::PATHS {
                match self.store.read_file_within(&r.id, &h, path, codeowners::MAX_BYTES as u64).await {
                    Ok(Within::File(f)) if f.mode == Mode::Regular => {
                        cfg.codeowners = Codeowners::parse(path, &String::from_utf8_lossy(&f.data));
                        break;
                    }
                    Ok(Within::Longer(_)) => {
                        cfg.codeowners = Codeowners::too_long(path);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        failed = true;
                        cfg.codeowners.errors.push(format!("{path}: {e}"));
                        break;
                    }
                }
            }
        }
        // A failed read is remembered too (cached readers then block on it), and read again next time.
        cfg.failed = failed;
        let cfg = Arc::new(cfg);
        self.review_configs.lock().insert(r.id.clone(), cfg.clone());
        cfg
    }

    /// The config last read for a repo.
    pub fn review_config_cached(&self, repo_id: &str) -> Arc<ReviewConfig> {
        self.review_configs.lock().get(repo_id).cloned().unwrap_or_default()
    }

    /// The repo's stored review settings.
    pub fn repo_review_rules(&self, repo_id: &str) -> Result<Rules> {
        Ok(match self.db.review_rules(repo_id)? {
            Some(s) => serde_json::from_str(&s).unwrap_or_default(),
            None => Rules::default(),
        })
    }

    /// The rules that apply: the repo's settings, tightened by `.roll/review.yaml`.
    pub fn effective_rules(&self, repo_id: &str, cfg: &ReviewConfig) -> Result<Rules> {
        self.rules_seen(repo_id, cfg, &Reads::Each)
    }

    fn rules_seen(&self, repo_id: &str, cfg: &ReviewConfig, reads: &Reads) -> Result<Rules> {
        let base = reads.rules(self, repo_id)?;
        Ok(match cfg.file.as_ref().and_then(|f| f.rules.as_ref()) {
            Some(p) => p.tighten(&base),
            None => base,
        })
    }

    pub async fn review_settings_view(&self, r: &RepoRow) -> Result<Value> {
        let cfg = self.review_config(r).await;
        let effective = self.effective_rules(&r.id, &cfg)?;
        Ok(json!({
            "settings": self.repo_review_rules(&r.id)?,
            "file": cfg.file.as_ref().map(|f| json!({ "path": f.path, "rules": f.rules, "reviewer": f.reviewer, "errors": f.errors })),
            "codeowners": { "path": cfg.codeowners.path, "rules": cfg.codeowners.rules, "errors": cfg.codeowners.errors },
            "effective": effective,
            "at": cfg.at.as_ref().map(cs_id),
        }))
    }

    pub async fn patch_review_settings(&self, r: &RepoRow, caller: &Caller, patch: &Value) -> Result<Value> {
        self.check_manage(caller, r)?;
        let p: RulesPatch = serde_json::from_value(patch.clone()).map_err(|e| Error::Invalid(e.to_string()))?;
        p.validate().map_err(Error::Invalid)?;
        let mut rules = self.repo_review_rules(&r.id)?;
        p.apply(&mut rules);
        self.db.set_review_rules(&r.id, &serde_json::to_string(&rules).map_err(|e| Error::Internal(e.into()))?)?;
        self.db.audit(&r.id, &caller.identity().unwrap_or_default(), "review_settings", &serde_json::to_value(&p).unwrap_or_default())?;
        self.review_settings_view(r).await
    }

    // ── facts about a change's diff ──

    /// Where `head` left the default branch: the newest commit both have (their best common
    /// ancestor, as `git merge-base` and GitHub's three-dot compare take it). A branch that merged
    /// the default branch left it at what it merged, not where it was first cut: a first-parent
    /// walk went back to the cut, and counted everything the default branch did since as the
    /// branch's (its changed paths, its review, and roll secrets' push check). It walks at most
    /// `Config::merge_base_walk` of the branch's own commits ([`MergeBase::TooFar`] past that).
    pub fn merge_base_of(&self, r: &RepoRow, head: &ChangesetId) -> Result<MergeBase> {
        self.merge_base_seen(r, head, &Reads::Each)
    }

    fn merge_base_seen(&self, r: &RepoRow, head: &ChangesetId, reads: &Reads) -> Result<MergeBase> {
        let Some(main) = reads.main(self, r)? else { return Ok(MergeBase::Unrelated) };
        self.merge_base_with(r, &main, head)
    }

    /// Where `head` left `main` (any revision; [`Code::merge_base_of`] takes the default branch's
    /// head), walking at most `Config::merge_base_walk` of `head`'s own commits.
    pub fn merge_base_with(&self, r: &RepoRow, main: &ChangesetId, head: &ChangesetId) -> Result<MergeBase> {
        // Head on main's first-parent line (a change that landed): the skip pointers say so in
        // O(log n), where the walk would read all of main since. A change on top of main is walked
        // (its own changesets only, merges' too, counted against the limit as when main moves on).
        if self.store.is_fp_ancestor(&r.id, head, main)? {
            return Ok(MergeBase::At(*head));
        }
        let key = (r.id.clone(), *main, *head);
        if let Some(mb) = self.merge_bases.get(&key) {
            return Ok(mb);
        }
        let mb = MergeBase::from(&self.meet(r, main, head)?);
        self.merge_bases.put(key, mb);
        Ok(mb)
    }

    /// The walk behind [`Code::merge_base_with`]: both histories at once, in generation order
    /// ([`code_store::Store::meet`]), reading each commit once. `head`'s own commits count
    /// towards `Config::merge_base_walk`, and everything it reads towards [`MAX_MEET_VISITS`].
    pub fn meet(&self, r: &RepoRow, main: &ChangesetId, head: &ChangesetId) -> Result<code_store::Meeting> {
        Ok(self.store.meet(&r.id, main, head, self.config.merge_base_walk, MAX_MEET_VISITS)?)
    }

    /// [`merge_base_of`](Self::merge_base_of)'s id, for callers that only need one: `None` with no
    /// common history or past the walk.
    pub fn merge_base(&self, r: &RepoRow, head: &ChangesetId) -> Result<Option<ChangesetId>> {
        Ok(self.merge_base_of(r, head)?.id())
    }

    /// Before somebody asks for a change's older version: where it left the default branch, found here with a place if that's a long way
    /// ([`Error::Busy`] without one), so that [`Self::merge_base`] has it.
    pub(crate) async fn ready_to_compare(&self, asker: &Asker, r: &RepoRow, c: &Change) -> Result<()> {
        let (Some(main), Some(head)) = (self.head(r)?, self.store.resolve(&r.id, &c.head)?) else { return Ok(()) };
        let key = (r.id.clone(), main, head);
        if self.merge_bases.get(&key).is_some() || self.store.is_fp_ancestor(&r.id, &head, &main)? {
            return Ok(());
        }
        let me = self.me.upgrade().ok_or_else(|| Error::Internal(anyhow::anyhow!("the server is stopping")))?;
        let code = me.clone();
        let near = off(move || {
            let found = code.store.meet(&key.0, &main, &head, code.config.merge_base_walk.min(LOOK_FREE), LOOK_FREE)?;
            if !found.too_far {
                code.merge_bases.put(key, MergeBase::from(&found));
            }
            Ok(!found.too_far)
        })
        .await?;
        if !near {
            let place = self.looks.take(asker, WAITS).await?;
            let repo = r.clone();
            off(move || me.merge_base_with(&repo, &main, &head).map(|_| drop(place))).await?;
        }
        Ok(())
    }

    /// The paths `head` changes relative to its merge base: on a branch with no common history,
    /// everything its first-parent line adds back to its root (each commit's files relative to its
    /// first parent, merges' included). `None` when that isn't known: [`MergeBase::TooFar`], or
    /// an unrelated line longer than the walk or of more files than a comparison may have (a
    /// partial list would hide what the rest changed).
    pub(crate) fn changed_paths(&self, r: &RepoRow, mb: MergeBase, head: &ChangesetId) -> Result<Option<Vec<code_store::FileDiff>>> {
        Ok(match mb {
            MergeBase::At(mb) => Some(self.store.compare(&r.id, &mb, head)?),
            MergeBase::TooFar => None,
            MergeBase::Unrelated => {
                let (mut seen, mut held) = (BTreeMap::new(), 0);
                let mut cur = Some(*head);
                for _ in 0..self.config.merge_base_walk {
                    let Some(id) = cur else { break };
                    for d in self.store.diff(&r.id, &id)? {
                        if let std::collections::btree_map::Entry::Vacant(e) = seen.entry(d.path.as_str().to_string()) {
                            held += code_store::change_bytes(&d.path);
                            e.insert(d);
                        }
                    }
                    if held > code_store::MAX_CHANGES_BYTES {
                        return Ok(None);
                    }
                    cur = self.store.meta(&r.id, &id)?.and_then(|m| m.cs.parents.first().copied());
                }
                if cur.is_some() {
                    return Ok(None);
                }
                Some(seen.into_values().collect())
            }
        })
    }

    /// The paths and (`full`) whether the edit is comment-only, cached per merge base and head.
    pub(crate) async fn review_facts(&self, r: &RepoRow, head: &ChangesetId) -> Result<Arc<Facts>> {
        self.review_facts_seen(r, head, &Reads::Each).await
    }

    async fn review_facts_seen(&self, r: &RepoRow, head: &ChangesetId, reads: &Reads) -> Result<Arc<Facts>> {
        let mb = self.merge_base_seen(r, head, reads)?;
        let key = (r.id.clone(), mb, *head);
        if let Some(f) = self.review_facts.get(&key)
            && f.comment_only.is_some()
        {
            return Ok(f);
        }
        let Some(diffs) = self.changed_paths(r, mb, head)? else {
            let facts = Arc::new(Facts::unknown());
            self.review_facts.put(key, facts.clone());
            return Ok(facts);
        };
        let mut comment_only = !diffs.is_empty() && diffs.len() <= MAX_COMMENT_ONLY_FILES;
        for d in &diffs {
            if !comment_only {
                break;
            }
            let (FileStatus::Modified, Some(o), Some(n)) = (d.status, d.old_oid, d.new_oid) else {
                comment_only = false;
                break;
            };
            if d.old_mode != d.new_mode {
                comment_only = false;
                break;
            }
            let size = |oid| self.store.blob_size(&r.id, &oid).ok().flatten().unwrap_or(u64::MAX);
            if size(o) > MAX_COMMENT_ONLY_BYTES || size(n) > MAX_COMMENT_ONLY_BYTES {
                comment_only = false;
                break;
            }
            let (Some(old), Some(new)) = (self.store.get_blob(&r.id, &o).await?, self.store.get_blob(&r.id, &n).await?) else {
                comment_only = false;
                break;
            };
            comment_only = comments::comment_only(d.path.as_str(), &old, &new);
        }
        let facts = Arc::new(Facts { paths: diffs.iter().map(|d| d.path.as_str().to_string()).collect(), comment_only: Some(comment_only), ..Default::default() });
        self.review_facts.put(key, facts.clone());
        Ok(facts)
    }

    /// [`review_facts`](Self::review_facts) without reading files: the cached facts, or just
    /// the paths (comment-only unknown).
    fn review_facts_sync(&self, r: &RepoRow, head: &ChangesetId, reads: &Reads) -> Result<Arc<Facts>> {
        let mb = self.merge_base_seen(r, head, reads)?;
        if let Some(f) = self.review_facts.get(&(r.id.clone(), mb, *head)) {
            return Ok(f);
        }
        Ok(Arc::new(match self.changed_paths(r, mb, head)? {
            Some(diffs) => Facts { paths: diffs.iter().map(|d| d.path.as_str().to_string()).collect(), comment_only: None, ..Default::default() },
            None => Facts::unknown(),
        }))
    }

    /// The paths `head` changes since it left the default branch, as reviews read them (roll
    /// previews' path filters); `None` when they aren't known ([`MergeBase::TooFar`]).
    pub fn change_paths(&self, r: &RepoRow, head: &ChangesetId) -> Result<Option<Vec<String>>> {
        let f = self.review_facts_sync(r, head, &Reads::Each)?;
        Ok((!f.unknown).then(|| f.paths.clone()))
    }

    // ── status ──

    /// Work out what a change's paths decide and keep it with them, for
    /// [`evaluate`](Self::evaluate): away from the request's thread when it's much, one at a time.
    /// `false` when its turn didn't come within `wait` (`None`: however long that takes).
    async fn sort_paths(&self, cfg: &Arc<ReviewConfig>, rules: &Rules, facts: &Arc<Facts>, wait: Option<Duration>) -> bool {
        static TURN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        if cfg.failed || facts.kept(cfg, rules).is_some() {
            return true;
        }
        let by = ByPaths::new(rules, &cfg.codeowners, &facts.paths, FEW_STEPS);
        if by.done {
            facts.keep(cfg, rules, by);
            return true;
        }
        // Without a turn the change waits, saying so, and the next look tries again.
        let turn = match wait {
            Some(wait) => tokio::time::timeout(wait, TURN.acquire()).await.ok(),
            None => Some(TURN.acquire().await),
        };
        let Some(Ok(turn)) = turn else { return false };
        if facts.kept(cfg, rules).is_some() {
            return true;
        }
        let (cfg, rules, facts) = (cfg.clone(), rules.clone(), facts.clone());
        let work = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let by = ByPaths::new(&rules, &cfg.codeowners, &facts.paths, MOST_STEPS);
            facts.keep(&cfg, &rules, by);
        });
        if let Err(e) = work.await {
            tracing::warn!(error = %e, "working out a change's code owners");
        }
        true
    }

    /// [`rules::evaluate_with`] with what [`sort_paths`](Self::sort_paths) kept, or as much as a
    /// few steps tell.
    fn evaluate(cfg: &ReviewConfig, i: &rules::Input) -> Status {
        let by = i.facts.kept(cfg, i.rules).unwrap_or_else(|| Arc::new(ByPaths::new(i.rules, i.codeowners, &i.facts.paths, FEW_STEPS)));
        rules::evaluate_with(i, &by)
    }

    fn status_with(&self, r: &RepoRow, c: &Change, cfg: &ReviewConfig, facts: &Facts, reads: &Reads) -> Result<Status> {
        let rules = self.rules_seen(&r.id, cfg, reads)?;
        let reviews: Vec<rules::Rec> = reads
            .reviews(self, c)?
            .into_iter()
            .filter(|v| v.decides)
            .map(|v| rules::Rec {
                id: v.id,
                reviewer: v.reviewer,
                verdict: v.verdict,
                revision: v.revision,
                created_at: v.created_at,
                seq: v.seq,
                dismissed: v.dismissed,
            })
            .collect();
        let unresolved = reads.unresolved(self, c)?;
        let pending = reads.pending(self, c)?;
        let input = rules::Input {
            rules: &rules,
            codeowners: &cfg.codeowners,
            facts,
            author: &c.author,
            revision: c.revision,
            reviews: &reviews,
            unresolved_threads: unresolved,
            pending: &pending,
        };
        let mut s = Self::evaluate(cfg, &input);
        if cfg.failed {
            s.blockers.push(rules_unread());
        }
        Ok(s)
    }

    /// Do the rules need to know which paths a change touches?
    fn rules_need_facts(rules: &Rules, cfg: &ReviewConfig) -> bool {
        (rules.require_codeowners && !cfg.codeowners.rules.is_empty()) || !rules.auto_approve.is_empty()
    }

    /// A change's review status from what's cached (for every [`Change`] view).
    pub(crate) fn review_status_cached(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Result<Status> {
        let cfg = self.review_config_cached(&r.id);
        let rules = self.rules_seen(&r.id, &cfg, reads)?;
        let facts = match reads.head(self, r, c)? {
            Some(h) if Self::rules_need_facts(&rules, &cfg) => self.review_facts_sync(r, &h, reads)?,
            _ => Arc::new(Facts::default()),
        };
        self.status_with(r, c, &cfg, &facts, reads)
    }

    /// A change's review status, reading what it needs (`GET …/review-status`, and before a
    /// change is queued or landed).
    pub async fn review_status(&self, r: &RepoRow, c: &Change) -> Result<Status> {
        let cfg = self.review_config(r).await;
        let facts = match self.store.resolve(&r.id, &c.head)? {
            Some(h) => self.review_facts(r, &h).await?,
            None => Arc::new(Facts::default()),
        };
        self.sort_paths(&cfg, &self.effective_rules(&r.id, &cfg)?, &facts, Some(TURN_WAIT)).await;
        self.status_with(r, c, &cfg, &facts, &Reads::Each)
    }

    /// Make sure what [`review_status_cached`](Self::review_status_cached) reads is current.
    pub async fn prepare_review(&self, r: &RepoRow, c: &Change) {
        self.prepare_reviews(r, std::slice::from_ref(c), &Reads::Each).await;
    }

    /// [`prepare_review`](Self::prepare_review) for work nobody waits for (the queue, auto-land): it
    /// waits for its turn however long that takes, since what it finds then is final.
    pub(crate) async fn prepare_review_fully(&self, r: &RepoRow, c: &Change) {
        self.prepare_within(r, std::slice::from_ref(c), &Reads::Each, None).await;
    }

    pub(crate) async fn prepare_reviews(&self, r: &RepoRow, changes: &[Change], reads: &Reads) {
        self.prepare_within(r, changes, reads, Some(TURN_WAIT)).await;
    }

    async fn prepare_within(&self, r: &RepoRow, changes: &[Change], reads: &Reads, mut wait: Option<Duration>) {
        let cfg = self.review_config(r).await;
        let Ok(rules) = self.rules_seen(&r.id, &cfg, reads) else { return };
        if !Self::rules_need_facts(&rules, &cfg) {
            return;
        }
        for c in changes {
            let Ok(Some(h)) = reads.head(self, r, c) else { continue };
            match self.review_facts_seen(r, &h, reads).await {
                // Where one's turn didn't come, a list doesn't wait for each of the others'.
                Ok(facts) => {
                    if !self.sort_paths(&cfg, &rules, &facts, wait).await {
                        wait = Some(Duration::ZERO);
                    }
                }
                Err(e) => tracing::debug!(change = %c.id, error = %e, "reading a change's review facts"),
            }
        }
    }

    /// The review blockers of a change ([`crate::Code::blockers`] adds them).
    pub(crate) fn review_blockers(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Vec<Blocker> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Vec::new();
        }
        match self.review_status_cached(r, c, reads) {
            Ok(s) => s.blockers,
            Err(e) => {
                tracing::warn!(change = %c.id, error = %e, "reading a change's reviews");
                vec![unread("its reviews")]
            }
        }
    }

    pub(crate) fn review_summary(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Option<ReviewSummary> {
        let s = self.review_status_cached(r, c, reads).ok()?;
        Some(ReviewSummary { state: s.state.into(), approvals: s.approvals.iter().filter(|a| a.counted).count() as u32, required: s.required })
    }

    pub async fn review_status_view(&self, r: &RepoRow, c: &Change) -> Result<Value> {
        let s = self.review_status(r, c).await?;
        let cfg = self.review_config_cached(&r.id);
        let mut v = serde_json::to_value(&s).map_err(|e| Error::Internal(e.into()))?;
        v["rules"] = serde_json::to_value(self.effective_rules(&r.id, &cfg)?).unwrap_or_default();
        for list in ["pending", "changes_requested"] {
            v[list].as_array_mut().into_iter().flatten().for_each(|who| self.name_bot(&r.owner_id, who));
        }
        v["approvals"].as_array_mut().into_iter().flatten().for_each(|a| self.name_bot(&r.owner_id, &mut a["reviewer"]));
        Ok(v)
    }

    /// An agent reviewer (`Reviewer` as JSON) that's one of the repo owner's bots, named by its
    /// bot: `bot: {id, handle}`.
    fn name_bot(&self, repo_owner: &str, who: &mut Value) {
        if who["kind"] == "agent"
            && let Some(b) = who["name"].as_str().and_then(|h| crate::bots::bot_by_handle(self.db.sql(), repo_owner, h).ok().flatten())
        {
            who["bot"] = json!({ "id": b.id, "handle": b.handle });
        }
    }

    /// Whether anything requires a review on `r` (so a direct land on its default branch becomes a
    /// change instead), before there's a changeset to ask [`direct_land_blockers`] about.
    pub(crate) async fn direct_lands_need_review(&self, r: &RepoRow) -> Result<bool> {
        let cfg = self.review_config(r).await;
        let rules = self.effective_rules(&r.id, &cfg)?;
        let owners_needed = rules.require_codeowners && !cfg.codeowners.rules.is_empty();
        Ok(cfg.failed || !self.settings(r).await.ci.strict.is_empty() || rules.required_approvals > 0 || owners_needed || self.apps_for_repo(r)?.iter().any(|a| a.required && a.active))
    }

    /// Landing straight on `r`'s default branch (not through a change): the review blockers it
    /// would have as a change nobody reviewed yet. Empty when nothing requires a review.
    pub(crate) async fn direct_land_blockers(&self, r: &RepoRow, cs: &ChangesetId) -> Result<Vec<Blocker>> {
        let cfg = self.review_config(r).await;
        if cfg.failed {
            return Ok(vec![rules_unread()]);
        }
        let strict = self.strict_direct_blocker(r, cs, &*self.settings(r).await);
        let rules = self.effective_rules(&r.id, &cfg)?;
        let required_apps: Vec<Reviewer> =
            self.apps_for_repo(r)?.into_iter().filter(|a| a.required && a.active).map(|a| apps::app_reviewer(&a)).collect();
        let owners_needed = rules.require_codeowners && !cfg.codeowners.rules.is_empty();
        if rules.required_approvals == 0 && !owners_needed && required_apps.is_empty() {
            return Ok(strict.into_iter().collect());
        }
        let facts = self.review_facts(r, cs).await?;
        let author = self.store.info(&r.id, cs)?.map(|i| i.author.name()).unwrap_or_default();
        self.sort_paths(&cfg, &rules, &facts, Some(TURN_WAIT)).await;
        let input = rules::Input {
            rules: &rules,
            codeowners: &cfg.codeowners,
            facts: &facts,
            author: &author,
            revision: 1,
            reviews: &[],
            unresolved_threads: 0,
            pending: &required_apps,
        };
        let s = Self::evaluate(&cfg, &input);
        Ok(s.blockers.into_iter().chain(strict).collect())
    }

    /// A direct land that needs review instead becomes a change: open (or find) it and say so.
    pub(crate) async fn needs_review_change(&self, r: &RepoRow, caller: &Caller, cs: &ChangesetId, mut blockers: Vec<Blocker>) -> Result<(Change, Vec<Blocker>)> {
        let head = cs_id(cs);
        let c = match self.db.change_by_head(&r.id, &head)? {
            Some(c) => self.change_view(c)?,
            None => {
                let info = self.store.info(&r.id, cs)?.ok_or_else(|| Error::NotFound(format!("changeset {head}")))?;
                let input = json!({
                    "title": info.summary,
                    "body": info.message.split_once('\n').map(|(_, b)| b.trim()).unwrap_or(""),
                    "changeset": head,
                });
                self.create_change(r, caller, &input, None).await?
            }
        };
        let first = if blockers.iter().all(|b| b.kind == crate::ci::strict::STRICT) {
            Blocker::new(crate::ci::strict::STRICT, format!("opened as change #{}: it can land once its checks pass", c.number))
        } else {
            Blocker::new("review_required", format!("{} needs review: opened as change #{}; it can land once approved", r.default_branch, c.number))
        };
        blockers.insert(0, first);
        Ok((c, blockers))
    }

    /// An admin landing around review rules. Recorded in the audit log.
    pub(crate) fn audit_review_bypass(&self, r: &RepoRow, caller: &Caller, change: Option<&str>, cs: &ChangesetId) -> Result<()> {
        if *caller != Caller::Admin {
            return Err(Error::Forbidden("landing without the reviews this repo requires needs the admin token".into()));
        }
        self.db.audit(&r.id, "admin", "review_bypass", &json!({ "change": change, "changeset": cs_id(cs) }))?;
        tracing::warn!(repo = %r.full_name(), changeset = %cs_id(cs), "landed without required reviews");
        Ok(())
    }

    // ── reviews ──

    pub fn reviews_view(&self, c: &Change) -> Result<Vec<Review>> {
        Ok(self.db.reviews(&c.id)?.into_iter().map(|mut v| {
            v.stale = v.revision < c.revision;
            v
        }).collect())
    }

    /// Submit a review: a verdict, a body and inline comments (each opens a thread).
    pub async fn submit_review(&self, r: &RepoRow, c: &Change, reviewer: &Reviewer, input: &Value, origin: &Origin<'_>) -> Result<Review> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
        }
        let verdict = match input.get("verdict").and_then(Value::as_str) {
            Some(v) => Verdict::parse(v).ok_or_else(|| Error::Invalid("verdict is approve, request_changes or comment".into()))?,
            None => return Err(Error::Invalid("verdict is required: approve, request_changes or comment".into())),
        };
        let body = body_text(input.get("body"), "body")?;
        let comments: Vec<ThreadInput> = match input.get("comments") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| Error::Invalid(format!("comments: {e}")))?,
        };
        if comments.len() > MAX_REVIEW_COMMENTS {
            return Err(Error::Invalid(format!("at most {MAX_REVIEW_COMMENTS} comments per review")));
        }
        if verdict != Verdict::Approve && body.trim().is_empty() && comments.is_empty() {
            return Err(Error::Invalid(format!("a {} review needs a body or comments", verdict.as_str())));
        }
        // Check every comment before writing anything.
        let mut placed = Vec::with_capacity(comments.len());
        for (i, t) in comments.iter().enumerate() {
            placed.push(self.place_thread(r, c, t, origin.validate).await.map_err(|e| match e {
                Error::Invalid(m) => Error::InvalidComment(m, i),
                e => e,
            })?);
        }
        let id = new_id("rv");
        // A review given on roll tells whoever opened the change (a host's told its people there).
        let by = match reviewer.kind {
            _ if origin.source != "roll" => None,
            ReviewerKind::User => self.db.owner(&reviewer.name)?.map(|o| o.id),
            ReviewerKind::Agent => crate::bots::bot_by_handle(self.db.sql(), &r.owner_id, &reviewer.name)?.map(|b| b.id),
            ReviewerKind::Roll => Some("roll".to_string()),
            ReviewerKind::App => None,
        };
        let mut promised = self.db.insert_review(&store::NewReview {
            id: &id,
            change_id: &c.id,
            repo_id: &r.id,
            revision: c.revision,
            head: &c.head,
            reviewer,
            verdict,
            body: &body,
            source: origin.source,
            external_id: origin.external_id,
            url: input.get("url").and_then(Value::as_str),
            outside: origin.outside,
            tells_opener: by.as_deref(),
        })?;
        let mut threads = Vec::new();
        for (t, p) in comments.iter().zip(placed) {
            threads.push(self.insert_thread(r, c, reviewer, t, p, Some(&id), &Origin { source: origin.source, external_id: None, outside: origin.outside, validate: false })?);
        }
        self.db.finish_review_requests(&c.id, reviewer, Some(&c.head))?;
        // Who its summary mentions is told, as a comment's are (a host's synced review, never).
        if origin.source == "roll" {
            let mentioned = crate::inbox::mentioned(self, r, &body)?;
            if !mentioned.is_empty() {
                self.db.write(|db| crate::inbox::review_mentions(db, &c.id, &r.id, reviewer, None, &mentioned))?;
            }
        }
        let mut review = self.db.review(&id)?.ok_or_else(|| Error::NotFound(format!("review {id}")))?;
        self.emit_kept(&mut promised, &r.id, "review", serde_json::to_value(&review).unwrap_or_default());
        for t in &threads {
            self.emit(&r.id, "thread", serde_json::to_value(t).unwrap_or_default());
            if let Some(cm) = t.comments.first() {
                self.deliver_comment(r, c, t, cm);
            }
        }
        // A preview's note or a reply to one: its backend tells whoever it concerns.
        let backend = self.previews.read().clone();
        if let Some(b) = backend {
            b.reviewed(c, &review).await;
        }
        self.emit_change(&self.change_or_404(&c.id)?);
        review.threads = Some(threads);
        Ok(review)
    }

    pub fn dismiss_review(&self, r: &RepoRow, c: &Change, review_id: &str, by: &str, reason: &str) -> Result<Review> {
        let v = self.db.review(review_id)?.filter(|v| v.change == c.id).ok_or_else(|| Error::NotFound(format!("review {review_id}")))?;
        if v.verdict == Verdict::Comment {
            return Err(Error::Invalid("only approvals and change requests can be dismissed".into()));
        }
        if !self.db.dismiss_review(&v.id, by, reason.trim())? {
            return Err(Error::Conflict(format!("review {} is already dismissed", v.id)));
        }
        self.db.audit(&r.id, by, "review_dismiss", &json!({ "change": c.id, "review": v.id, "reason": reason }))?;
        self.ai_on_dismissed(r, &v.reviewer, by, reason);
        let mut v = self.db.review(&v.id)?.ok_or_else(|| Error::NotFound(format!("review {review_id}")))?;
        v.stale = v.revision < c.revision;
        self.emit(&r.id, "review", serde_json::to_value(&v).unwrap_or_default());
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(v)
    }

    // ── threads ──

    /// Check where a thread goes: `(side, start, end, revision, at)`.
    async fn place_thread(&self, r: &RepoRow, c: &Change, t: &ThreadInput, validate: bool) -> Result<(String, u64, u64, u64, String)> {
        let path = RepoPath::new(t.path.trim()).map_err(|e| Error::Invalid(format!("path: {e}")))?;
        let side = match t.side.as_deref().unwrap_or("new") {
            "new" | "right" | "RIGHT" => "new",
            s if is_old(s) => "old",
            s => return Err(Error::Invalid(format!("side is new or old, not {s}"))),
        };
        let file = t.on_file()?;
        let (start, end) = if file { (0, 0) } else { (t.start_line.unwrap_or(t.line), t.line) };
        if !file && (start == 0 || end < start) {
            return Err(Error::Invalid("lines are 1-based and start_line ≤ line".into()));
        }
        if t.body.trim().is_empty() {
            return Err(Error::Invalid("a comment needs a body".into()));
        }
        if t.body.len() > MAX_BODY {
            return Err(Error::Invalid(format!("a comment is longer than {} KiB", MAX_BODY >> 10)));
        }
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let at = match side {
            "new" => head,
            _ => self.merge_base(r, &head)?.ok_or_else(|| Error::Unprocessable("this change has no older version to comment on".into()))?,
        };
        if validate {
            let missing = || Error::Invalid(format!("{} isn't in the {side} version of the change", path.as_str()));
            // A comment on the whole file needs only the file (a picture's too, as GitHub's): its
            // entry, never its bytes.
            if end == 0 {
                self.store.entry(&r.id, &at, path.as_str())?.filter(|e| !e.is_tree()).ok_or_else(missing)?;
                return Ok((path.as_str().to_string(), 0, 0, c.revision, cs_id(&at)));
            }
            let no_lines = || Error::Invalid(format!("{} can't have line comments (binary or too large)", path.as_str()));
            let file = match self.store.read_file_within(&r.id, &at, path.as_str(), MAX_THREAD_FILE).await? {
                Within::File(f) => f,
                Within::Longer(_) => return Err(no_lines()),
                Within::None => return Err(missing()),
            };
            if code_store::git::is_binary(&file.data) {
                return Err(no_lines());
            }
            let n = lines::count_lines(&String::from_utf8_lossy(&file.data)) as u64;
            if end > n.max(1) {
                return Err(Error::Invalid(format!("{} has {n} lines; line {end} isn't one of them", path.as_str())));
            }
        }
        Ok((path.as_str().to_string(), start, end, c.revision, cs_id(&at)))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_thread(
        &self,
        r: &RepoRow,
        c: &Change,
        author: &Reviewer,
        t: &ThreadInput,
        placed: (String, u64, u64, u64, String),
        review_id: Option<&str>,
        origin: &Origin<'_>,
    ) -> Result<Thread> {
        let (path, start, end, revision, at) = placed;
        let side = match t.side.as_deref().unwrap_or("new") {
            s if is_old(s) => "old",
            _ => "new",
        };
        let id = new_id("th");
        self.db.insert_thread(&store::NewThread {
            id: &id,
            change_id: &c.id,
            repo_id: &r.id,
            review_id,
            path: &path,
            side,
            line: end,
            start_line: start,
            revision,
            at: &at,
            source: origin.source,
            external_id: origin.external_id,
        })?;
        let mentioned = crate::inbox::mentioned(self, r, &t.body)?;
        let notify = (origin.source == "roll").then_some(mentioned.as_slice());
        self.db.insert_comment(&new_id("cm"), &id, &r.id, author, &t.body, origin.source, None, origin.outside, notify)?;
        self.db.thread(&id)?.ok_or_else(|| Error::NotFound(format!("thread {id}")))
    }

    /// Open a thread on a change.
    pub async fn create_thread(&self, r: &RepoRow, c: &Change, author: &Reviewer, t: &ThreadInput, origin: &Origin<'_>) -> Result<Thread> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
        }
        let placed = self.place_thread(r, c, t, origin.validate).await?;
        let th = self.insert_thread(r, c, author, t, placed, None, origin)?;
        self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
        if let Some(cm) = th.comments.first() {
            self.deliver_comment(r, c, &th, cm);
        }
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(th)
    }

    pub fn threads_view(&self, c: &Change) -> Result<Vec<Thread>> {
        self.db.threads(&c.id).map_err(Into::into)
    }

    /// A thread and its change and repo, if `caller` can read the repo.
    pub fn readable_thread(&self, caller: &Caller, id: &str) -> Result<(RepoRow, Change, Thread)> {
        let th = self.db.thread(id)?.ok_or_else(|| Error::NotFound(format!("thread {id}")))?;
        let (r, c) = self.readable_change(caller, &th.change).map_err(|e| e.or_not_found(|| format!("thread {id}")))?;
        Ok((r, c, th))
    }

    pub fn reply(&self, r: &RepoRow, c: &Change, th: &Thread, author: &Reviewer, body: &str, origin: &Origin<'_>) -> Result<Thread> {
        if body.trim().is_empty() {
            return Err(Error::Invalid("a comment needs a body".into()));
        }
        if body.len() > MAX_BODY {
            return Err(Error::Invalid(format!("a comment is longer than {} KiB", MAX_BODY >> 10)));
        }
        let cid = new_id("cm");
        let mentioned = crate::inbox::mentioned(self, r, body)?;
        let notify = (origin.source == "roll").then_some(mentioned.as_slice());
        self.db.insert_comment(&cid, &th.id, &r.id, author, body, origin.source, origin.external_id, origin.outside, notify)?;
        let th = self.db.thread(&th.id)?.ok_or_else(|| Error::NotFound(format!("thread {}", th.id)))?;
        self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
        if let Some(cm) = th.comments.iter().find(|x| x.id == cid) {
            self.deliver_comment(r, c, &th, cm);
        }
        Ok(th)
    }

    /// Who `caller` is, for changing their own comments: what its credential says, never a header
    /// (`X-Roll-Agent` names an agent to post as; it proves nobody's ownership).
    pub fn own_reviewer(caller: &Caller) -> Result<Reviewer> {
        Ok(match caller {
            Caller::Anonymous => return Err(Error::Unauthorized),
            Caller::App { id, name, .. } => Reviewer { kind: ReviewerKind::App, name: name.clone(), app: Some(id.clone()) },
            Caller::Owner { .. } if caller.agent().is_some() => Reviewer::agent(caller.agent().unwrap_or_default()),
            Caller::Owner { name, .. } => Reviewer::user(name),
            Caller::Admin => Reviewer::user("admin"),
        })
    }

    /// A comment roll keeps (not a host's, nor one roll mirrored to one: editing it here wouldn't
    /// reach the host), its own author's to edit.
    fn own_comment<'a>(th: &'a Thread, cid: &str, who: &Reviewer, admin: bool) -> Result<&'a Comment> {
        let cm = th.comments.iter().find(|x| x.id == cid).ok_or_else(|| Error::NotFound(format!("comment {cid}")))?;
        if !cm.author.same(who) && !admin {
            return Err(Error::Forbidden("only its author changes a comment".into()));
        }
        if cm.source != "roll" || cm.external_id.is_some() {
            return Err(Error::Conflict("it's on the pull request's host too: change it there".into()));
        }
        Ok(cm)
    }

    /// Edit a comment in a thread (GitHub's): its author's, roll's own comments only.
    /// `outside`: its author can't push to the repo now (MCP's lockdown withholds the new text).
    pub fn edit_thread_comment(&self, r: &RepoRow, th: &Thread, cid: &str, who: &Reviewer, body: &str, outside: bool) -> Result<Thread> {
        if body.trim().is_empty() {
            return Err(Error::Invalid("a comment needs a body".into()));
        }
        if body.len() > MAX_BODY {
            return Err(Error::Invalid(format!("a comment is longer than {} KiB", MAX_BODY >> 10)));
        }
        Self::own_comment(th, cid, who, false)?;
        // The names the edit adds are told, as a new comment's are (the ones it had were then).
        let before = th.comments.iter().find(|x| x.id == cid).map(|x| crate::inbox::mentioned(self, r, &x.body)).transpose()?.unwrap_or_default();
        let added: Vec<String> = crate::inbox::mentioned(self, r, body)?.into_iter().filter(|m| !before.contains(m)).collect();
        self.db.edit_own_comment(cid, body, outside)?;
        if !added.is_empty() {
            self.db.write(|c| crate::inbox::review_mentions(c, &th.change, &r.id, who, Some(cid), &added))?;
        }
        let th = self.db.thread(&th.id)?.ok_or_else(|| Error::NotFound(format!("thread {}", th.id)))?;
        self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
        Ok(th)
    }

    /// Delete a comment in a thread: its author's, or the repo's admins'. The thread's last comment
    /// gone, the thread is resolved too (an empty one would hold a "resolve conversations" rule).
    pub fn delete_thread_comment(&self, r: &RepoRow, c: &Change, th: &Thread, cid: &str, who: &Reviewer, admin: bool) -> Result<()> {
        Self::own_comment(th, cid, who, admin)?;
        self.db.delete_own_comment(cid, &th.id, &who.display())?;
        self.emit_change(&self.change_or_404(&c.id)?);
        if let Some(th) = self.db.thread(&th.id)? {
            self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
        }
        Ok(())
    }

    pub fn set_resolved(&self, r: &RepoRow, c: &Change, th: &Thread, by: &Reviewer, resolved: bool) -> Result<Thread> {
        self.db.set_thread_resolved(&th.id, resolved.then(|| by.display()).as_deref())?;
        let th = self.db.thread(&th.id)?.ok_or_else(|| Error::NotFound(format!("thread {}", th.id)))?;
        if resolved {
            // A roll finding resolved with a reason is something to remember.
            self.ai_on_resolved(r, &th, by);
        }
        self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(th)
    }

    /// Apply a thread's suggestion: a new revision of the change with the thread's lines
    /// replaced, and the thread resolved.
    pub async fn apply_suggestion(&self, r: &RepoRow, caller: &Caller, by: &Reviewer, c: &Change, th: &Thread, comment: Option<&str>) -> Result<Value> {
        let mut out = self.apply_suggestions(r, caller, by, c, &[(th.clone(), comment.map(str::to_string))]).await?;
        let thread = out["threads"].as_array_mut().and_then(|t| t.pop()).unwrap_or_default();
        Ok(json!({ "change": out["change"], "thread": thread }))
    }

    /// Several threads' suggestions as one revision (GitHub's "Add suggestion to batch"): each
    /// thread's chosen comment (default: its latest suggestion), on the change's side and current
    /// revision, its lines replaced; per file from the bottom up, so one's lines don't move
    /// another's. Two on overlapping lines of a file are a 409, as one whose lines changed is.
    /// Every thread is resolved by `by`.
    pub async fn apply_suggestions(&self, r: &RepoRow, caller: &Caller, by: &Reviewer, c: &Change, picks: &[(Thread, Option<String>)]) -> Result<Value> {
        if picks.is_empty() || picks.len() > MAX_SUGGESTIONS {
            return Err(Error::Invalid(format!("apply 1 to {MAX_SUGGESTIONS} suggestions at once")));
        }
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
        }
        // Each thread's lines and replacement, by file.
        let mut by_path: BTreeMap<String, Vec<(usize, usize, String)>> = BTreeMap::new();
        let mut notes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (th, comment) in picks {
            if !seen.insert(th.id.as_str()) {
                return Err(Error::Invalid(format!("thread {} is named twice", th.id)));
            }
            if th.change != c.id {
                return Err(Error::NotFound(format!("thread {}", th.id)));
            }
            if th.side != "new" {
                return Err(Error::Unprocessable("only suggestions on the change's side of the diff can be applied".into()));
            }
            if th.line == 0 {
                return Err(Error::Unprocessable("a comment on the whole file has no lines to change: suggest on lines".into()));
            }
            if th.outdated || th.revision != c.revision || th.at != c.head {
                return Err(Error::Conflict("the lines this suggestion is for changed since; suggest again on the current revision".into()));
            }
            let cm = match comment.as_deref() {
                Some(id) => th.comments.iter().find(|x| x.id == id).ok_or_else(|| Error::NotFound(format!("comment {id}")))?,
                None => th.comments.iter().rev().find(|x| x.suggestion.is_some()).ok_or_else(|| Error::Unprocessable("this thread has no suggestion".into()))?,
            };
            let suggestion = cm.suggestion.clone().ok_or_else(|| Error::Unprocessable("that comment has no suggestion".into()))?;
            by_path.entry(th.path.clone()).or_default().push((th.start_line as usize, th.line as usize, suggestion));
            notes.push((cm.author.display(), th.id.clone(), th.path.clone()));
        }
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let mut files = BTreeMap::new();
        for (path, mut edits) in by_path {
            // (Only lines of a file that may have threads have a suggestion.)
            let file = self.store.read_file_within(&r.id, &head, &path, MAX_THREAD_FILE).await?.file().ok_or_else(|| Error::Conflict(format!("{path} is gone, or too large now")))?;
            let mut text = String::from_utf8(file.data.to_vec()).map_err(|_| Error::Unprocessable(format!("{path} isn't text")))?;
            edits.sort_by_key(|e| e.0);
            if edits.windows(2).any(|w| w[1].0 <= w[0].1) {
                return Err(Error::Conflict(format!("two suggestions change the same lines of {path}: apply one of them")));
            }
            for (start, end, with) in edits.iter().rev() {
                text = lines::replace_lines(&text, *start, *end, with).ok_or_else(|| Error::Conflict("the suggestion's lines aren't in the file anymore".into()))?;
            }
            let mode = match file.mode {
                Mode::Executable => Some("100755".to_string()),
                _ => None,
            };
            files.insert(path, FileWrite { content: Some(text), mode, ..Default::default() });
        }
        let message = match notes.as_slice() {
            [(author, thread, path)] => format!("Apply suggestion from {author}\n\nThread {thread} on {path}"),
            _ => format!(
                "Apply {} suggestions\n\n{}",
                notes.len(),
                notes.iter().map(|(a, t, p)| format!("Thread {t} on {p}, from {a}")).collect::<Vec<_>>().join("\n")
            ),
        };
        let w = WriteFiles { base: Some(c.head.clone()), message: Some(message), author: Some(json!({ "name": by.name })), files: Some(files), changeset: None };
        let cs = self.write(r, caller, &w).await?;
        let change = self.revise_change(r, caller, c, &json!({ "changeset": cs_id(&cs) })).await?;
        let mut threads = Vec::new();
        for (th, _) in picks {
            self.db.set_thread_resolved(&th.id, Some(&by.display()))?;
            let th = self.db.thread(&th.id)?.ok_or_else(|| Error::NotFound(format!("thread {}", th.id)))?;
            self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
            threads.push(th);
        }
        Ok(json!({ "change": change, "threads": threads }))
    }

    /// After a change got a new revision: move its threads' lines to it, or mark them outdated.
    pub(crate) async fn carry_threads(&self, r: &RepoRow, c: &Change) -> Result<()> {
        let threads = self.db.threads(&c.id)?;
        if threads.iter().all(|t| t.outdated) {
            return Ok(());
        }
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let mb = self.merge_base(r, &head)?;
        for t in threads.into_iter().filter(|t| !t.outdated) {
            let target = if t.side == "new" { Some(head) } else { mb };
            let Some(target) = target else {
                self.db.move_thread(&t.id, None, c.revision, &t.at)?;
                continue;
            };
            let target_id = cs_id(&target);
            // On the whole file: it goes where the file still is.
            if t.line == 0 {
                let there = self.store.entry(&r.id, &target, &t.path)?.is_some_and(|e| !e.is_tree());
                self.db.move_thread(&t.id, there.then_some((0, 0)), c.revision, if there { &target_id } else { &t.at })?;
                if let Some(th) = self.db.thread(&t.id)? {
                    self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
                }
                continue;
            }
            if target_id == t.at {
                self.db.move_thread(&t.id, Some((t.start_line, t.line)), c.revision, &t.at)?;
                continue;
            }
            let read = |at: ChangesetId| {
                let path = t.path.clone();
                async move {
                    match self.store.read_file_within(&r.id, &at, &path, MAX_THREAD_FILE).await {
                        Ok(Within::File(f)) if !code_store::git::is_binary(&f.data) => {
                            Some(String::from_utf8_lossy(&f.data).into_owned())
                        }
                        _ => None,
                    }
                }
            };
            let old_at = self.store.resolve(&r.id, &t.at)?;
            let moved = match old_at {
                Some(old_at) => match (read(old_at).await, read(target).await) {
                    (Some(old), Some(new)) => lines::carry(&old, &new, t.start_line as usize, t.line as usize),
                    _ => None,
                },
                None => None,
            };
            match moved {
                Some((s, e)) => self.db.move_thread(&t.id, Some((s as u64, e as u64)), c.revision, &target_id)?,
                None => self.db.move_thread(&t.id, None, c.revision, &t.at)?,
            }
            if let Some(th) = self.db.thread(&t.id)? {
                self.emit(&r.id, "thread", serde_json::to_value(&th).unwrap_or_default());
            }
        }
        Ok(())
    }

    // ── requests ──

    /// Ask `reviewer` for a review of the change's current head. A required one adds a
    /// `review_pending` blocker until they review it (or [`finish_review_request`](Self::finish_review_request)).
    /// A person asked (`by`, an owner id) tells the reviewer when they're a person who reads the repo.
    pub fn request_review(&self, r: &RepoRow, c: &Change, reviewer: &Reviewer, required: bool, by: Option<&str>) -> Result<()> {
        let to = match reviewer.kind {
            ReviewerKind::User => crate::inbox::reader(self, r, &reviewer.name)?,
            _ => None,
        };
        let tell = to.as_deref().map(|to| (to, r.id.as_str(), by.unwrap_or("roll")));
        self.db.request_review(&c.id, reviewer, &c.head, required, tell)?;
        if reviewer.kind == ReviewerKind::App
            && let Some(app) = reviewer.app.as_deref().and_then(|id| self.db.app(id).ok().flatten())
        {
            self.deliver(r, &app, "review.requested", json!({ "change": c, "required": required }));
        }
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(())
    }

    /// `reviewer` no longer owes the change a review (they finished, or gave up).
    pub fn finish_review_request(&self, c: &Change, reviewer: &Reviewer) -> Result<()> {
        self.db.finish_review_requests(&c.id, reviewer, None)?;
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(())
    }

    /// What waits on the caller's review (GitHub's `review-requested:@me`): the open changes that
    /// ask a person (an agent token: its agent) for a review of their current head, newest request
    /// first, 100 at most, only in repos the caller still reads. Anyone else waits on nothing.
    pub fn review_requests_for(&self, caller: &Caller) -> Result<Vec<Value>> {
        let (kind, name) = match caller {
            Caller::Owner { name, .. } => match caller.agent() {
                Some(agent) => (ReviewerKind::Agent, agent.to_string()),
                None => (ReviewerKind::User, name.clone()),
            },
            _ => return Ok(vec![]),
        };
        let rows = self.db.sql().query(
            "SELECT rr.change_id, rr.required, rr.requested_at FROM review_requests rr JOIN changes c ON c.id = rr.change_id \
             WHERE rr.reviewer_kind = ? AND rr.reviewer_name = ? AND rr.reviewer_app = '' AND rr.done_at IS NULL \
             AND rr.head = c.head AND c.state IN ('open', 'queued', 'conflict') ORDER BY rr.requested_at DESC LIMIT 100",
            [kind.as_str(), name.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0, row.get::<_, i64>(2)?)),
        )?;
        let mut out = Vec::new();
        for (id, required, requested_at) in rows {
            // A repo the caller no longer reads keeps its request, unseen.
            let Ok((r, c)) = self.readable_change(caller, &id) else { continue };
            out.push(json!({
                "repo": r.full_name(),
                "change": c.id,
                "number": c.number,
                "title": c.title,
                "outside": c.outside,
                "required": required,
                "requested_at": requested_at,
            }));
        }
        Ok(out)
    }

    pub fn review_requests_view(&self, c: &Change) -> Result<Vec<Value>> {
        let owner: Option<String> = self.db.repo_by_id(&c.repo_id)?.map(|r| r.owner_id);
        let mut out = self.db.sql().query(
            "SELECT reviewer_kind, reviewer_name, reviewer_app, head, required, requested_at, done_at FROM review_requests \
             WHERE change_id = ? ORDER BY rowid",
            [&c.id],
            |row| {
                let reviewer = Reviewer {
                    kind: ReviewerKind::parse(&row.get::<_, String>(0)?),
                    name: row.get(1)?,
                    app: Some(row.get::<_, String>(2)?).filter(|a| !a.is_empty()),
                };
                let head: String = row.get(3)?;
                Ok(json!({
                    "reviewer": reviewer,
                    "head": head,
                    "current": head == c.head,
                    "required": row.get::<_, i64>(4)? != 0,
                    "requested_at": row.get::<_, i64>(5)?,
                    "done_at": row.get::<_, Option<i64>>(6)?,
                }))
            },
        )?;
        if let Some(owner) = owner {
            out.iter_mut().for_each(|v| self.name_bot(&owner, &mut v["reviewer"]));
        }
        Ok(out)
    }

    /// A change was opened or got a new revision: tell review apps, and ask the required ones
    /// for a review of the new head.
    pub(crate) fn review_change_event(&self, r: &RepoRow, c: &Change, event: &str) {
        self.ai_on_change(r, c);
        let apps = match self.apps_for_repo(r) {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(repo = %r.full_name(), error = %e, "listing review apps");
                return;
            }
        };
        for app in apps.into_iter().filter(|a| a.active) {
            if app.events.iter().any(|e| e == event) {
                self.deliver(r, &app, event, json!({ "change": c }));
            }
            if app.required && c.state != ChangeState::Landed {
                let reviewer = apps::app_reviewer(&app);
                if let Err(e) = self.db.request_review(&c.id, &reviewer, &c.head, true, None) {
                    tracing::warn!(change = %c.id, error = %e, "requesting a review");
                }
                self.deliver(r, &app, "review.requested", json!({ "change": c, "required": true }));
            }
        }
    }

    fn deliver_comment(&self, r: &RepoRow, c: &Change, th: &Thread, cm: &Comment) {
        let apps = self.apps_for_repo(r).unwrap_or_default();
        for app in apps.into_iter().filter(|a| a.active && a.events.iter().any(|e| e == "thread.comment")) {
            if cm.author.kind == ReviewerKind::App && cm.author.app.as_deref() == Some(app.id.as_str()) {
                continue;
            }
            self.deliver(r, &app, "thread.comment", json!({ "change": c, "thread": th, "comment": cm }));
        }
    }
}

