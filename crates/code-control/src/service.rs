//! Owners, repos, writes and landing, changes and work items.

use crate::change_reads::{Listed, Reads};
use crate::db::{NewChange, NewWork, now};
use crate::first::First;
use crate::model::*;
use crate::{Caller, Code, Error, Result, cs_id, hash_token, names, new_id, new_token, webhooks};
use base64::Engine;
use bytes::Bytes;
use code_store::{Asker, ChangesetId, Conflict, Edit, LandError, Landed, Mode, NewChangeset, RepoPath, Signature};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// One file in a write: text, base64, or a delete.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct FileWrite {
    pub content: Option<String>,
    pub content_b64: Option<String>,
    #[serde(default)]
    pub delete: bool,
    pub mode: Option<String>,
}

/// A changeset given by id, or written from files on a base.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WriteFiles {
    pub changeset: Option<String>,
    pub base: Option<String>,
    pub message: Option<String>,
    /// `{name, email}` for the changeset's author. A plain string (a change's author) only names it.
    pub author: Option<Value>,
    pub files: Option<BTreeMap<String, FileWrite>>,
}

pub enum LandOutcome {
    Landed(Landed),
    Conflict(Conflict),
}

/// Largest file accepted through the JSON write API.
const MAX_WRITE_FILE: usize = 32 << 20;
/// Most files in one JSON write.
const MAX_WRITE_FILES: usize = 10_000;
const DEFAULT_LEASE_S: i64 = 900;

/// The 409 for taking `name`, an old name of `held` that a project's required previews rules hold
/// (a canvas follows the old name to `held`; [`crate::db::NameClaim::Held`]).
fn old_name_held(name: &str, held: &str) -> String {
    format!("{name} is {held}'s old name, and a project's required previews rules hold {held}: a canvas may still name it {name}, so the name can't be taken while those rules stand")
}

pub(crate) fn short_ref(name: &str) -> String {
    name.strip_prefix("refs/heads/").unwrap_or(name).to_string()
}

pub(crate) fn landed_json(l: &Landed) -> Value {
    json!({
        "status": "landed",
        "changeset": cs_id(&l.changeset),
        "git_commit": l.git_commit.hex(),
        "ref": short_ref(&l.ref_name),
        "generation": l.generation,
        "fast_forward": l.fast_forward,
        "merged_paths": l.merged_paths.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
    })
}

pub(crate) fn conflict_json(c: &Conflict, ref_name: &str) -> Value {
    let paths: Vec<&str> = c.paths.iter().map(|p| p.path.as_str()).collect();
    json!({
        "status": "conflict",
        "error": format!("conflict in {}", paths.join(", ")),
        "paths": paths,
        "conflicts": c.paths,
        "head": c.head.as_ref().map(cs_id).unwrap_or_default(),
        "ref": short_ref(ref_name),
    })
}

/// Where a repo's name would be ([`Code::bot_session_repo`]) when it can't be looked up.
pub(crate) const UNREAD_REPO: &str = "a repo roll couldn't look up";

impl Code {
    // ── names and owners ──

    /// Whether `name` is free for a new owner: roll's own names are only the admin's.
    pub fn check_name(&self, caller: &Caller, name: &str) -> Result<Value> {
        let (available, reason, message) = match names::owner_as(name, matches!(caller, Caller::Admin)) {
            Err((e, msg)) => (false, Some(e.reason()), Some(msg)),
            Ok(n) => match self.db.owner(&n)? {
                Some(_) => (false, Some("taken"), Some(format!("{n} is taken"))),
                None => (true, None, None),
            },
        };
        Ok(json!({ "name": name.trim().to_ascii_lowercase(), "available": available, "reason": reason, "message": message }))
    }

    /// Is `name` free for a new repo of `owner`? A name renamed away from counts as free. Only
    /// callers who can read a private repo learn that it exists; nobody else can create repos
    /// under that owner anyway.
    pub fn check_repo_name(&self, caller: &Caller, owner: &str, name: &str) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        let (available, reason, message) = match names::repo(name) {
            Err(msg) => (false, Some("invalid"), Some(msg)),
            Ok(n) => match self.db.repo(&o.id, &n)?.filter(|r| Self::can_read(caller, r)) {
                Some(r) => (false, Some("taken"), Some(format!("{} already exists", r.full_name()))),
                None => (true, None, None),
            },
        };
        Ok(json!({ "name": name.trim(), "available": available, "reason": reason, "message": message }))
    }

    pub fn create_owner(&self, caller: &Caller, name: &str, kind: OwnerKind, display_name: Option<&str>) -> Result<Owner> {
        match caller {
            Caller::Admin => {}
            // Without a token: a sign-in prompt (401), as for every other write.
            Caller::Anonymous => return Err(Error::Unauthorized),
            _ => return Err(Error::Forbidden("creating owners needs the admin token".into())),
        }
        let name = names::owner(name).map_err(|(_, msg)| Error::Unprocessable(msg))?;
        let o = Owner {
            id: new_id("own"),
            display_name: display_name.map(str::trim).filter(|d| !d.is_empty()).unwrap_or(&name).chars().take(100).collect(),
            name,
            kind,
            bio: None,
            url: None,
            created_at: now(),
            repos_count: 0,
            show_usage: false,
        };
        if !self.db.insert_owner(&o)? {
            return Err(Error::Conflict(format!("{} is taken", o.name)));
        }
        Ok(o)
    }

    /// An owner by name. A name an owner was renamed away from (an org's, docs/orgs.md) answers
    /// [`Error::OwnerMoved`].
    pub fn owner_or_404(&self, name: &str) -> Result<Owner> {
        if let Some(o) = self.db.owner(name)? {
            return Ok(o);
        }
        match self.db.owner_moved(name)? {
            Some(o) => Err(Error::OwnerMoved(o.name)),
            None => Err(Error::NotFound(format!("owner {name}"))),
        }
    }

    /// Whether `caller` acts as owner `owner_id`: it's theirs, or they're one of its org's owners
    /// or admins (docs/orgs.md).
    pub fn owns(caller: &Caller, owner_id: &str) -> bool {
        match caller {
            Caller::Admin => true,
            // A bot owns nothing, not even its owner (docs/code/bots.md §4.1).
            Caller::Owner { bot: Some(_), .. } => false,
            Caller::Owner { id, orgs, .. } => id == owner_id || orgs.get(owner_id).is_some_and(|o| o.manages),
            Caller::App { .. } | Caller::Anonymous => false,
        }
    }

    /// What `caller` may do to `owner_id`'s repos: everything as the owner, else their org's
    /// permission there (`None`: what anyone may).
    pub fn repo_permission(caller: &Caller, owner_id: &str) -> Option<crate::RepoPermission> {
        if Self::owns(caller, owner_id) { Some(crate::RepoPermission::Admin) } else { caller.repo_permission(owner_id) }
    }

    /// Can `caller` manage the owner: its tokens, review apps, billing, providers, webhooks and
    /// repo settings? The owner (or admin), but not a token bound to an agent.
    pub fn manages(caller: &Caller, owner_id: &str) -> bool {
        Self::owns(caller, owner_id) && caller.agent().is_none()
    }

    /// Whether `caller` may change `r`'s settings (rename, visibility, webhooks, delete): its
    /// owner, or an org member with `admin` on its repos, never an agent's token. As an error.
    pub fn check_manage(&self, caller: &Caller, r: &RepoRow) -> Result<()> {
        self.check_write(caller, r)?;
        if Self::permission_on(caller, r) != Some(crate::RepoPermission::Admin) {
            return Err(Error::Forbidden(format!("only {}'s admins change {}'s settings", r.owner, r.full_name())));
        }
        match caller.agent() {
            Some(a) => Err(Error::Forbidden(format!("agent tokens (agent:{a}) can't change {}'s settings", r.full_name()))),
            None => Ok(()),
        }
    }

    /// [`Self::manages`] as an error for writes to an owner: 401 without a token, 403 otherwise.
    pub(crate) fn check_manages_owner(&self, caller: &Caller, o: &Owner, what: &str) -> Result<()> {
        match caller {
            Caller::Anonymous => Err(Error::Unauthorized),
            c if !Self::manages(c, &o.id) => Err(Error::Forbidden(format!("not allowed to {what} {}", o.name))),
            _ => Ok(()),
        }
    }

    pub fn update_owner(&self, caller: &Caller, name: &str, patch: &Value) -> Result<Owner> {
        let o = self.owner_or_404(name)?;
        self.check_manages_owner(caller, &o, "change")?;
        let s = |k: &str| patch.get(k).and_then(Value::as_str).map(|v| v.trim().chars().take(500).collect::<String>());
        let display = s("display_name").filter(|d| !d.is_empty());
        let show_usage = match patch.get("show_usage") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(Error::Invalid("show_usage must be true or false".into())),
        };
        self.db.update_owner(&o.id, display.as_deref(), s("bio").as_deref(), s("url").as_deref(), show_usage)?;
        self.owner_or_404(name)
    }

    pub fn create_token(&self, caller: &Caller, owner: &str, name: &str) -> Result<Value> {
        let o = self.owner_or_404(owner)?;
        self.check_manages_owner(caller, &o, "create tokens for")?;
        let name = if name.trim().is_empty() { "token" } else { name.trim() };
        // A token named `agent:<handle>` is a bot's: the bot must exist (docs/code/bots.md §4.1).
        let bot = match name.strip_prefix("agent:") {
            None => None,
            Some(h) => {
                let h = h.trim();
                match crate::bots::bot_by_handle(self.db.sql(), &o.id, h)? {
                    Some(b) => Some(b),
                    None => return Err(Error::Coded(400, "no_bot", format!("There's no bot named {h}. Make it first: Bots → New bot."))),
                }
            }
        };
        let name = match &bot {
            Some(b) => format!("agent:{}", b.handle),
            None => name.to_string(),
        };
        let name = name.as_str();
        let token = new_token();
        let id = crate::new_id("tok");
        let prefix: String = token.chars().take(8).collect();
        self.db.insert_token(&hash_token(&token), &id, &prefix, &o.id, name, bot.as_ref().map(|b| b.id.as_str()))?;
        Ok(json!({ "token": token, "id": id, "prefix": prefix, "name": name, "owner": o.name, "created_at": now() }))
    }

    /// `GET /owners/{owner}/tokens`: the owner's tokens, never the secrets. Only the owner (or
    /// admin) sees them; anyone else gets 404, as for billing.
    pub fn list_tokens(&self, caller: &Caller, owner: &str) -> Result<Vec<Value>> {
        let o = self.owner_or_404(owner)?;
        if !Self::manages(caller, &o.id) {
            return Err(Error::NotFound(format!("owner {owner}")));
        }
        Ok(self.db.tokens(&o.id)?)
    }

    /// `DELETE /owners/{owner}/tokens/{id}`: revoke a token. It stops working at once: every
    /// request (API, git, MCP) looks the token up.
    pub fn revoke_token(&self, caller: &Caller, owner: &str, id: &str) -> Result<()> {
        let o = self.owner_or_404(owner)?;
        self.check_manages_owner(caller, &o, "revoke tokens of")?;
        if !self.db.delete_token(&o.id, id)? {
            return Err(Error::NotFound(format!("token {id}")));
        }
        Ok(())
    }

    // ── repos ──

    /// A repo by full name. A name that was renamed away answers [`Error::Moved`].
    pub fn find_repo(&self, owner: &str, name: &str) -> Result<RepoRow> {
        let name = name.strip_suffix(".git").unwrap_or(name);
        let not_found = || Error::NotFound(format!("repository {owner}/{name}"));
        let Some(o) = self.db.owner(owner)? else {
            // An owner renamed away from this name (an org, docs/orgs.md): its repos are where
            // they are under its name now.
            let o = self.db.owner_moved(owner)?.ok_or_else(not_found)?;
            return match self.find_repo(&o.name, name) {
                Ok(r) => Err(Error::Moved(r.full_name())),
                Err(e) => Err(e),
            };
        };
        if let Some(r) = self.db.repo(&o.id, name)? {
            return Ok(r);
        }
        if let Some(id) = self.db.redirect(&o.id, name)?
            && let Some(r) = self.db.repo_by_id(&id)?
        {
            return Err(Error::Moved(r.full_name()));
        }
        Err(not_found())
    }

    /// A repo by a full name roll kept itself (a project's canvas, roll previews' records),
    /// following a rename to the repo the name went to: the repo is the same one, whatever it's
    /// called now. Never for a name a caller asked for (that answers [`Error::Moved`]).
    pub fn find_repo_following(&self, owner: &str, name: &str) -> Result<RepoRow> {
        match self.find_repo(owner, name) {
            Err(Error::Moved(to)) => {
                let (o, n) = to.split_once('/').unwrap_or((&to, ""));
                self.find_repo(o, n)
            }
            r => r,
        }
    }

    /// The own id and the name now of the repo called `full_name`, for what keeps to a repo
    /// whatever it's called (roll's guardrails). One that was renamed away from it is that repo
    /// only when `renamed` asks so.
    pub fn repo_called(&self, full_name: &str, renamed: bool) -> Result<Option<(String, String)>> {
        let Some((owner, name)) = full_name.split_once('/') else { return Ok(None) };
        let found = if renamed { self.find_repo_following(owner, name) } else { self.find_repo(owner, name) };
        match found {
            Ok(r) => Ok(Some((r.id.clone(), r.full_name()))),
            Err(Error::NotFound(_) | Error::Moved(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// What the repo with this own id is called now (`None`: it's gone).
    pub fn repo_name(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.repo_by_id(id)?.map(|r| r.full_name()))
    }

    /// The change of `r` people call `#number`: the one its host's merge request `number` became,
    /// else the change roll numbered so, when that one isn't a merge request's (which goes by its
    /// host's number, never by roll's).
    pub fn change_called(&self, r: &RepoRow, number: u64) -> Result<Option<crate::model::Change>> {
        if let Some(id) = crate::hosts::ingest::change_by_number(self, &r.id, number)? {
            return Ok(self.db.change(&id)?);
        }
        Ok(self.db.change_by_number(&r.id, number)?.filter(|c| c.github_pr.is_none()))
    }

    pub fn can_read(caller: &Caller, r: &RepoRow) -> bool {
        match caller {
            // A review app reads the repos it's installed on (private ones too).
            Caller::App { owner_id, repos, .. } if *owner_id == r.owner_id && (repos.is_empty() || repos.contains(&r.id)) => true,
            _ => r.visibility == Visibility::Public || Self::permission_on(caller, r).is_some(),
        }
    }

    /// A repo the caller can read. Private repos are invisible (404) to everyone else.
    pub fn readable(&self, caller: &Caller, owner: &str, name: &str) -> Result<RepoRow> {
        let r = match self.find_repo(owner, name) {
            // Only say where a repo went to callers who can read it there.
            Err(Error::Moved(to)) => {
                let (o, n) = to.split_once('/').unwrap_or((&to, ""));
                return Err(match self.find_repo(o, n) {
                    Ok(target) if Self::can_read(caller, &target) => Error::Moved(to),
                    _ => Error::NotFound(format!("repository {owner}/{name}")),
                });
            }
            r => r?,
        };
        if !Self::can_read(caller, &r) {
            return Err(Error::NotFound(format!("repository {owner}/{name}")));
        }
        Ok(r)
    }

    pub fn writable(&self, caller: &Caller, owner: &str, name: &str) -> Result<RepoRow> {
        let r = self.readable(caller, owner, name)?;
        self.check_write(caller, &r)?;
        Ok(r)
    }

    /// A user's own token on git smart HTTP (`/git/{owner}/{repo}[.git]/…`): what that user could
    /// do there signed in. A push (`git-receive-pack`) needs write.
    pub fn user_may_git(&self, user: &roll_auth::SignedIn, uri: &axum::http::Uri) -> Result<()> {
        let caller = self.session_caller(user)?;
        let mut parts = uri.path().trim_start_matches('/').splitn(4, '/');
        let (Some("git"), Some(owner), Some(repo)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(Error::NotFound("repository".into()));
        };
        let push = uri.path().ends_with("/git-receive-pack") || uri.query().is_some_and(|q| q.split('&').any(|kv| kv == "service=git-receive-pack"));
        if push { self.writable(&caller, owner, repo).map(|_| ()) } else { self.readable(&caller, owner, repo).map(|_| ()) }
    }

    pub fn check_write(&self, caller: &Caller, r: &RepoRow) -> Result<()> {
        match caller {
            _ if Self::permission_on(caller, r) >= Some(crate::RepoPermission::Write) => Ok(()),
            Caller::Anonymous => Err(Error::Unauthorized),
            _ => Err(Error::Forbidden(format!("no write access to {}", r.full_name()))),
        }
    }

    pub fn repo_by_id(&self, id: &str) -> Result<RepoRow> {
        self.db.repo_by_id(id)?.ok_or_else(|| Error::NotFound(format!("repository {id}")))
    }

    /// A new repo. A GitHub source from an installation bound to the owner
    /// (`github::bindings`) is imported by anyone with write on the owner's repos; otherwise
    /// creating one is the owner's to manage.
    pub async fn create_repo(self: &Arc<Self>, caller: &Caller, input: &Value) -> Result<RepoRow> {
        let s = |k: &str| input.get(k).and_then(Value::as_str);
        let owner_name = s("owner").ok_or_else(|| Error::Invalid("owner is required".into()))?;
        let owner = self.owner_or_404(owner_name)?;
        let github_spec = match input.get("source") {
            Some(Value::Object(o)) if o.contains_key("github") => Some(crate::github::spec(&o["github"])?),
            _ => None,
        };
        // The installation's binding, read once: the owner's own, another's, or none.
        let bound = match &github_spec {
            Some(spec) => crate::github::bindings::bound_to(self, spec.installation_id)?,
            None => None,
        };
        let bound_here = bound.as_deref() == Some(owner.id.as_str());
        // A GitHub source is never an agent's or bot's own token's (a bot asks its person, §4.6),
        // whoever its token names; the owner's bound installation is anyone's with write.
        let may = match &github_spec {
            Some(_) => crate::github::bindings::may_import(caller, &owner.id) && (bound_here || Self::owns(caller, &owner.id)),
            None => Self::owns(caller, &owner.id),
        };
        if !may {
            return Err(if *caller == Caller::Anonymous { Error::Unauthorized } else { Error::Forbidden(format!("not allowed to create repositories for {}", owner.name)) });
        }
        let name = names::repo(s("name").unwrap_or("")).map_err(Error::Unprocessable)?;
        let mut default_branch = names::branch(s("default_branch").unwrap_or("main")).map_err(Error::Invalid)?;
        let mut visibility = match input.get("visibility") {
            None | Some(Value::Null) => Visibility::Public,
            Some(Value::String(v)) if v == "public" => Visibility::Public,
            Some(Value::String(v)) if v == "private" => Visibility::Private,
            Some(v) => return Err(Error::Invalid(format!("visibility must be \"public\" or \"private\", not {v}"))),
        };
        let mut host = None;
        let github = match input.get("source") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "native" => None,
            Some(Value::Object(o)) if o.contains_key("host") || o.contains_key("git") => {
                // Connecting a host with the owner's own credentials is the owner's to manage.
                if !Self::manages(caller, &owner.id) {
                    return Err(Error::Forbidden(format!("not allowed to connect repositories for {}", owner.name)));
                }
                host = Some(crate::hosts::prepare(self, &owner.id, &Value::Object(o.clone())).await?);
                None
            }
            Some(Value::Object(o)) if o.contains_key("github") => {
                // The owner's own installation: its token decides what's there (`prepare`). Another
                // owner's: never through this one (the operator excepted). None bound: any
                // installation's repositories with the admin token; anyone else only what their own
                // GitHub authorization reaches (`github::people`, the fallback).
                let spec = github_spec.clone().unwrap_or_else(|| unreachable!("a github source has a spec"));
                match (&bound, caller) {
                    _ if bound_here => {}
                    (_, Caller::Admin) => {}
                    (Some(_), _) => return Err(Error::Forbidden(format!("installation {} isn't connected to {}: connect GitHub in {}'s settings", spec.installation_id, owner.name, owner.name))),
                    (None, _) => crate::github::people::check_import(self, caller, &owner.id, &spec).await?,
                }
                Some(crate::github::prepare(self, &spec).await?)
            }
            Some(_) => return Err(Error::Invalid("source must be \"native\", {github: {…}}, {host: {connection, path}} or {git: {url}}".into())),
        };
        if let Some(g) = &github {
            // GitHub decides the default branch; privacy follows GitHub unless asked otherwise.
            default_branch = g.default_branch.clone();
            if g.private && s("visibility").is_none() {
                visibility = Visibility::Private;
            }
        }
        if let Some(h) = &host {
            // The host decides the default branch; privacy follows it unless asked otherwise.
            if let Some(b) = &h.default_branch {
                default_branch = names::branch(b).map_err(Error::Invalid)?;
            }
            if h.private && s("visibility").is_none() {
                visibility = Visibility::Private;
            }
        }
        let source = match (&github, &host) {
            (Some(_), _) => "github",
            (_, Some(h)) => h.kind.as_str(),
            _ => "native",
        };
        let t = now();
        let row = RepoRow {
            id: new_id("repo"),
            owner_id: owner.id.clone(),
            owner: owner.name.clone(),
            owner_kind: owner.kind,
            name,
            description: s("description").map(|d| d.trim().chars().take(350).collect::<String>()).filter(|d| !d.is_empty()),
            visibility,
            source: source.into(),
            default_branch,
            land_policy: LandPolicy::PostMerge,
            required_checks: Vec::new(),
            land_methods: vec!["rebase".into(), "squash".into()],
            default_land_method: "rebase".into(),
            github: github.as_ref().map(|g| serde_json::to_value(&g.link).unwrap_or_default()),
            remote: host.as_ref().map(|h| serde_json::to_value(&h.remote).unwrap_or_default()),
            import: (github.is_some() || host.is_some()).then(|| json!({ "state": "importing", "commits": 0, "total": null, "error": null })),
            created_at: t,
            updated_at: t,
            preview_rules: Default::default(),
        };
        self.store.create_repo(&row.id)?;
        match self.db.insert_repo(&row)? {
            crate::db::NameClaim::Claimed => {
                // An import starts with it: its card shows it being made until it's done.
                if row.import.is_some() {
                    self.import_state(&row.id, "importing", None);
                }
            }
            claim => {
                self.store.delete_repo(&row.id).await?;
                return Err(Error::Conflict(match claim {
                    crate::db::NameClaim::Held(held) => old_name_held(&row.full_name(), &held),
                    _ => format!("{} already exists", row.full_name()),
                }));
            }
        }
        if github.is_some() {
            crate::github::connected(self, &row.id);
            self.lookups_changed(&row.owner_id, "github");
        }
        if let Some(h) = host {
            crate::hosts::connected(self, &row, h.login)?;
        }
        Ok(row)
    }

    pub async fn update_repo(&self, caller: &Caller, owner: &str, name: &str, patch: &Value) -> Result<RepoRow> {
        let mut r = self.writable(caller, owner, name)?;
        self.check_manage(caller, &r)?;
        let s = |k: &str| patch.get(k).and_then(Value::as_str);
        // Read before anything is written: a bad topic changes nothing.
        let topics = patch.get("topics").map(crate::stars::topics).transpose()?;
        if let Some(n) = s("name") {
            let n = names::repo(n).map_err(Error::Unprocessable)?;
            if n != r.name {
                match self.db.rename_repo(&r, &n)? {
                    crate::db::NameClaim::Claimed => {}
                    crate::db::NameClaim::Taken => return Err(Error::Conflict(format!("{}/{n} already exists", r.owner))),
                    crate::db::NameClaim::Held(held) => return Err(Error::Conflict(old_name_held(&format!("{}/{n}", r.owner), &held))),
                }
                r.name = n;
                if r.github.is_some() {
                    // The pickers' GitHub repos go by name.
                    self.lookups_changed(&r.owner_id, "github");
                }
            }
        }
        if let Some(d) = patch.get("description") {
            r.description = d.as_str().map(|d| d.trim().chars().take(350).collect::<String>()).filter(|d| !d.is_empty());
        }
        if let Some(v) = s("visibility") {
            r.visibility = match v {
                "public" => Visibility::Public,
                "private" => Visibility::Private,
                _ => return Err(Error::Invalid("visibility must be public or private".into())),
            };
        }
        if let Some(p) = s("land_policy") {
            r.land_policy = LandPolicy::parse(p).ok_or_else(|| Error::Invalid("land_policy must be post_merge or queue".into()))?;
        }
        // How its pull requests may land (GitHub's "Allow squash merging"…), and which by default.
        if let Some(m) = patch.get("land_methods") {
            let list: Vec<String> = serde_json::from_value(m.clone()).map_err(|_| Error::Invalid("land_methods is a list: rebase, squash".into()))?;
            let mut methods: Vec<String> = crate::squash::METHODS.iter().filter(|x| list.iter().any(|l| l == *x)).map(|x| x.to_string()).collect();
            if methods.is_empty() || list.iter().any(|l| !crate::squash::METHODS.contains(&l.as_str())) {
                return Err(Error::Invalid("land_methods is rebase, squash or both".into()));
            }
            methods.dedup();
            r.land_methods = methods;
        }
        if let Some(d) = s("default_land_method") {
            r.default_land_method = d.to_string();
        } else if !r.land_methods.contains(&r.default_land_method) {
            // The default went with its method: the one left.
            r.default_land_method = r.land_methods[0].clone();
        }
        if !r.land_methods.contains(&r.default_land_method) {
            return Err(Error::Invalid(format!("default_land_method is one of land_methods ({})", r.land_methods.join(", "))));
        }
        if let Some(c) = patch.get("required_checks") {
            let list: Vec<String> = serde_json::from_value(c.clone()).map_err(|_| Error::Invalid("required_checks must be a list of names".into()))?;
            r.required_checks = list.into_iter().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
            r.required_checks.dedup();
        }
        if let Some(b) = s("default_branch") {
            r.default_branch = names::branch(b).map_err(Error::Invalid)?;
        }
        self.db.update_repo(&r, topics.as_deref())?;
        if s("visibility").is_some() || s("default_branch").is_some() {
            self.schedule_checkout(&r.id);
        }
        self.repo_by_id(&r.id)
    }

    pub async fn delete_repo(&self, caller: &Caller, owner: &str, name: &str) -> Result<()> {
        let r = self.writable(caller, owner, name)?;
        self.check_manage(caller, &r)?;
        crate::github::forget(self, &r.id);
        if r.github.is_some() {
            self.lookups_changed(&r.owner_id, "github");
        }
        if let Some(i) = &self.ai.index {
            i.remove(&r.id);
        }
        // Previews hold containers and data branches; nothing else would ever stop them.
        let backend = self.previews.read().clone();
        for c in self.db.changes(&r.id, None, usize::MAX)?.into_iter().filter(|c| c.preview.is_some()) {
            if let Some(b) = &backend
                && let Err(e) = b.delete(&r, &c).await
            {
                tracing::warn!(change = %c.id, error = %e, "removing a deleted repo's preview");
            }
            let _ = tokio::fs::remove_dir_all(self.config.home.join("code").join("previews").join(&c.id)).await;
        }
        self.db.delete_repo(&r.id)?;
        // Its releases' files: every object under the repo's own prefix (no other repo's are there).
        if let Err(e) = self.objects.delete_prefix(&crate::releases::assets_prefix(&r.id)).await {
            tracing::warn!(repo = %r.id, error = %e, "removing a deleted repo's release files");
        }
        // Its comments' pictures, the same way.
        if let Err(e) = self.objects.delete_prefix(&crate::attachments::prefix(&r.id)).await {
            tracing::warn!(repo = %r.id, error = %e, "removing a deleted repo's pictures");
        }
        // Its queue worker notices the repo is gone and stops.
        self.unsettle(&r.id);
        self.drop_worktrees(&r.id);
        let runner = self.runner.read().clone();
        if let Some(runner) = runner {
            runner.drop_repo(&r.id).await;
        }
        self.forget_repo_hooks(&r.id)?;
        crate::github::inbox::delete_repo(self, &r.id)?;
        crate::hosts::deleted(self, &r).await?;
        self.store.delete_repo(&r.id).await?;
        // In a cluster: the lease goes too, once this request is done.
        self.retire_repo(&r.id);
        Ok(())
    }

    /// The default branch's head, if anything has landed.
    pub fn head(&self, r: &RepoRow) -> Result<Option<ChangesetId>> {
        Ok(self.store.get_ref(&r.id, &code_store::full_ref(&r.default_branch))?)
    }

    pub fn clone_url(&self, r: &RepoRow) -> String {
        format!("{}/{}.git", self.config.git_url.trim_end_matches('/'), r.full_name())
    }

    pub fn web_url(&self, r: &RepoRow) -> String {
        format!("{}/{}", self.config.web_url.trim_end_matches('/'), r.full_name())
    }

    /// `r` as `caller` sees it. A list of repos goes through [`Code::repo_views`], which reads
    /// their stars and topics once for all of them.
    pub async fn repo_view(&self, caller: &Caller, r: &RepoRow) -> Result<Repo> {
        self.repo_with(r, &self.repo_extras(caller, &[r.id.as_str()])?).await
    }

    pub(crate) async fn repo_with(&self, r: &RepoRow, extras: &crate::stars::Extras) -> Result<Repo> {
        let (stars_count, viewer_starred, topics) = extras.of(&r.id);
        let head = self.head(r)?;
        let (head_git, generation) = match &head {
            Some(h) => (
                Some(self.store.derive_git(&r.id, h)?.0.hex()),
                self.store.meta(&r.id, h)?.map(|m| m.generation).unwrap_or(0),
            ),
            None => (None, 0),
        };
        let (languages, readme, contributors) = match &head {
            Some(h) => {
                let (languages, contributors) = self.repo_summary(r, h).await?;
                ((*languages).clone(), self.readme_path(r, h)?, contributors)
            }
            None => (BTreeMap::new(), None, 0),
        };
        let mut stats = self.repo_stats(r)?;
        stats.contributors = contributors;
        Ok(Repo {
            id: r.id.clone(),
            owner: r.owner.clone(),
            owner_kind: r.owner_kind,
            name: r.name.clone(),
            full_name: r.full_name(),
            description: r.description.clone(),
            visibility: r.visibility,
            source: r.source.clone(),
            default_branch: r.default_branch.clone(),
            head: head.as_ref().map(cs_id),
            head_git,
            generation,
            created_at: r.created_at,
            updated_at: r.updated_at,
            land_policy: r.land_policy,
            required_checks: r.required_checks.clone(),
            land_methods: r.land_methods.clone(),
            default_land_method: r.default_land_method.clone(),
            clone_url: self.clone_url(r),
            web_url: self.web_url(r),
            github: r.github.clone(),
            remote: crate::hosts::remote_view(self, r),
            import: r.import.clone(),
            languages,
            readme,
            stats,
            stars_count,
            viewer_starred,
            topics,
        })
    }

    fn rate(&self, repo_id: &str) -> Result<(u64, f64)> {
        let now_s = now();
        let minutes_today = (now_s % 86_400) / 60 + 1;
        let per_minute = self.store.land_rate(repo_id, minutes_today)?;
        let today: u64 = per_minute.iter().map(|(_, c)| c).sum();
        // The last 60 seconds, from the current (partial) minute and the share of the previous one.
        let last2 = self.store.land_rate(repo_id, 2)?;
        let f = (now_s % 60) as f64 / 60.0;
        let (prev, cur) = (last2.first().map(|x| x.1).unwrap_or(0) as f64, last2.last().map(|x| x.1).unwrap_or(0) as f64);
        Ok((today, (cur + prev * (1.0 - f)) / 60.0))
    }

    pub fn repo_stats(&self, r: &RepoRow) -> Result<RepoStats> {
        let s = self.store.stats(&r.id)?;
        let (merges_today, merges_per_s) = self.rate(&r.id)?;
        Ok(RepoStats {
            merges_today,
            merges_per_s,
            // Waiting for the lander, plus waiting in the merge queue.
            queue_depth: self.store.queue_depth(&r.id) as u64 + self.db.queue_depth(&r.id)?,
            changesets: s.changesets,
            open_changes: self.db.count_changes(&r.id, &["open", "queued", "conflict"])?,
            open_work: self.db.count_work(&r.id, &["open", "claimed", "review"])?,
            contributors: 0,
            merges_daily: self.store.land_daily(&r.id, 30)?.into_iter().map(|(_, c)| c).collect(),
            queue_batch: self.queue_batch_len(&r.id),
        })
    }

    pub fn stats(&self) -> Result<Stats> {
        let mut out = Stats::default();
        for r in self.db.repos(None)? {
            let (today, rate) = self.rate(&r.id)?;
            out.merges_today += today;
            out.merges_per_s += rate;
            out.queue_depth += self.store.queue_depth(&r.id) as u64 + self.db.queue_depth(&r.id)?;
        }
        Ok(out)
    }

    // ── writing and landing ──

    pub(crate) fn signature(&self, caller: &Caller, author: Option<&Value>) -> Signature {
        let (name, email) = match author {
            Some(Value::String(n)) => (Some(n.as_str()), None),
            Some(v) => (v.get("name").and_then(Value::as_str), v.get("email").and_then(Value::as_str)),
            None => (None, None),
        };
        match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(n) => {
                let email = email.map(str::to_string).unwrap_or_else(|| format!("{}@users.roll.sh", n.replace(' ', "-")));
                Signature::now(n, &email)
            }
            _ => match caller.identity() {
                Some(name) if name != "admin" => Signature::now(&name, &format!("{name}@users.roll.sh")),
                _ => Signature::now("roll", "code@roll.sh"),
            },
        }
    }

    /// The changeset a write names, or a new one written from files.
    pub async fn write(&self, r: &RepoRow, caller: &Caller, w: &WriteFiles) -> Result<ChangesetId> {
        self.write_named(r, caller, w, None).await
    }

    /// [`write`](Self::write), for a request with a name (and its body): the same changeset each time it's sent.
    async fn write_named(&self, r: &RepoRow, caller: &Caller, w: &WriteFiles, named: Option<(&str, &Value)>) -> Result<ChangesetId> {
        Code::refuse_lead_code(caller)?;
        if let Some(id) = &w.changeset {
            return Ok(self.store.resolve_or_404(&r.id, id)?);
        }
        let files = w.files.as_ref().ok_or_else(|| Error::Invalid("give a changeset, or files to write".into()))?;
        if files.is_empty() {
            return Err(Error::Invalid("files is empty".into()));
        }
        if files.len() > MAX_WRITE_FILES {
            return Err(Error::Invalid(format!("at most {MAX_WRITE_FILES} files per write")));
        }
        let message = w.message.as_deref().map(str::trim).filter(|m| !m.is_empty()).ok_or_else(|| Error::Invalid("message is required".into()))?;
        let base = match w.base.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(b) => match self.store.resolve(&r.id, b)? {
                Some(cs) => Some(cs),
                // An empty repo: writing on the default branch creates its first changeset.
                None if b == r.default_branch && self.head(r)?.is_none() => None,
                None => return Err(Error::NotFound(format!("revision {b}"))),
            },
            None => self.head(r)?,
        };
        let mut edits = Vec::with_capacity(files.len());
        for (path, f) in files {
            let path = RepoPath::new(path.as_str()).map_err(|e| Error::Invalid(e.to_string()))?;
            let edit = if f.delete {
                Edit::Delete
            } else {
                let content = match (&f.content, &f.content_b64) {
                    (Some(c), None) => Bytes::from(c.clone()),
                    (None, Some(b)) => Bytes::from(
                        base64::engine::general_purpose::STANDARD
                            .decode(b.trim())
                            .map_err(|_| Error::Invalid(format!("{path}: content_b64 isn't base64")))?,
                    ),
                    _ => return Err(Error::Invalid(format!("{path}: give one of content, content_b64 or delete"))),
                };
                if content.len() > MAX_WRITE_FILE {
                    return Err(Error::Invalid(format!("{path}: larger than {} MiB", MAX_WRITE_FILE >> 20)));
                }
                let mode = match f.mode.as_deref() {
                    None | Some("100644") => Mode::Regular,
                    Some("100755") => Mode::Executable,
                    Some("120000") => Mode::Symlink,
                    Some(m) => return Err(Error::Invalid(format!("{path}: mode must be 100644, 100755 or 120000, not {m}"))),
                };
                Edit::Write { content, mode }
            };
            edits.push((path, edit));
        }
        let now = First { base, author: self.signature(caller, w.author.as_ref()) };
        let First { base, author } = match named {
            Some((name, body)) => self.first(r, caller, name, body, now)?,
            None => now,
        };
        let id = self
            .store
            .create_changeset(
                &r.id,
                NewChangeset { base, other_parents: Vec::new(), author, committer: None, message: message.to_string(), edits },
            )
            .await?;
        if let Some(b) = caller.bot() {
            self.note_bot_write(&r.id, &cs_id(&id), &b.bot.id)?;
            self.audit_bot_write(&r.id, &cs_id(&id), &b.bot.id);
        }
        Ok(id)
    }

    /// Land `cs` on `ref_name` (a branch; default: the repo's default branch).
    pub async fn land(&self, r: &RepoRow, ref_name: Option<&str>, cs: ChangesetId, change: Option<&str>) -> Result<LandOutcome> {
        self.land_for(r, ref_name, cs, change, Asker::Other).await
    }

    /// [`land`](Self::land) for a known asker: a push that is sent again is answered with what the first one got.
    pub async fn land_for(&self, r: &RepoRow, ref_name: Option<&str>, cs: ChangesetId, change: Option<&str>, asker: Asker) -> Result<LandOutcome> {
        let branch = match ref_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => names::branch(b).map_err(Error::Invalid)?,
            None => r.default_branch.clone(),
        };
        if let Some(c) = change {
            self.landing_changes.put((r.id.clone(), cs), c.to_string());
        }
        match self.store.land_for(&r.id, &branch, cs, asker).await {
            Ok(l) => {
                // The landing is durable: an error here would tell the caller it didn't happen
                // (git shows "remote rejected", and the retry conflicts with what just landed).
                if let Err(e) = self.db.touch_repo(&r.id) {
                    tracing::warn!(repo = %r.full_name(), error = %e, "landed, but the repo's updated time wasn't written");
                }
                Ok(LandOutcome::Landed(l))
            }
            Err(LandError::Conflict(c)) => Ok(LandOutcome::Conflict(c)),
            Err(LandError::Other(e)) => Err(e.into()),
        }
    }

    /// `POST /land`: write (or name) a changeset and land it; a conflict is [`Error::LandConflict`].
    /// On a queue repo, landing on the default branch queues it instead (`status: "queued"`),
    /// unless an admin asks to `bypass` the queue.
    pub async fn land_api(&self, r: &RepoRow, caller: &Caller, w: &WriteFiles, ref_name: Option<&str>, bypass: bool) -> Result<Value> {
        self.land_named(r, caller, w, ref_name, bypass, None).await
    }

    /// [`land_api`](Self::land_api) for a request with an `Idempotency-Key` (and its body): sent again, it's answered with its landing.
    pub async fn land_named(&self, r: &RepoRow, caller: &Caller, w: &WriteFiles, ref_name: Option<&str>, bypass: bool, named: Option<(&str, &Value)>) -> Result<Value> {
        // (A changeset names itself: a new key for one that was taken back since asks to land it anew.)
        let named = named.filter(|_| w.changeset.is_none());
        let turn = named.map(|(name, _)| self.named_lock(r, name));
        let _turn = match &turn {
            Some(t) => Some(t.lock().await),
            None => None,
        };
        let cs = self.write_named(r, caller, w, named).await?;
        let branch = ref_name.map(str::to_string).unwrap_or_else(|| r.default_branch.clone());
        // Before any rule: they may have changed since it landed.
        if named.is_some()
            && let Some(l) = self.landing_of(r, &branch, &cs)?
        {
            return Ok(landed_json(&l));
        }
        match self.land_written(r, caller, cs, branch, bypass, named.is_some()).await {
            // From here on it may have landed all the same: whoever can ask again hears that they should.
            Err(Error::Unavailable(why)) if named.is_some() => {
                tracing::warn!(repo = %r.id, error = %why, "whether a landing with a key went through isn't known");
                Err(Error::Coded(503, "outcome_unknown", why))
            }
            done => done,
        }
    }

    async fn land_written(&self, r: &RepoRow, caller: &Caller, cs: ChangesetId, branch: String, bypass: bool, named: bool) -> Result<Value> {
        if r.land_policy == LandPolicy::Queue && branch == r.default_branch {
            if !bypass {
                return self.land_via_queue(r, caller, cs, Lane::Normal, None, None).await;
            }
            self.audit_bypass(r, caller, None, &cs, &branch)?;
        } else if branch == r.default_branch {
            // A repo whose rules require reviews takes changes, not direct landings.
            let blockers = self.direct_land_blockers(r, &cs).await?;
            if !blockers.is_empty() {
                if !bypass {
                    let (_, blockers) = self.needs_review_change(r, caller, &cs, blockers).await?;
                    return Err(Error::Blocked(blockers));
                }
                self.audit_review_bypass(r, caller, None, &cs)?;
            }
        }
        let asker = if named { Asker::Named } else { Asker::Other };
        match self.land_for(r, Some(&branch), cs, None, asker).await? {
            LandOutcome::Landed(l) => {
                self.landed_by(self.credit(caller).as_ref(), r, &l);
                Ok(landed_json(&l))
            }
            LandOutcome::Conflict(c) => Err(Error::LandConflict(conflict_json(&c, &branch))),
        }
    }

    // ── changes ──

    /// A change as the API shows it: its repo's name, its place in the queue and what blocks
    /// it (from the repo's settings as last read).
    pub fn change_view(&self, c: Change) -> Result<Change> {
        let Some(r) = self.db.repo_by_id(&c.repo_id)? else { return Ok(c) };
        self.change_seen(&r, c, &Reads::Each)
    }

    /// [`change_view`](Self::change_view) of a list of `r`'s changes, with what their reviews need
    /// read first ([`prepare_review`](Self::prepare_review)).
    pub(crate) async fn changes_view(&self, r: &RepoRow, list: Vec<Change>) -> Result<Vec<Change>> {
        let Some(r) = self.db.repo_by_id(&r.id)? else { return Ok(list) };
        let reads = Reads::Listed(Box::new(Listed::read(self, &r, &list)?));
        self.prepare_reviews(&r, &list, &reads).await;
        list.into_iter().map(|c| self.change_seen(&r, c, &reads)).collect()
    }

    fn change_seen(&self, r: &RepoRow, mut c: Change, reads: &Reads) -> Result<Change> {
        c.repo = r.full_name();
        c.queue = reads.queue(self, &c)?;
        let settings = self.settings_cached(&r.id);
        // One reading of the credentials' validity answers for both, so a check that answers
        // in between never shows in one and not the other.
        let validity = self.unstored_validity(r, &c, reads);
        c.blockers = self.blockers_seen(r, &c, &settings, &validity, reads);
        c.notices = self.env_notices(r, &c, reads);
        c.notices.extend(self.unstored_findings(r, &c, &settings, false, &validity, reads));
        c.notices.extend(crate::hosts::reviews::notices(self, &c, reads));
        c.review = self.review_summary(r, &c, reads);
        c.assignee = match &c.assignee_id {
            Some(id) => reads.assignee(self, r, id)?,
            None => None,
        };
        // How it lands: its own choice while the repo allows it, else the repo's default.
        c.land_method = Some(Self::land_method_of(r, &c));
        c.preview_teardown = crate::github::failed_teardown(self, &c, reads)?;
        Ok(c)
    }

    /// The repo (`owner/name`) a change, review thread or work item is in: what roll's permission
    /// evaluator checks a scoped token's rules against (docs/permissions.md, "Resources").
    pub fn repo_of(&self, kind: &str, id: &str) -> Option<String> {
        self.look_up_repo_of(kind, id).ok().flatten()
    }

    /// [`Code::repo_of`]; `Err`: it couldn't be read, which is never "in none".
    pub fn look_up_repo_of(&self, kind: &str, id: &str) -> Result<Option<String>> {
        // "owner/repo#N" names its repo.
        if let Some((repo, _)) = id.split_once('#') {
            return Ok(Some(repo.to_string()));
        }
        let repo_id = match kind {
            "change" => self.db.change(id)?.map(|c| c.repo_id),
            "thread" => match self.db.thread(id)? {
                Some(t) => self.db.change(&t.change)?.map(|c| c.repo_id),
                None => None,
            },
            "work" => self.db.work(id)?.map(|w| w.repo_id),
            // `GET /v1/code/documents/{id}`: a change or a work item, by its id's prefix.
            "document" if id.starts_with("chg_") => self.db.change(id)?.map(|c| c.repo_id),
            "document" if id.starts_with("wi_") => self.db.work(id)?.map(|w| w.repo_id),
            "document" if id.starts_with("f.") => id.split('.').nth(1).map(str::to_string),
            _ => None,
        };
        let Some(repo_id) = repo_id else { return Ok(None) };
        Ok(self.db.repo_by_id(&repo_id)?.map(|r| format!("{}/{}", r.owner, r.name)))
    }

    /// A repo's default branch, for `owner/name` (a scoped token's push to it is `deploy`).
    pub fn default_branch_of(&self, full_name: &str) -> Result<Option<String>> {
        let Some((owner, name)) = full_name.split_once('/') else { return Ok(None) };
        match self.find_repo(owner, name.trim_end_matches(".git")) {
            Ok(r) => Ok(Some(r.default_branch)),
            Err(e @ (Error::Unavailable(_) | Error::Internal(_))) => Err(e),
            Err(_) => Ok(None),
        }
    }

    /// The git commit at the head of `full_name`'s default branch, when roll itself put it there
    /// (docs/mcp.md, "A service's own deploy"): in a repo no host feeds, every move of its default
    /// branch is roll's lander's, after its blockers (a bot's change waits for a person); in one a
    /// host feeds, a push there counts as landed history (docs/code/hosts.md), so only a change
    /// roll landed counts. `branch` is what the deploy follows (none: the default). `Err`: why not.
    /// (Not the land log alone: a host's push is in it too, and it keeps a week.)
    pub fn roll_landed_head(&self, full_name: &str, branch: Option<&str>) -> std::result::Result<String, String> {
        let (owner, name) = full_name.split_once('/').ok_or_else(|| format!("{full_name} isn't owner/name"))?;
        let r = self.find_repo(owner, name.trim_end_matches(".git")).map_err(|_| format!("{full_name} isn't a roll code repo"))?;
        if branch.is_some_and(|b| b != r.default_branch) {
            return Err(format!("it follows {}, not {full_name}'s default branch", branch.unwrap_or_default()));
        }
        let head = self.store.get_ref(&r.id, &code_store::full_ref(&r.default_branch)).map_err(|e| e.to_string())?.ok_or_else(|| format!("nothing has landed on {full_name} yet"))?;
        if let Some(host) = crate::hosts::remote_view(self, &r) {
            use code_sql::OptionalExtension;
            let landed: Option<String> = self
                .db
                .sql()
                .query_row("SELECT id FROM changes WHERE repo_id = ? AND landed_as = ? AND state = 'landed' LIMIT 1", code_sql::params![r.id, crate::cs_id(&head)], |x| x.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            if landed.is_none() {
                return Err(format!("{full_name}'s {} came from {} (a push there), not from a change roll landed", r.default_branch, host.kind.display()));
            }
        }
        let (commit, _) = self.store.derive_git(&r.id, &head).map_err(|e| e.to_string())?;
        Ok(commit.to_string())
    }

    /// Where what's written to a repo (`owner/name`) goes beyond the people who may read it in
    /// roll code, in words, when it does ([`Code::sends_out`]): both flow guards count a write to
    /// it as sending data out (roll-access through rolld's `public-repo` resolver).
    pub fn repo_sends_out(&self, full_name: &str) -> Option<String> {
        if full_name == UNREAD_REPO {
            return Some(full_name.into());
        }
        let (owner, name) = full_name.split_once('/')?;
        match self.find_repo(owner, name) {
            Ok(r) => self.sends_out(&r),
            Err(Error::NotFound(_) | Error::Moved(_)) => None,
            // (What can't be checked counts, as it does for a bucket.)
            Err(_) => Some(format!("{full_name}, which roll couldn't check")),
        }
    }

    /// Where what's written to repo `r` goes beyond the people who may read it in roll code, for
    /// the flow guard only (docs/mcp.md, "Flow guard"): anyone, when it's public; or out of roll,
    /// when it mirrors to GitHub or another host, or roll apps deploys it where anyone reads it on
    /// each push ([`crate::DeploysFrom`]). Reading such a private repo is still reading private data.
    pub fn sends_out(&self, r: &RepoRow) -> Option<String> {
        let full = r.full_name();
        if Self::is_public(r) {
            return Some(format!("public repo {full}"));
        }
        if let Some(l) = crate::github::link_of(r).filter(|l| l.connected) {
            return Some(format!("{full}, which mirrors to GitHub ({})", l.full_name()));
        }
        if let Some(m) = crate::hosts::remote_of(r).filter(|m| m.connected) {
            return Some(format!("{full}, which mirrors to {}", m.web_url));
        }
        let deployed = self.deploys_from.get().and_then(|f| f(&full))?;
        Some(format!("{full}, which {deployed}"))
    }

    /// What deploys repos where anyone reads them (rolld: roll apps), for [`Code::sends_out`].
    pub fn set_deploys_from(&self, f: crate::DeploysFrom) {
        let _ = self.deploys_from.set(f);
    }

    /// The repo (`owner/name`) of a bot session's change or issue: what's said in the session is
    /// anyone's to read when that repo is public (both flow guards count it as a write there).
    pub fn bot_session_repo(&self, id: &str) -> Option<String> {
        let found = || -> Result<Option<String>> {
            let repo: Option<Option<String>> = code_sql::OptionalExtension::optional(self.db.sql().query_row("SELECT repo_id FROM bot_sessions WHERE id = ? AND subject_kind != 'chat'", [id], |r| r.get(0)))?;
            Ok(repo.flatten().map(|id| self.db.repo_by_id(&id)).transpose()?.flatten().map(|r| r.full_name()))
        };
        found().unwrap_or_else(|_| Some(UNREAD_REPO.into()))
    }

    /// Whether a bot (`owner/handle`) is public: what anyone reads of it
    /// (`roll_auth::mcp::PUBLIC_BOT_FIELDS`) is on public pages.
    pub fn bot_is_public(&self, full_name: &str) -> bool {
        let Some((owner, handle)) = full_name.split_once('/') else { return false };
        // (One that can't be looked up counts.)
        match self.owner_or_404(owner).and_then(|o| Ok(crate::bots::bot_by_handle(self.db.sql(), &o.id, handle)?)) {
            Ok(b) => b.is_some_and(|b| b.visibility == "public"),
            Err(e) => !matches!(e, Error::NotFound(_)),
        }
    }

    pub fn change_or_404(&self, id: &str) -> Result<Change> {
        let c = self.db.change(id)?.ok_or_else(|| Error::NotFound(format!("change {id}")))?;
        self.change_view(c)
    }

    /// `c` (`r`'s) as `caller` sees it: why its preview or its teardown failed holds what the app
    /// printed and may name what roll.toml does, so only who can write to the repo reads it. In a
    /// public repo nobody else reads its errors' text or its schema changes' values either.
    pub(crate) fn seen_by(&self, caller: &Caller, r: &RepoRow, mut c: Change) -> Change {
        if (c.preview.is_some() || c.preview_teardown.is_some()) && self.check_write(caller, r).is_err() {
            if let Some(p) = c.preview.as_mut() {
                p.hide_from_reader(r.visibility == Visibility::Public);
            }
            if let Some(said) = c.preview_teardown.as_mut() {
                *said = WHY_IS_FOR_WRITERS.into();
            }
        }
        c
    }

    /// A change and its repo, if the caller can read the repo.
    pub fn readable_change(&self, caller: &Caller, id: &str) -> Result<(RepoRow, Change)> {
        let c = self.change_or_404(id)?;
        let r = self.repo_by_id(&c.repo_id)?;
        if !Self::can_read(caller, &r) {
            return Err(Error::NotFound(format!("change {id}")));
        }
        let c = self.seen_by(caller, &r, c);
        Ok((r, c))
    }

    pub fn writable_change(&self, caller: &Caller, id: &str) -> Result<(RepoRow, Change)> {
        let (r, c) = self.readable_change(caller, id)?;
        self.check_write(caller, &r)?;
        Ok((r, c))
    }

    pub(crate) fn emit_change(&self, c: &Change) {
        self.emit(&c.repo_id, "change", serde_json::to_value(c).unwrap_or_default());
        // What it waits for may have come (a check, a review, a push): auto-land tries again.
        self.kick_auto_land(c);
    }

    /// [`Code::emit_change`] for a change whose state change promised the event (see
    /// [`webhooks::Promises`]).
    pub(crate) fn emit_change_kept(&self, promised: &mut webhooks::Promises, c: &Change) {
        self.emit_kept(promised, &c.repo_id, "change", serde_json::to_value(c).unwrap_or_default());
        // A check reported or finished, a reopen: auto-land tries again.
        self.kick_auto_land(c);
    }

    pub(crate) fn emit_work(&self, w: &WorkItem) {
        self.emit(&w.repo_id, "work", serde_json::to_value(w).unwrap_or_default());
        if matches!(w.state, WorkState::Done | WorkState::Closed)
            && let Err(e) = self.blocker_finished(&w.id)
        {
            tracing::warn!(work = %w.id, error = %e, "bots: waking the issues that waited for this one");
        }
    }

    /// Where a change's head left the default branch: its merge base, so a branch with several
    /// commits (or a revision stacked on the last one, like an applied suggestion) keeps the base
    /// it diverged from instead of its previous head. With no common history (or a head already
    /// on the default branch), the head's first parent. A change `into` another branch (a host's
    /// merge request there, [`Change::base_branch`]) left that branch instead, as roll has it:
    /// a stack's upper change is its own commits, not the ones under it. A branch roll doesn't
    /// have (its push not ingested yet) counts as the default branch until the merge request is
    /// read again ([`Code::follow_base`]).
    fn base_of(&self, r: &RepoRow, cs: &ChangesetId, into: Option<&str>) -> Result<String> {
        let m = self.store.meta(&r.id, cs)?.ok_or_else(|| Error::NotFound(format!("changeset {cs:?}")))?;
        let parent = m.cs.parents.first().map(cs_id).unwrap_or_default();
        // Always a branch: a host's branch named `refs/…` never reads one of roll's own refs.
        let left = match into.map(|b| self.store.get_ref(&r.id, &format!("refs/heads/{b}"))).transpose()?.flatten() {
            Some(tip) => self.merge_base_with(r, &tip, cs)?.id(),
            None => self.merge_base(r, cs)?,
        };
        Ok(match left {
            Some(mb) if mb != *cs => cs_id(&mb),
            _ => parent,
        })
    }

    /// A change follows its host's merge request to the branch it's into now (`None`: the
    /// default branch): the same change, its base where its head left that branch, a line on
    /// its timeline when the branch changed. One that was waiting in the merge queue leaves it
    /// when it's no longer into the default branch (roll lands there only). Whether anything
    /// changed. One into the default branch that stays there is left as it is (its base moves
    /// with its pushes only, as it always did); one into another branch has its base read again,
    /// so a base branch roll didn't have when the change was made counts once it does. `said`:
    /// whether a move goes on its timeline (not when a merge request adopts the change a pushed
    /// branch made, which was never said to be into anything).
    pub(crate) fn follow_base(&self, r: &RepoRow, c: &Change, into: Option<&str>, said: bool) -> Result<bool> {
        if c.base_branch.as_deref() == into && (into.is_none() || matches!(c.state, ChangeState::Landed | ChangeState::Closed)) {
            return Ok(false);
        }
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let base = self.base_of(r, &head, into)?;
        if !self.db.set_change_base(&c.id, into, &base, said.then_some(r.default_branch.as_str()))? {
            return Ok(false);
        }
        if into.is_some() && c.state == ChangeState::Queued {
            self.queued_change_moved(r, c, false)?;
            self.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
        }
        Ok(true)
    }

    pub async fn create_change(&self, r: &RepoRow, caller: &Caller, input: &Value, branch: Option<&str>) -> Result<Change> {
        self.create_change_as(r, caller, input, branch, true).await
    }

    /// [`create_change`](Self::create_change), for a change that may come from someone without
    /// write access (`trusted: false`, a pull request from a fork).
    pub async fn create_change_as(&self, r: &RepoRow, caller: &Caller, input: &Value, branch: Option<&str>, trusted: bool) -> Result<Change> {
        self.create_change_with(r, caller, input, branch, Made { trusted, ..Made::default() }).await
    }

    /// [`create_change_as`](Self::create_change_as) with how it's made besides what its input
    /// says ([`Made`]).
    pub(crate) async fn create_change_with(&self, r: &RepoRow, caller: &Caller, input: &Value, branch: Option<&str>, made: Made<'_>) -> Result<Change> {
        let Made { trusted, start_work, into } = made;
        Code::refuse_lead_code(caller)?;
        let w: WriteFiles = serde_json::from_value(input.clone()).map_err(|e| Error::Invalid(e.to_string()))?;
        let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim);
        let title = s("title").filter(|t| !t.is_empty()).map(str::to_string).or_else(|| w.message.as_deref().map(|m| m.lines().next().unwrap_or("").trim().to_string())).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("title is required".into()))?;
        let work = match s("work_item").filter(|w| !w.is_empty()) {
            Some(id) => {
                let wi = self.db.work(id)?.filter(|wi| wi.repo_id == r.id).ok_or_else(|| Error::NotFound(format!("work item {id}")))?;
                Some(wi)
            }
            None => None,
        };
        let cs = self.write(r, caller, &w).await?;
        let author = s("author")
            .or_else(|| input.get("author").and_then(|a| a.get("name")).and_then(Value::as_str).map(str::trim))
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            // A change is by whoever wrote its head changeset, not by the token that sent it: a
            // pushed branch has its commit's author, an API write the author it gave (or "roll").
            .or_else(|| self.store.info(&r.id, &cs).ok().flatten().map(|i| i.author.name()).filter(|n| !n.is_empty()))
            .or_else(|| caller.identity())
            .unwrap_or_else(|| "anonymous".into());
        let id = new_id("chg");
        let base = self.base_of(r, &cs, into)?;
        let draft = match input.get("draft") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(Error::Invalid("draft must be true or false".into())),
        };
        // An untrusted change's head is its author's (MCP's lockdown).
        if !trusted {
            self.db.mark_outside(&r.id, &[cs_id(&cs)])?;
        }
        let mut promised = self.db.insert_change(
            &id,
            &r.id,
            &NewChange {
                title: &title.chars().take(300).collect::<String>(),
                body: s("body").unwrap_or(""),
                author: &author,
                base: &base,
                head: &cs_id(&cs),
                work_item: work.as_ref().map(|w| w.id.as_str()),
                branch,
                base_branch: into,
                trusted,
                draft,
                opened_by: crate::inbox::person(self, caller)?.as_deref(),
                announced_by: caller.bot().map(|b| b.bot.id.as_str()),
            },
        )?;
        if let Some(b) = caller.bot() {
            let number = self.db.change(&id)?.map(|c| c.number);
            crate::bots::assistant::audit_repo(self, &b.bot.id, &r.id, b.principal.as_deref(), "change_opened", json!({ "repo": r.full_name(), "change": number }));
        }
        if let Some(mut wi) = work
            && start_work
            && matches!(wi.state, WorkState::Open | WorkState::Claimed)
        {
            wi.state = WorkState::Review;
            wi.lease_until = None;
            self.db.update_work(&wi)?;
            if let Some(wi) = self.db.work(&wi.id)? {
                self.emit_work(&self.work_view(wi)?);
            }
        }
        let c = self.change_or_404(&id)?;
        self.emit_change_kept(&mut promised, &c);
        self.review_change_event(r, &c, "change.opened");
        Ok(c)
    }

    pub async fn revise_change(&self, r: &RepoRow, caller: &Caller, c: &Change, input: &Value) -> Result<Change> {
        self.revise_change_by(r, caller, c, input, None).await
    }

    /// [`Code::revise_change`] with who pushed it when the caller isn't them (a git push writes as
    /// the server); without, the caller's credit.
    pub async fn revise_change_by(&self, r: &RepoRow, caller: &Caller, c: &Change, input: &Value, credit: Option<&crate::profile::Credit>) -> Result<Change> {
        self.revise_change_from(r, caller, c, input, credit, false).await
    }

    /// [`Code::revise_change_by`]; with `from_head`, only while the change is still at `c.head`
    /// (a 409 when a push moved it meanwhile: Update branch built on that head).
    async fn revise_change_from(&self, r: &RepoRow, caller: &Caller, c: &Change, input: &Value, credit: Option<&crate::profile::Credit>, from_head: bool) -> Result<Change> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
        }
        let w: WriteFiles = serde_json::from_value(input.clone()).map_err(|e| Error::Invalid(e.to_string()))?;
        let cs = self.write(r, caller, &w).await?;
        if !c.trusted {
            self.db.mark_outside(&r.id, &[cs_id(&cs)])?;
        }
        let by = credit.cloned().or_else(|| self.credit(caller)).map(|c| c.stored());
        if !self.db.revise_change_from(&c.id, from_head.then_some(c.head.as_str()), &self.base_of(r, &cs, c.base_branch.as_deref())?, &cs_id(&cs), by.as_deref())? {
            return Err(Error::Conflict("it moved meanwhile (a push): update it again".into()));
        }
        // A queued change stays queued, but whatever batch it was in tested the old head.
        self.queued_change_moved(r, c, true)?;
        let c = self.change_or_404(&c.id)?;
        // Review threads follow their lines to the new revision (or become outdated).
        if let Err(e) = self.carry_threads(r, &c).await {
            tracing::warn!(change = %c.id, error = %e, "carrying review threads to a new revision");
        }
        let c = self.change_or_404(&c.id)?;
        self.emit_change(&c);
        self.review_change_event(r, &c, "change.revised");
        Ok(c)
    }

    /// `PATCH /changes/{id}`: title, body, draft, work_item. Marking a queued change draft
    /// dequeues it. `work_item` links the change to a work item of its repo as if it had been
    /// opened with it (the item moves to `review`, and is done when the change lands).
    pub fn update_change(&self, r: &RepoRow, c: &Change, patch: &Value) -> Result<Change> {
        self.update_change_by(r, c, patch, None)
    }

    /// [`Code::update_change`], its title, draft and labels' changes kept on the change's timeline
    /// as `by`'s (a person's owner id).
    pub fn update_change_by(&self, r: &RepoRow, c: &Change, patch: &Value, by: Option<&str>) -> Result<Change> {
        let title = match patch.get("title") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) if !t.trim().is_empty() => Some(t.trim().chars().take(300).collect::<String>()),
            Some(_) => return Err(Error::Invalid("title must be a non-empty string".into())),
        };
        let body = match patch.get("body") {
            None | Some(Value::Null) => None,
            Some(Value::String(b)) => Some(b.clone()),
            Some(_) => return Err(Error::Invalid("body must be a string".into())),
        };
        let draft = match patch.get("draft") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(d)) => Some(*d),
            Some(_) => return Err(Error::Invalid("draft must be true or false".into())),
        };
        let labels = patch.get("labels").filter(|v| !v.is_null()).map(|v| Self::labels(Some(v))).transpose()?;
        // The person who answers for it (GitHub's assignee): someone who reads the repo, or nobody.
        let assignee: Option<Option<String>> = match patch.get("assignee") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(name)) => {
                let name = name.trim().trim_start_matches('@');
                let o = self.db.owner(name)?.filter(|o| o.kind == OwnerKind::User).ok_or_else(|| Error::Invalid(format!("assignee {name:?} isn't a person")))?;
                if !self.person_caller(&o.id)?.is_some_and(|p| Code::can_read(&p, r)) {
                    return Err(Error::Invalid(format!("@{} can't see {}", o.name, r.full_name())));
                }
                Some(Some(o.id))
            }
            Some(_) => return Err(Error::Invalid("assignee is a person's name, or null".into())),
        };
        if labels.as_ref().is_some_and(|l| l.len() > 20) {
            return Err(Error::Invalid("labels: at most 20".into()));
        }
        let work = match patch.get("work_item") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.trim().is_empty() => {
                let id = id.trim();
                let wi = self.db.work(id)?.filter(|wi| wi.repo_id == r.id).ok_or_else(|| Error::NotFound(format!("work item {id}")))?;
                if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
                    return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
                }
                Some(wi)
            }
            Some(_) => return Err(Error::Invalid("work_item must be a work item id (wi_…)".into())),
        };
        if let Some(wi) = &work
            && !self.db.link_work(&c.id, &wi.id)?
        {
            return Err(Error::Conflict(format!("change {} does another work item", c.number)));
        }
        self.db.update_change_meta(&c.id, title.as_deref(), body.as_deref(), draft, labels.as_deref(), by)?;
        if let Some(to) = assignee.filter(|a| *a != c.assignee_id) {
            // The assignment, its timeline event and the assignee's inbox row in one write: a crash
            // never leaves one without the others.
            self.db.sql().write(|x| {
                x.execute("UPDATE changes SET assignee = ?, updated_at = ? WHERE id = ?", code_sql::params![to, crate::db::now(), c.id])?;
                let name = |id: &Option<String>| -> code_sql::Result<Option<String>> {
                    match id {
                        Some(id) => Ok(x.query("SELECT name FROM owners WHERE id = ?", [id.as_str()], |r| r.get::<_, String>(0))?.into_iter().next()),
                        None => Ok(None),
                    }
                };
                let event = match &to {
                    Some(_) => ("assigned", json!({ "to": name(&to)? })),
                    None => ("unassigned", json!({ "from": name(&c.assignee_id)? })),
                };
                crate::db::change_events_in(x, &c.id, &[event], by)?;
                // Given it by someone else: their inbox says so (by roll for a token that's no person's).
                if let Some(to) = &to
                    && Some(to.as_str()) != by
                {
                    crate::inbox::put(x, to, "assigned", "change", &c.id, &r.id, by.unwrap_or("roll"), None)?;
                }
                Ok::<_, Error>(())
            })?;
        }
        if draft == Some(true) && c.state == ChangeState::Queued {
            self.queued_change_moved(r, c, false)?;
            self.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
        }
        let ready = draft == Some(false) && c.draft;
        let was = c;
        let c = self.change_or_404(&c.id)?;
        self.db.add_change_events(&c.id, &meta_events(was, &c), by)?;
        self.emit_change(&c);
        if let Some(wi) = work
            && let Some(wi) = self.db.work(&wi.id)?
        {
            self.emit_work(&self.work_view(wi)?);
        }
        if ready {
            // Marked ready: roll reviews it now if it skips drafts.
            self.ai_on_change(r, &c);
        }
        Ok(c)
    }

    /// A writer vouches for an untrusted change's current head: its checks and preview run, and
    /// it can be queued. A new revision needs approving again.
    pub fn approve_run(&self, r: &RepoRow, caller: &Caller, c: &Change) -> Result<Change> {
        // Letting a fork's code run with the repo's data is the owner's call, not an agent's.
        self.check_manage(caller, r)?;
        if !self.approve_run_as(r, c, &c.head, &caller.identity().unwrap_or_default(), "roll")? {
            return Err(Error::Conflict(format!("change {} moved to another head; approve that one", c.number)));
        }
        self.change_or_404(&c.id)
    }

    /// `actor` (checked by the caller: a manager of the repo in roll, or someone its host vouches
    /// can push, as `<host>:<login>`) approves running `head`, which they looked at, of `c`; `via`
    /// is where (`roll`, `github check run`, `<host> comment`), for the audit. `false`, approving
    /// nothing, when the change moved on to another head.
    pub(crate) fn approve_run_as(&self, r: &RepoRow, c: &Change, head: &str, actor: &str, via: &str) -> Result<bool> {
        if !self.db.approve_run(&c.id, head)? {
            return Ok(false);
        }
        self.db.audit(&r.id, actor, "approve_run", &json!({ "change": c.id, "head": head, "via": via }))?;
        self.emit_change(&self.change_or_404(&c.id)?);
        Ok(true)
    }

    /// `by`: the person closing it, if one is (an API call, a deleted branch's pusher).
    pub fn close_change(&self, c: &Change, by: Option<&str>) -> Result<Change> {
        if c.state == ChangeState::Landed {
            return Err(Error::Conflict(format!("change {} already landed", c.number)));
        }
        // Closed already: as it is (who closed it, and when, stay).
        if c.state == ChangeState::Closed {
            return Ok(c.clone());
        }
        if let Some(r) = self.db.repo_by_id(&c.repo_id)? {
            self.queued_change_moved(&r, c, false)?;
        }
        let mut promised = self.db.set_change_state_promised(&c.id, ChangeState::Closed, None, None, by)?;
        self.db.add_change_events(&c.id, &[("closed", json!({}))], by)?;
        // Closing turns auto-land off (as GitHub's auto-merge): a reopen waits for a person again.
        if let Some(on_by) = &c.auto_land_by {
            self.db.set_auto_land(&c.id, None)?;
            self.db.add_change_events(&c.id, &[("auto_land", json!({ "on": false, "reason": "closed" }))], None)?;
            // Someone else closed it: the person waiting on it hears.
            if by != Some(on_by.as_str()) {
                self.db.write(|db| crate::inbox::auto_land(db, on_by, &c.id, &c.repo_id))?;
            }
        }
        let c = self.change_or_404(&c.id)?;
        self.emit_change_kept(&mut promised, &c);
        Ok(c)
    }

    /// Reopen a closed change (GitHub's Reopen): open again at its head, its revisions and threads as
    /// they were. Refused when it isn't closed (a landed change stays landed) and when its branch
    /// has another open change, which has the branch's pushes now.
    pub fn reopen_change(&self, c: &Change, by: Option<&str>) -> Result<Change> {
        if c.state != ChangeState::Closed {
            return Err(Error::Conflict(format!("change {} isn't closed", c.number)));
        }
        // A host's pull request is open or closed on the host: the next sync would close it again.
        if c.github_pr.is_some() || c.origin.is_some() {
            return Err(Error::Conflict("it's the host's pull request: reopen it there".into()));
        }
        // Its branch where it was when it closed: a branch that's gone, or that moved on (a push
        // that opened another change since), would reopen it at a head the branch no longer has.
        if let Some(branch) = &c.branch {
            match self.store.get_ref(&c.repo_id, &format!("refs/heads/{branch}"))? {
                None => return Err(Error::Conflict(format!("its branch {branch} is gone: push it again to open a pull request"))),
                Some(at) if cs_id(&at) != c.head => return Err(Error::Conflict(format!("{branch} has moved on since it closed: its new pushes are another pull request's"))),
                Some(_) => {}
            }
        }
        let mut promised = self.db.reopen_change(&c.id)?.map_err(Error::Conflict)?;
        self.db.add_change_events(&c.id, &[("reopened", json!({}))], by)?;
        let c = self.change_or_404(&c.id)?;
        self.emit_change_kept(&mut promised, &c);
        Ok(c)
    }

    /// GitHub's "Update branch" (with rebase): the change's own changesets replayed onto the default
    /// branch's head as its next revision, each file merged 3-way as the lander merges, authors
    /// and messages kept (`Store::rebase_onto`). Linear, so it lands as any change does. Its pushed
    /// branch moves there too (from the head it had: a push meanwhile wins), as a `push`. A
    /// conflict changes nothing and names its files (rebase on a machine).
    pub async fn update_branch(&self, r: &RepoRow, caller: &Caller, c: &Change) -> Result<Change> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
        }
        // A host's pull request takes its commits from the host, and so does a branch of a repo a
        // host keeps (its next push there would no longer follow): update it there.
        if c.github_pr.is_some() || c.origin.is_some() || (c.branch.is_some() && r.remote.is_some()) {
            return Err(Error::Conflict("its branch follows the host: update it there".into()));
        }
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let main = self.head(r)?.ok_or_else(|| Error::Conflict(format!("{} has no changesets yet", r.default_branch)))?;
        let base = match self.merge_base_with(r, &main, &head)? {
            crate::review::MergeBase::At(b) => b,
            crate::review::MergeBase::Unrelated => return Err(Error::Conflict(format!("it shares no history with {}", r.default_branch))),
            crate::review::MergeBase::TooFar => return Err(Error::Conflict(format!("it's too far from {} to find where it left: rebase on a machine", r.default_branch))),
        };
        if base == head {
            return Err(Error::Conflict(format!("its changes are on {} already", r.default_branch)));
        }
        if base == main {
            return Err(Error::Conflict(format!("it has everything on {} already", r.default_branch)));
        }
        let rebased = match self.store.rebase_onto(&r.id, &head, &base, &main, &self.signature(caller, None)).await {
            Ok(Ok(cs)) => cs,
            Ok(Err(code_store::RebaseStop::Conflict(paths))) => {
                let shown: Vec<&str> = paths.iter().take(20).map(String::as_str).collect();
                let more = if paths.len() > shown.len() { format!(" and {} more", paths.len() - shown.len()) } else { String::new() };
                return Err(Error::Conflict(format!("{} and it both changed {}{more}: rebase on a machine", r.default_branch, shown.join(", "))));
            }
            // What it can't replay here is said; anything else (storage) is the server's.
            Ok(Err(code_store::RebaseStop::Merge(id))) => return Err(Error::Unprocessable(format!("{id} is a merge: update it on a machine"))),
            Ok(Err(code_store::RebaseStop::TooLong)) => return Err(Error::Unprocessable(format!("more than {} changesets to replay: update it on a machine", code_store::REBASE_MAX))),
            Err(e) => return Err(Error::Internal(e)),
        };
        // The revision first: a crash before the branch moves leaves the change rebased and its
        // branch where it was, which its next push revises again (never a branch ahead of it).
        let c2 = self.revise_change_from(r, caller, c, &json!({ "changeset": cs_id(&rebased) }), None, true).await?;
        if let Some(branch) = &c.branch {
            let name = format!("refs/heads/{branch}");
            if self.store.get_ref(&r.id, &name)? == Some(head) {
                let moved = self.store.update_ref(&r.id, &name, code_store::Expect::Is(head), Some(rebased)).await.is_ok();
                if moved {
                    let hex = |cs: &ChangesetId| self.store.derive_git(&r.id, cs).ok().map(|(c, _)| c.hex());
                    self.emit(&r.id, "push", json!({ "ref": name, "before": hex(&head), "after": hex(&rebased), "pusher": caller.identity(), "accepted": true, "reason": null }));
                }
            }
        }
        Ok(c2)
    }

    /// Land a change on the default branch. Returns the land body; a conflict is
    /// [`Error::LandConflict`] (and the change records it). On a queue repo the change is
    /// queued instead (`status: "queued"`), unless an admin asks to `bypass` the queue.
    pub async fn land_change(&self, r: &RepoRow, caller: &Caller, c: &Change, bypass: bool, lane: Lane) -> Result<Value> {
        match c.state {
            ChangeState::Landed => return Err(Error::Conflict(format!("change {} already landed", c.number))),
            ChangeState::Closed => return Err(Error::Conflict(format!("change {} is closed", c.number))),
            _ => {}
        }
        // Into another branch than the default one: its host's to merge. No bypass lands it on
        // the default branch, which it was never for.
        if let Some(b) = c.into_blocker(r) {
            return Err(Error::Blocked(vec![b]));
        }
        if r.land_policy == LandPolicy::Queue && !bypass {
            return self.enqueue(r, c, lane, caller).await;
        }
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        if r.land_policy == LandPolicy::Queue {
            self.audit_bypass(r, caller, Some(&c.id), &head, &r.default_branch)?;
            // It may have been waiting in the queue.
            self.db.remove_entry(&c.id)?;
        } else {
            // A writer landing it directly vouches for it (untrusted) and doesn't wait for checks.
            // Review rules still apply, unless an admin bypasses them (audited).
            let settings = self.settings(r).await;
            self.prepare_review(r, c).await;
            let looked = self.prepare_leaks(r, c).await;
            let blockers: Vec<Blocker> =
                self.blockers_after(looked, r, c, &settings).into_iter().filter(|b| b.kind != "untrusted" && b.kind != "checks").collect();
            // An admin may land over reviews, over a `secret_leak` that's a false positive (a
            // value that only looks like a secret's), over a `secret_unstored` (a repo's
            // `roll.toml` blocking credentials roll doesn't hold), while roll secrets can't be asked, and over the project's previews
            // rules (a change with no preview a rule can't pass); each is audited.
            const SECRET: [&str; 3] = ["secret_leak", "secret_unstored", crate::review::UNASKED];
            const STRICT: &str = crate::ci::strict::STRICT;
            let admin_only = |k: &str| k == STRICT || SECRET.contains(&k) || crate::model::PREVIEW_RULES.contains(&k);
            let bypassable = |k: &str| crate::review::REVIEW_BLOCKERS.contains(&k) || admin_only(k);
            let (review, other): (Vec<Blocker>, Vec<Blocker>) = blockers.into_iter().partition(|b| bypassable(&b.kind));
            if !other.is_empty() || (!review.is_empty() && !bypass) {
                return Err(Error::Blocked(other.into_iter().chain(review).collect()));
            }
            if review.iter().any(|b| SECRET.contains(&b.kind.as_str())) && *caller != Caller::Admin {
                return Err(Error::Forbidden("landing a change that adds a secret's value or a credential needs the admin token".into()));
            }
            if review.iter().any(|b| b.kind == STRICT) && *caller != Caller::Admin {
                return Err(Error::Forbidden("landing a protected path before its checks pass needs the admin token".into()));
            }
            if review.iter().any(|b| admin_only(&b.kind)) && *caller != Caller::Admin {
                return Err(Error::Forbidden("landing a change over its project's previews rules needs the admin token".into()));
            }
            let held: Vec<&str> = review.iter().filter(|b| crate::model::PREVIEW_RULES.contains(&b.kind.as_str())).map(|b| b.message.as_str()).collect();
            if !held.is_empty() {
                self.db.audit(&r.id, "admin", "preview_bypass", &json!({ "change": c.id, "changeset": cs_id(&head), "blockers": held }))?;
                tracing::warn!(repo = %r.full_name(), change = %c.id, "landed over its project's previews rules (admin bypass)");
            }
            for kind in SECRET.into_iter().chain([STRICT]) {
                let found: Vec<&str> = review.iter().filter(|b| b.kind == kind).map(|b| b.message.as_str()).collect();
                if !found.is_empty() {
                    self.db.audit(&r.id, "admin", &format!("{kind}_bypass"), &json!({ "change": c.id, "changeset": cs_id(&head), "blockers": found }))?;
                    tracing::warn!(repo = %r.full_name(), change = %c.id, blocker = kind, "landed over a blocker (admin bypass)");
                }
            }
            if review.iter().any(|b| !admin_only(&b.kind)) {
                self.audit_review_bypass(r, caller, Some(&c.id), &head)?;
            }
        }
        // Its commits, or (squashing) its one changeset.
        let tip = self.land_tip(r, c, &self.signature(caller, None)).await?;
        self.db.set_change_state(&c.id, ChangeState::Queued, None, None)?;
        self.emit_change(&self.change_or_404(&c.id)?);
        match self.land(r, None, tip, Some(&c.id)).await {
            Ok(LandOutcome::Landed(l)) => {
                self.landed_by(self.credit(caller).as_ref(), r, &l);
                self.mark_landed(c, &l, crate::inbox::person(self, caller)?.as_deref())?;
                Ok(landed_json(&l))
            }
            Ok(LandOutcome::Conflict(k)) => {
                let info = ConflictInfo {
                    paths: k.paths.iter().map(|p| p.path.as_str().to_string()).collect(),
                    head: k.head.as_ref().map(cs_id).unwrap_or_default(),
                };
                self.db.set_change_state(&c.id, ChangeState::Conflict, None, Some(&info))?;
                self.emit_change(&self.change_or_404(&c.id)?);
                Err(Error::LandConflict(conflict_json(&k, &r.default_branch)))
            }
            Err(e) => {
                self.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
                Err(e)
            }
        }
    }

    pub(crate) fn mark_landed(&self, c: &Change, l: &Landed, by: Option<&str>) -> Result<()> {
        // Already on the branch (pushed there, or with a stack): nothing was added onto anything,
        // and a revert undoes its own head over its base. What landed before as a rebased copy did, onto what was there then.
        let onto = l.previous.as_ref().filter(|_| !l.already || l.changeset != l.source);
        self.mark_landed_as(c, &cs_id(&l.changeset), onto, by)
    }

    /// The change landed as changeset `landed_as`, onto `onto` (the branch's head before it, when
    /// known: what a revert undoes back to): its work item is done.
    pub(crate) fn mark_landed_as(&self, c: &Change, landed_as: &str, onto: Option<&code_store::ChangesetId>, by: Option<&str>) -> Result<()> {
        if let Some(onto) = onto {
            self.db.sql().execute("UPDATE changes SET landed_onto = ? WHERE id = ?", code_sql::params![cs_id(onto), c.id])?;
        }
        let mut promised = self.db.set_change_state_promised(&c.id, ChangeState::Landed, Some(landed_as), None, by)?;
        let c = self.change_or_404(&c.id)?;
        self.emit_change_kept(&mut promised, &c);
        if let Some(wid) = &c.work_item
            && let Some(mut wi) = self.db.work(wid)?
            && !matches!(wi.state, WorkState::Done | WorkState::Closed)
        {
            wi.state = WorkState::Done;
            wi.lease_until = None;
            self.db.update_work(&wi)?;
            if let Some(wi) = self.db.work(wid)? {
                self.emit_work(&self.work_view(wi)?);
            }
        }
        // It landed: an issue it couldn't close says so in the log, never as the landing's error.
        if let Err(e) = self.close_referenced(&c, by) {
            tracing::warn!(change = %c.id, error = %e, "closing the issues a landed change names");
        }
        Ok(())
    }

    pub fn report_check(&self, c: &Change, input: &Value) -> Result<Change> {
        let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
        let name = s("name").ok_or_else(|| Error::Invalid("name is required".into()))?;
        if name.len() > 100 {
            return Err(Error::Invalid("check names are at most 100 characters".into()));
        }
        let status = s("status")
            .and_then(CheckStatus::parse)
            .ok_or_else(|| Error::Invalid("status is one of queued, running, success, failure, cancelled, skipped".into()))?;
        let t = now();
        // `runner` is roll's own: a reported check is never one, so it can't stand for (or erase)
        // what roll's runner decided.
        if s("source") == Some("runner") {
            return Err(Error::Invalid("source \"runner\" is roll's own checks runner's: report as \"external\" (or \"github\")".into()));
        }
        let url = match s("url") {
            Some(u) if crate::model::web_link(u) => Some(u.to_string()),
            Some(_) => return Err(Error::Invalid(crate::model::not_a_link("url"))),
            None => None,
        };
        let check = Check {
            name: name.into(),
            status,
            source: s("source").filter(|v| ["external", "github"].contains(v)).unwrap_or("external").into(),
            url,
            summary: s("summary").map(|v| v.chars().take(4000).collect()),
            started_at: (status != CheckStatus::Queued).then_some(t),
            finished_at: status.finished().then_some(t),
            // Decisions are roll CI's own (`put_check`); a reported check carries none.
            decision: None,
            diagnosis: None,
        };
        // `head`: the changeset the check ran on. Without it the check counts for whatever the
        // change is now, which is fine for a status that doesn't outlive a revision.
        let head = s("head").map(|h| self.store.resolve(&c.repo_id, h).ok().flatten().map(|cs| cs_id(&cs)).unwrap_or_else(|| h.to_string()));
        self.put_check(c, head.as_deref(), &check)
    }

    /// Record a check as roll's runner decided and ran it (its decision kept), while the change
    /// is still at `head`: a conflict otherwise.
    pub fn put_check(&self, c: &Change, head: Option<&str>, check: &Check) -> Result<Change> {
        self.put_checks(&c.id, head, std::slice::from_ref(check))?
            .ok_or_else(|| Error::Conflict(format!("change {} moved past {}; report the check for its current head", c.number, head.unwrap_or_default())))
    }

    /// [`Code::put_check`] for several at once, of one source: one write, a `check` event each and
    /// one `change` event. `None` when the change moved on.
    pub fn put_checks(&self, change_id: &str, head: Option<&str>, checks: &[Check]) -> Result<Option<Change>> {
        let t = now();
        let mut checks = checks.to_vec();
        for check in &mut checks {
            if check.status != CheckStatus::Queued && check.started_at.is_none() {
                check.started_at = Some(t);
            }
            if check.status.finished() && check.finished_at.is_none() {
                check.finished_at = Some(t);
            }
            if let Some(s) = &check.summary
                && s.chars().count() > 4000
            {
                check.summary = Some(s.chars().take(4000).collect());
            }
        }
        let Some((mut promised, wake, kept)) = self.db.upsert_checks(change_id, head, &checks)? else { return Ok(None) };
        let c = self.change_or_404(change_id)?;
        for check in checks {
            let check = c.checks.iter().find(|k| k.name == check.name && k.source == check.source).cloned().unwrap_or(check);
            self.emit_kept(&mut promised, &c.repo_id, "check", json!({ "change": c.id, "check": check }));
        }
        self.emit_change_kept(&mut promised, &c);
        crate::bots::comments::emit_comments(self, &mut promised, kept);
        for o in wake {
            self.wake_automations(&o);
        }
        self.kick_deliveries();
        Ok(Some(c))
    }

    pub async fn create_preview(&self, r: &RepoRow, c: &Change) -> Result<Change> {
        let Some(backend) = self.previews.read().clone() else {
            return Err(Error::Unprocessable("previews aren't available on this server".into()));
        };
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        // A pooled work tree, leased only while the backend reads it.
        let tree = self.checkout(&r.id, &head).await?;
        let preview = backend.create(r, c, tree.path()).await?;
        drop(tree);
        self.report_environment(&c.id, Some(&preview))?;
        let c = self.change_or_404(&c.id)?;
        self.emit_change(&c);
        Ok(c)
    }

    /// roll previews (docs/previews.md): set the change's preview to its environment's summary,
    /// or clear it (`None`), and tell the feed, webhooks and GitHub with a `preview` event
    /// promised in the same write. Nothing happens when it's unchanged, so it's cheap to repeat.
    pub fn report_environment(&self, change_id: &str, preview: Option<&Preview>) -> Result<()> {
        self.report_environment_with(change_id, preview, None)
    }

    /// The change's preview environment went, and its teardown (roll previews' `teardown`) failed
    /// with `teardown`: the pull request's comment and the `preview` event say so.
    pub fn report_environment_gone(&self, change_id: &str, teardown: Option<&str>) -> Result<()> {
        self.report_environment_with(change_id, None, teardown)
    }

    /// roll previews: project `project`'s previews rules that are `required` (none: off) hold
    /// every change of `repos` (full names; the repos it stands for), from a change's first head
    /// and whether it has a preview or not; any other repo it held is let go. Each project says
    /// only its own, and a change is held by every project's ([`RepoRow::required_preview_rules`]).
    /// Cheap to repeat: nothing is written or emitted unless it changes something.
    /// A repo renamed since the project put it on its canvas is still held (the canvas keeps the
    /// name it was given). Only a repo gone from roll code is let go: a lookup that fails otherwise
    /// fails the report, to be told again, rather than freeing the repo's changes.
    pub fn report_preview_rules(&self, project: &str, repos: &[String], rules: &[String]) -> Result<()> {
        let mut ids = Vec::new();
        for (o, n) in repos.iter().filter_map(|full| full.split_once('/')) {
            match self.find_repo_following(o, n) {
                Ok(r) => ids.push(r.id),
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
        for repo in self.db.set_preview_rules(project, &ids, rules)? {
            for c in self.db.changes(&repo, Some(ChangeState::Open), 1000)? {
                if let Ok(c) = self.change_view(c) {
                    self.emit_change(&c);
                }
            }
        }
        Ok(())
    }

    /// roll previews: project `project`'s own filters (`ignore_paths`, `paths`, `skip_authors`)
    /// left change `change_id` out at `head` (`left`: the head and why), so no preview of it is
    /// coming and the project's rules don't hold it at that head; `None`: they don't (any more).
    /// Never for what its author chose (`[skip preview]`, the `no-preview` label, its branch).
    /// Cheap to repeat: nothing is written or emitted unless it changes something.
    pub fn report_left_out(&self, change_id: &str, project: &str, left: Option<(&str, &str)>) -> Result<()> {
        let left = left.map(|(head, why)| crate::model::PreviewLeftOut { head: head.to_string(), why: why.to_string() });
        if self.db.set_preview_left_out(change_id, project, left.as_ref())?
            && let Ok(c) = self.change_or_404(change_id)
        {
            self.emit_change(&c);
        }
        Ok(())
    }

    /// The projects whose previews rules hold some repo's changes ([`Code::report_preview_rules`]):
    /// roll previews lets go of those whose previews or project went.
    pub fn preview_rule_projects(&self) -> Result<Vec<String>> {
        Ok(self.db.preview_rule_projects()?)
    }

    fn report_environment_with(&self, change_id: &str, preview: Option<&Preview>, teardown: Option<&str>) -> Result<()> {
        let Some((repo, mut promised, data)) = self.db.set_change_preview_promised(change_id, preview, teardown)? else { return Ok(()) };
        self.emit_kept(&mut promised, &repo, "preview", data);
        if preview.and_then(|p| p.environment.as_ref()).and_then(|e| e.visual_review.as_ref()).is_some_and(|v| !v.pages.is_empty()) {
            self.ai_on_preview(change_id);
        }
        Ok(())
    }

    pub async fn delete_preview(&self, r: &RepoRow, c: &Change) -> Result<Change> {
        let backend = self.previews.read().clone();
        if c.preview.is_some()
            && let Some(backend) = backend
        {
            backend.delete(r, c).await?;
        }
        self.db.set_change_preview(&c.id, None)?;
        self.emit(&r.id, "preview", json!({ "change": c.id, "preview": null }));
        let c = self.change_or_404(&c.id)?;
        self.emit_change(&c);
        Ok(c)
    }

    // ── work items ──

    pub fn work_view(&self, mut w: WorkItem) -> Result<WorkItem> {
        w.repo = self.db.repo_by_id(&w.repo_id)?.map(|r| r.full_name()).unwrap_or_default();
        Ok(w)
    }

    pub fn work_or_404(&self, id: &str) -> Result<WorkItem> {
        let w = self.db.work(id)?.ok_or_else(|| Error::NotFound(format!("work item {id}")))?;
        self.work_view(w)
    }

    pub fn readable_work(&self, caller: &Caller, id: &str) -> Result<(RepoRow, WorkItem)> {
        let w = self.work_or_404(id)?;
        let r = self.repo_by_id(&w.repo_id)?;
        if !Self::can_read(caller, &r) {
            return Err(Error::NotFound(format!("work item {id}")));
        }
        Ok((r, w))
    }

    pub fn writable_work(&self, caller: &Caller, id: &str) -> Result<(RepoRow, WorkItem)> {
        let (r, w) = self.readable_work(caller, id)?;
        self.check_write(caller, &r)?;
        Ok((r, w))
    }

    fn labels(v: Option<&Value>) -> Result<Vec<String>> {
        let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
        let list: Vec<String> = serde_json::from_value(v.clone()).map_err(|_| Error::Invalid("labels must be a list of strings".into()))?;
        let mut out: Vec<String> = Vec::new();
        for l in list {
            // (Shown and looked for as they are: nothing in them that can't be seen.)
            let l: String = l.trim().chars().filter(|c| !c.is_control()).take(50).collect();
            if !l.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&l)) {
                out.push(l);
            }
        }
        Ok(out)
    }

    fn priority(v: Option<&Value>) -> Result<Option<i64>> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(p) => match p.as_i64() {
                Some(p @ 0..=3) => Ok(Some(p)),
                _ => Err(Error::Invalid("priority is 0 (P0, most urgent) to 3".into())),
            },
        }
    }

    pub fn create_work(&self, r: &RepoRow, input: &Value) -> Result<WorkItem> {
        self.create_work_from(r, input, false)
    }

    /// [`Self::create_work`] whose words may be someone's outside the team (`outside`: a preview
    /// note a share link's guest left), marked so (MCP's lockdown withholds them).
    pub fn create_work_from(&self, r: &RepoRow, input: &Value, outside: bool) -> Result<WorkItem> {
        let title = input.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("title is required".into()))?;
        let labels = Self::labels(input.get("labels"))?;
        let id = new_id("wi");
        self.db.insert_work(
            &id,
            &r.id,
            &NewWork {
                title: &title.chars().take(300).collect::<String>(),
                body: input.get("body").and_then(Value::as_str).unwrap_or(""),
                labels: &labels,
                priority: Self::priority(input.get("priority"))?.unwrap_or(2),
                source: "native",
                github_url: None,
                state: WorkState::Open,
                outside,
            },
        )?;
        let w = self.work_or_404(&id)?;
        self.emit_work(&w);
        Ok(w)
    }

    pub fn claim(&self, r: &RepoRow, input: &Value) -> Result<Option<WorkItem>> {
        let agent = input.get("agent").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty()).ok_or_else(|| Error::Invalid("agent is required".into()))?;
        let labels = Self::labels(input.get("labels"))?;
        let lease = input.get("lease_s").and_then(Value::as_i64).unwrap_or(DEFAULT_LEASE_S).clamp(1, 86_400);
        let Some(id) = self.db.claim(&r.id, &agent.chars().take(100).collect::<String>(), &labels, lease)? else { return Ok(None) };
        let w = self.work_or_404(&id)?;
        self.emit_work(&w);
        Ok(Some(w))
    }

    fn check_agent(w: &WorkItem, input: &Value) -> Result<()> {
        if let Some(agent) = input.get("agent").and_then(Value::as_str).filter(|a| !a.is_empty())
            && w.claimed_by.as_deref().is_some_and(|c| c != agent)
        {
            return Err(Error::Conflict(format!("work item {} is claimed by {}", w.number, w.claimed_by.as_deref().unwrap_or(""))));
        }
        Ok(())
    }

    pub fn heartbeat(&self, w: &WorkItem, input: &Value) -> Result<WorkItem> {
        if w.state != WorkState::Claimed {
            return Err(Error::Conflict(format!("work item {} isn't claimed (it's {})", w.number, w.state.as_str())));
        }
        Self::check_agent(w, input)?;
        // An explicit lease_s becomes the lease's length; otherwise renew by the claimed length.
        let explicit = input.get("lease_s").and_then(Value::as_i64).map(|s| s.clamp(1, 86_400));
        let lease = match explicit {
            Some(s) => s,
            None => self.db.lease_len(&w.id)?.unwrap_or(DEFAULT_LEASE_S),
        };
        let mut w = w.clone();
        w.lease_until = Some(now() + lease);
        self.db.update_work(&w)?;
        if let Some(s) = explicit {
            self.db.set_lease_len(&w.id, s)?;
        }
        let w = self.work_or_404(&w.id)?;
        self.emit_work(&w);
        Ok(w)
    }

    /// Keep `claimant`'s claim on `w` alive, for the agents relay while a thread works on it:
    /// renewed by its lease length once at most half of it is left. False when the claim isn't
    /// theirs any more (done, in review, released, taken over, or its lease ran out).
    pub(crate) fn keep_claim(&self, w: &WorkItem, claimant: &str) -> Result<bool> {
        let t = now();
        let held = w.state == WorkState::Claimed && w.claimed_by.as_deref() == Some(claimant);
        let Some(until) = w.lease_until.filter(|u| held && *u >= t) else { return Ok(false) };
        let lease = self.db.lease_len(&w.id)?.unwrap_or(DEFAULT_LEASE_S);
        if until - t > lease / 2 {
            return Ok(true);
        }
        if !self.db.renew_lease(&w.id, claimant, t + lease)? {
            return Ok(false);
        }
        self.emit_work(&self.work_or_404(&w.id)?);
        Ok(true)
    }

    pub fn release(&self, w: &WorkItem, input: &Value) -> Result<WorkItem> {
        Self::check_agent(w, input)?;
        let mut w = w.clone();
        if matches!(w.state, WorkState::Claimed | WorkState::Review) {
            w.state = WorkState::Open;
        }
        w.claimed_by = None;
        w.lease_until = None;
        self.db.update_work(&w)?;
        let w = self.work_or_404(&w.id)?;
        self.emit_work(&w);
        Ok(w)
    }

    pub fn complete(&self, w: &WorkItem, input: &Value) -> Result<WorkItem> {
        Self::check_agent(w, input)?;
        let mut w = w.clone();
        w.state = WorkState::Done;
        w.lease_until = None;
        self.db.update_work(&w)?;
        let w = self.work_or_404(&w.id)?;
        self.emit_work(&w);
        Ok(w)
    }

    pub fn update_work(&self, w: &WorkItem, patch: &Value) -> Result<WorkItem> {
        let mut w = w.clone();
        if let Some(t) = patch.get("title").and_then(Value::as_str).map(str::trim) {
            if t.is_empty() {
                return Err(Error::Invalid("title can't be empty".into()));
            }
            w.title = t.chars().take(300).collect();
        }
        if let Some(b) = patch.get("body").and_then(Value::as_str) {
            w.body = b.into();
        }
        if patch.get("labels").is_some() {
            w.labels = Self::labels(patch.get("labels"))?;
        }
        if let Some(p) = Self::priority(patch.get("priority"))? {
            w.priority = p;
        }
        if let Some(s) = patch.get("state").and_then(Value::as_str) {
            w.state = WorkState::parse(s).ok_or_else(|| Error::Invalid("state is one of open, claimed, review, done, closed".into()))?;
            if w.state == WorkState::Claimed && w.claimed_by.is_none() {
                return Err(Error::Invalid("claim work with POST …/work/claim".into()));
            }
            if w.state != WorkState::Claimed {
                w.lease_until = None;
            }
            if w.state == WorkState::Open {
                w.claimed_by = None;
            }
        }
        // A duplicate of another issue (its number, this repo): closes it unless a state was given
        // (GitHub's "close as duplicate"); null takes the mark off, and reopening drops it.
        match patch.get("duplicate_of") {
            None => {}
            Some(Value::Null) => w.duplicate_of = None,
            Some(v) => {
                let n = v.as_i64().filter(|n| *n > 0).ok_or_else(|| Error::Invalid("duplicate_of is an issue's number, or null".into()))?;
                if n as u64 == w.number {
                    return Err(Error::Invalid("an issue isn't a duplicate of itself".into()));
                }
                if self.db.work_by_number(&w.repo_id, n as u64)?.is_none() {
                    return Err(Error::Invalid(format!("there's no issue #{n} in this repo")));
                }
                w.duplicate_of = Some(n);
                if patch.get("state").is_none() {
                    w.state = WorkState::Closed;
                    w.lease_until = None;
                }
            }
        }
        if w.state == WorkState::Open && patch.get("duplicate_of").is_none() {
            w.duplicate_of = None;
        }
        self.db.update_work(&w)?;
        let w = self.work_or_404(&w.id)?;
        self.emit_work(&w);
        Ok(w)
    }
}

/// A change's title, draft and labels' changes from `was` to `now`, as timeline events.
fn meta_events(was: &Change, now: &Change) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    if was.title != now.title {
        out.push(("renamed", json!({ "from": was.title, "to": now.title })));
    }
    if was.draft != now.draft {
        out.push((if now.draft { "draft" } else { "ready" }, json!({})));
    }
    for l in now.labels.iter().filter(|l| !was.labels.contains(l)) {
        out.push(("labeled", json!({ "label": l })));
    }
    for l in was.labels.iter().filter(|l| !now.labels.contains(l)) {
        out.push(("unlabeled", json!({ "label": l })));
    }
    // An assignment's event is written with it (`update_change_by`).
    out
}

/// How a change is made, besides what its input says ([`Code::create_change_with`]).
#[derive(Clone, Copy)]
pub(crate) struct Made<'a> {
    /// `false`: it may come from someone without write access (a pull request from a fork).
    pub trusted: bool,
    /// `false`: a linked work item keeps its state instead of moving to `review` (roll's
    /// suggested reverts: the item stays open for an agent, and never flickers through `review`
    /// on the way).
    pub start_work: bool,
    /// The branch a host's merge request is into, when that isn't the default one
    /// ([`Change::base_branch`]): only a host's merge request is, never a change made in roll
    /// (no API body says it).
    pub into: Option<&'a str>,
}

impl Default for Made<'_> {
    fn default() -> Self {
        Made { trusted: true, start_work: true, into: None }
    }
}
