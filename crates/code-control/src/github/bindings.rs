//! One GitHub connection per roll account (docs/code/http-api.md, "GitHub"): an installation of
//! roll's App bound to one roll owner, a person's own or an org. Once bound, everything in that
//! owner uses the installation's own token: its members list the repositories it reaches and
//! import them (write on the owner), its bots do the same within their person's rights
//! (docs/code/bots.md §4.6), and mirrors, sync, webhooks and checks go on as before. Nobody
//! connects GitHub as themselves for any of it.
//!
//! - **Binding** is the one time a person's GitHub matters. Someone who manages the owner goes
//!   through GitHub's web flow from the owner's settings (`POST …/github/connect`, the trip in
//!   [`super::people`]); their user token, used once in the callback and never kept, must show the
//!   installation in their `/user/installations` and them as its account (a user's) or an active
//!   admin of it (`/user/memberships/orgs/{org}`, an organisation's). Then it's revoked.
//! - An installation binds to at most one owner. Moving it needs someone who manages both (or the
//!   operator); uninstalling the App on GitHub drops the binding (the `installation` webhook).
//! - Listing reads the owner's bindings only: another owner's installations are never asked about,
//!   so nothing here probes across tenants.
//! - Bindings, moves and unbinds are audited in the owner's audit log (`bot_audit`, no bot).
//! - None of these routes names a repo: any node answers (control.db is shared).

use crate::{Caller, Code, Error, Result};
use axum::response::Response;
use code_github::model::Installation;
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS github_bindings (
    installation_id INTEGER PRIMARY KEY,
    owner_id TEXT NOT NULL,
    -- The installation's GitHub account (a user or an organisation), as last seen; NULL type until
    -- GitHub is asked (a binding the migration made).
    account TEXT NOT NULL,
    account_type TEXT,
    -- Who bound it: a roll owner id (the person), `admin`, or `migration`.
    bound_by TEXT NOT NULL,
    bound_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS github_bindings_owner ON github_bindings (owner_id);
-- Installations a bind trip verified for its person when there was more than one to choose from:
-- the person picks one (`POST …/github/bind`). No token is kept.
CREATE TABLE IF NOT EXISTS github_bind_picks (
    owner_id TEXT NOT NULL,
    installation_id INTEGER NOT NULL,
    account TEXT NOT NULL,
    account_type TEXT NOT NULL,
    person TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, installation_id)
);
-- Bots waiting for an owner's admins to install roll's App (docs/code/bots.md §4.6): one ask per
-- owner, woken when an installation is bound.
CREATE TABLE IF NOT EXISTS github_install_waits (
    owner_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    person TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    PRIMARY KEY (owner_id, session_id)
);
"#;

/// How long a pick waits.
const PICK_TTL_S: i64 = 10 * 60;
/// The most rows `…/github/repos` answers.
const MAX_ROWS: usize = 1000;

/// An installation bound to an owner.
#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub installation_id: u64,
    pub account: String,
    pub account_type: Option<String>,
    pub bound_by: String,
    pub bound_at: i64,
}

fn binding_row(r: &code_sql::Row<'_>) -> code_sql::Result<Binding> {
    Ok(Binding {
        installation_id: r.get::<_, i64>(0)? as u64,
        account: r.get(1)?,
        account_type: r.get(2)?,
        bound_by: r.get(3)?,
        bound_at: r.get(4)?,
    })
}

const COLS: &str = "installation_id, account, account_type, bound_by, bound_at";

/// The owner `installation` is bound to, if any (none without the App: its tables are made when
/// it's enabled).
pub(crate) fn bound_to(code: &Code, installation: u64) -> Result<Option<String>> {
    if code.github_hub().is_none() {
        return Ok(None);
    }
    Ok(code.db.sql().query_row("SELECT owner_id FROM github_bindings WHERE installation_id = ?", [installation as i64], |r| r.get(0)).optional()?)
}

/// The owner's bindings, oldest first.
pub(crate) fn of_owner(code: &Code, owner_id: &str) -> Result<Vec<Binding>> {
    if code.github_hub().is_none() {
        return Ok(Vec::new());
    }
    Ok(code.db.sql().query(&format!("SELECT {COLS} FROM github_bindings WHERE owner_id = ? ORDER BY bound_at, installation_id"), [owner_id], binding_row)?)
}

/// What a bind learned of an installation.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub id: u64,
    pub account: String,
    pub account_type: String,
}

fn candidate(i: &Installation) -> Candidate {
    let account = i.account.clone().unwrap_or_default();
    Candidate { id: i.id, account: account.login, account_type: account_type(account.kind.as_deref()).into() }
}

fn account_type(kind: Option<&str>) -> &'static str {
    if kind == Some("Organization") { "Organization" } else { "User" }
}

/// Bind `c` to `owner_id` in one write, audited. Bound to another owner already: 409
/// `bound_elsewhere` unless `may_move` (the caller manages that owner too, or is the operator).
/// Then the owner's repos of that account that lost their installation are connected through it,
/// and the bots waiting on the owner are woken.
pub(crate) fn bind(code: &Arc<Code>, c: &Candidate, owner_id: &str, by: &str, may_move: impl Fn(&str) -> bool) -> Result<()> {
    let now = crate::db::now();
    let id = c.id as i64;
    let held: Option<String> = bound_to(code, c.id)?;
    if let Some(other) = held.as_deref().filter(|o| *o != owner_id)
        && !may_move(other)
    {
        return Err(bound_elsewhere(c));
    }
    code.db.write(|db| {
        let now_held: Option<String> = db.query_row("SELECT owner_id FROM github_bindings WHERE installation_id = ?", [id], |r| r.get(0)).optional()?;
        // Moved meanwhile by someone else: as it was read, or not at all.
        if now_held != held {
            return Ok(false);
        }
        db.execute(
            "INSERT INTO github_bindings (installation_id, owner_id, account, account_type, bound_by, bound_at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (installation_id) DO UPDATE SET owner_id = excluded.owner_id, account = excluded.account, account_type = excluded.account_type, \
             bound_by = excluded.bound_by, bound_at = excluded.bound_at",
            params![id, owner_id, c.account, c.account_type, by, now],
        )?;
        db.execute("DELETE FROM github_bind_picks WHERE installation_id = ?", [id])?;
        let detail = json!({ "installation_id": c.id, "account": c.account, "account_type": c.account_type });
        if let Some(other) = held.as_deref().filter(|o| *o != owner_id) {
            crate::bots::audit(db, other, None, by, "github.moved_away", &json!({ "installation_id": c.id, "account": c.account, "to": owner_id }))?;
        }
        if held.as_deref() != Some(owner_id) {
            crate::bots::audit(db, owner_id, None, by, "github.bound", &detail)?;
        }
        Ok(true)
    })?
    .then_some(())
    .ok_or_else(|| Error::Conflict("the installation was bound by someone else just now: look again".into()))?;
    if let Err(e) = relink(code, owner_id, c) {
        tracing::warn!(owner = owner_id, installation = c.id, error = %e, "GitHub binding: reconnecting repos");
    }
    crate::bots::github::installed(code, owner_id, &c.account);
    code.lookups_changed(owner_id, "github");
    Ok(())
}

fn bound_elsewhere(c: &Candidate) -> Error {
    Error::Coded(
        409,
        "bound_elsewhere",
        format!("roll's GitHub App on {} is connected to another roll account. One of its admins disconnects it there first.", c.account),
    )
}

/// The owner's repos of `c`'s account that lost their installation (uninstalled, then installed
/// again: a new installation id) are connected through the new one.
fn relink(code: &Arc<Code>, owner_id: &str, c: &Candidate) -> Result<()> {
    for r in super::linked_repos(code)? {
        if r.owner_id != owner_id {
            continue;
        }
        let Some(l) = super::link_of(&r) else { continue };
        if l.connected || l.installation_id == c.id || !l.owner.eq_ignore_ascii_case(&c.account) {
            continue;
        }
        // This repo only: no other owner's repo on that installation is touched.
        super::update_link(code, &r.id, |l| {
            l.installation_id = c.id;
            l.connected = true;
            l.mirror.state = "pending".into();
            l.mirror.error = None;
        })?;
        code.lookups_changed(&r.owner_id, "github");
        if code.cluster().is_some() && !code.owns_repo(&r.id) {
            code.kick_owner(&r.id);
        } else {
            super::mirror::start(code, &r.id);
        }
    }
    Ok(())
}

/// The App was uninstalled on GitHub: its binding goes (audited).
pub(crate) fn uninstalled(code: &Code, installation: u64) -> Result<()> {
    let id = installation as i64;
    code.db.write(|db| {
        let held: Option<(String, String)> = db.query_row("SELECT owner_id, account FROM github_bindings WHERE installation_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((owner, account)) = held {
            db.execute("DELETE FROM github_bindings WHERE installation_id = ?", [id])?;
            crate::bots::audit(db, &owner, None, "github", "github.uninstalled", &json!({ "installation_id": installation, "account": account }))?;
        }
        db.execute("DELETE FROM github_bind_picks WHERE installation_id = ?", [id])?;
        Ok(())
    })?;
    Ok(())
}

/// The mark (`github_marks`) that the one-time migration below ran.
const MIGRATED: &str = "github-bindings-migrated";

/// Bindings for what was connected before there were any, once (`MIGRATED`): an unbind after it
/// stays. Only an installation that is provably a person's own is bound to that person's own owner:
/// every connected repo of the installation belongs to one personal owner, and GitHub's id for
/// each repo's owner (`Link.repository_owner_id`) is that person's GitHub id (their sign-in,
/// `github_people.github_id`). An installation reaching only an account's own repos is that
/// account's, so this one is on their user account. Never an organisation's, nor one a person
/// imported a repo through as an outside collaborator, nor one the operator imported for an owner:
/// those stay unbound, and the owner's admins connect them (`…/github/connect` checks they
/// administer the installation). Mirrors go on through each repo's own installation meanwhile.
/// Its count of bindings made.
pub fn migrate(code: &Code) -> Result<usize> {
    use std::collections::BTreeMap;
    if super::mark(code, MIGRATED)?.is_some() {
        return Ok(0);
    }
    /// One installation's connected repos: their roll owners, GitHub's ids for their owners, and
    /// the account's login.
    #[derive(Default)]
    struct Seen {
        owners: Vec<String>,
        ids: Vec<Option<u64>>,
        account: String,
    }
    let mut seen: BTreeMap<u64, Seen> = BTreeMap::new();
    for r in super::linked_repos(code)? {
        let Some(l) = super::link_of(&r) else { continue };
        let e = seen.entry(l.installation_id).or_insert_with(|| Seen { account: l.owner.clone(), ..Default::default() });
        e.owners.push(r.owner_id.clone());
        e.ids.push(l.repository_owner_id);
    }
    let now = crate::db::now();
    let mut bind = Vec::new();
    for (inst, Seen { owners, ids, account }) in seen {
        let Some(owner) = owners.first().filter(|o| owners.iter().all(|x| x == *o)) else { continue };
        // A personal owner, and the GitHub id of the person behind it.
        let personal = code.db.owner_by_id(owner)?.is_some_and(|o| o.kind == crate::model::OwnerKind::User);
        let person: Option<i64> = code.db.sql().query_row("SELECT github_id FROM github_people WHERE owner_id = ?", [owner.as_str()], |r| r.get(0)).optional()?;
        let Some(person) = person.filter(|_| personal).and_then(|p| u64::try_from(p).ok()) else { continue };
        if ids.iter().all(|id| *id == Some(person)) {
            bind.push((inst, owner.clone(), account));
        }
    }
    // The closure may run again: it counts from scratch each time.
    let made = code.db.write(|db| {
        let mut made = 0;
        // Once: a second start (or another node) finds the mark and binds nothing.
        if db.query_row("SELECT 1 FROM github_marks WHERE key = ?", [MIGRATED], |_| Ok(())).optional()?.is_some() {
            return Ok(0);
        }
        for (inst, owner, account) in &bind {
            let n = db.execute(
                "INSERT INTO github_bindings (installation_id, owner_id, account, account_type, bound_by, bound_at) VALUES (?, ?, ?, 'User', 'migration', ?) ON CONFLICT (installation_id) DO NOTHING",
                params![*inst as i64, owner, account, now],
            )?;
            if n == 1 {
                crate::bots::audit(db, owner, None, "migration", "github.bound", &json!({ "installation_id": inst, "account": account, "migrated": true }))?;
                made += 1;
            }
        }
        super::set_mark_in(db, MIGRATED, "1")?;
        Ok(made)
    })?;
    Ok(made)
}

// ── who may ──

/// The owner `name` for someone who may read its repos (a member, or who manages it): 404 to
/// anyone else, 401 anonymous.
pub(crate) fn readable(code: &Code, caller: &Caller, name: &str) -> Result<crate::model::Owner> {
    if *caller == Caller::Anonymous {
        return Err(Error::Unauthorized);
    }
    let o = code.owner_or_404(name)?;
    if Code::repo_permission(caller, &o.id).is_none() {
        return Err(Error::NotFound(format!("owner {name}")));
    }
    Ok(o)
}

fn managed(code: &Code, caller: &Caller, name: &str) -> Result<crate::model::Owner> {
    let o = readable(code, caller, name)?;
    if !Code::manages(caller, &o.id) {
        return Err(Error::Forbidden(format!("only {}'s admins connect its GitHub", o.name)));
    }
    Ok(o)
}

/// Whether `caller` may import repos from the owner's bound installations: write on its repos,
/// never a bot's or agent's own token (a bot asks its person, §4.6).
pub(crate) fn may_import(caller: &Caller, owner_id: &str) -> bool {
    caller.agent().is_none() && Code::repo_permission(caller, owner_id) >= Some(crate::RepoPermission::Write)
}

/// The id kept as who bound it.
fn by_of(caller: &Caller) -> String {
    match caller {
        Caller::Owner { id, .. } => id.clone(),
        _ => "admin".into(),
    }
}

/// Whether whoever `by` is may move an installation away from `other`: the operator, or a person
/// who manages `other` too.
fn may_move_for(code: &Code, by: &str) -> impl Fn(&str) -> bool {
    let caller = if by == "admin" { Some(Caller::Admin) } else { code.person_caller(by).ok().flatten() };
    move |other: &str| caller.as_ref().is_some_and(|c| Code::manages(c, other))
}

// ── routes ──

pub(crate) fn manage_url(code: &Code, b: &Binding) -> Option<String> {
    let hub = code.github_hub()?;
    Some(match b.account_type.as_deref() {
        Some("Organization") => format!("{}/organizations/{}/settings/installations/{}", hub.config.web_base, b.account, b.installation_id),
        _ => format!("{}/settings/installations/{}", hub.config.web_base, b.installation_id),
    })
}

/// `GET /v1/code/owners/{owner}/github`: the owner's GitHub connection, for its members.
pub async fn show(code: &Arc<Code>, caller: &Caller, owner: &str) -> Result<Value> {
    let o = readable(code, caller, owner)?;
    let Some(hub) = code.github_hub() else {
        return Ok(json!({ "configured": false, "connect": false, "can_manage": false, "can_import": false, "connections": [], "pending": [], "waiting": [], "install_url": null }));
    };
    let mut connections = Vec::new();
    for mut b in of_owner(code, &o.id)? {
        // What GitHub says of it now: its account (a migrated binding's type), and whether it's
        // suspended; how many repositories it reaches.
        let (mut suspended, mut repositories) = (false, Value::Null);
        match hub.client.installation(b.installation_id).await {
            Ok(i) => {
                let c = candidate(&i);
                suspended = i.suspended_at.is_some();
                if b.account_type.as_deref() != Some(c.account_type.as_str()) || b.account != c.account {
                    let _ = code.db.sql().execute(
                        "UPDATE github_bindings SET account = ?, account_type = ? WHERE installation_id = ?",
                        params![c.account, c.account_type, b.installation_id as i64],
                    );
                    (b.account, b.account_type) = (c.account, Some(c.account_type));
                }
                if !suspended && let Ok(list) = hub.client.installation_repositories(b.installation_id).await {
                    repositories = json!(list.len());
                }
            }
            Err(e) => tracing::debug!(installation = b.installation_id, error = %e, "GitHub binding: reading the installation"),
        }
        let bound_by = match b.bound_by.as_str() {
            "admin" | "migration" => b.bound_by.clone(),
            id => code.owner_name_of(id),
        };
        connections.push(json!({
            "installation_id": b.installation_id, "account": b.account, "account_type": b.account_type, "repositories": repositories,
            "suspended": suspended, "manage_url": manage_url(code, &b), "bound_by": bound_by, "bound_at": b.bound_at,
        }));
    }
    let manages = Code::manages(caller, &o.id);
    let pending: Vec<Value> = if manages {
        code.db
            .sql()
            .query(
                "SELECT installation_id, account, account_type FROM github_bind_picks WHERE owner_id = ? AND person = ? AND expires_at > ? ORDER BY account",
                params![o.id, by_of(caller), crate::db::now()],
                |r| Ok(json!({ "installation_id": r.get::<_, i64>(0)?, "account": r.get::<_, String>(1)?, "account_type": r.get::<_, String>(2)? })),
            )?
    } else {
        Vec::new()
    };
    let waiting: Vec<Value> = code
        .db
        .sql()
        .query(
            "SELECT b.handle, b.owner_id, MIN(w.asked_at) FROM github_install_waits w JOIN bots b ON b.id = w.bot_id WHERE w.owner_id = ? GROUP BY b.id, b.handle, b.owner_id ORDER BY MIN(w.asked_at)",
            [o.id.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
        )?
        .into_iter()
        .map(|(handle, owner, since)| json!({ "bot": handle, "bot_owner": code.owner_name_of(&owner), "since": since }))
        .collect();
    Ok(json!({
        "configured": true,
        "connect": super::people::enabled(code),
        "can_manage": manages,
        "can_import": may_import(caller, &o.id),
        "connections": connections,
        "pending": pending,
        "waiting": waiting,
        "install_url": hub.config.install_url(None),
    }))
}

/// `GET /v1/code/owners/{owner}/github/repos?q=`: what the owner's bound installations reach.
pub async fn repos(code: &Arc<Code>, caller: &Caller, owner: &str, q: Option<&str>) -> Result<Value> {
    let o = readable(code, caller, owner)?;
    list(code, &o.id, q, caller).await
}

/// The repositories the owner's bound installations reach (their own tokens), newest push first,
/// `q` a case-insensitive substring of `full_name`; a row's `connected_repo` only when `reader`
/// reads that roll repo, and `can_import` whether `reader` may import into the owner. Answered
/// for the owner's own bindings only.
pub(crate) async fn list(code: &Code, owner_id: &str, q: Option<&str>, reader: &Caller) -> Result<Value> {
    let hub = code.github_hub().ok_or_else(|| Error::NotFound("GitHub (roll's App isn't configured)".into()))?;
    let q = q.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let can_import = may_import(reader, owner_id);
    let connected: Vec<(super::Link, crate::model::RepoRow)> =
        super::linked_repos(code)?.into_iter().filter_map(|r| super::link_of(&r).filter(|l| l.connected).map(|l| (l, r))).collect();
    let (mut rows, mut installations, mut truncated) = (Vec::<(Option<u64>, Value)>::new(), Vec::new(), false);
    for b in of_owner(code, owner_id)? {
        let list = match hub.client.installation_repositories(b.installation_id).await {
            Ok(l) => l,
            // Suspended or gone: nothing from it (its webhook drops a deleted one's binding).
            Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => continue,
            Err(e) => return Err(gh_error(e)),
        };
        installations.push(json!({ "id": b.installation_id, "account": b.account, "account_type": b.account_type.clone().unwrap_or_else(|| "User".into()) }));
        for r in list {
            if q.as_ref().is_some_and(|q| !r.full_name.to_ascii_lowercase().contains(q.as_str())) {
                continue;
            }
            if rows.len() >= MAX_ROWS {
                truncated = true;
                break;
            }
            let (owner, name) = r.owner_and_name();
            let pushed = r.pushed_at_unix();
            let shown = connected.iter().find(|(l, _)| l.matches(&r.full_name)).filter(|(_, repo)| Code::can_read(reader, repo)).map(|(_, repo)| repo.full_name());
            rows.push((
                pushed,
                json!({
                    "owner": owner, "name": name, "full_name": r.full_name, "private": r.private,
                    "default_branch": r.default_branch.clone().unwrap_or_else(|| "main".into()), "pushed_at": pushed,
                    "installation_id": b.installation_id, "can_import": can_import, "connected_repo": shown,
                }),
            ));
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    Ok(json!({
        "installations": installations,
        "repos": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "install_url": hub.config.install_url(None),
        "truncated": truncated,
    }))
}

pub(crate) fn gh_error(e: code_github::Error) -> Error {
    match e {
        code_github::Error::RateLimited { .. } => Error::Unavailable("GitHub's rate limit is used up; try again in a while".into()),
        code_github::Error::Http(_) => Error::Unavailable("GitHub didn't answer; try again shortly".into()),
        code_github::Error::Status { status, .. } if status >= 500 => Error::Unavailable("GitHub didn't answer; try again shortly".into()),
        e => Error::Internal(e.into()),
    }
}

/// What a bound installation says of `owner/repo`: whether it reaches it, and whether GitHub has
/// it private. Asked with the installation's own token; `None` when it doesn't reach it.
pub(crate) async fn reach(code: &Code, installation: u64, owner: &str, repo: &str) -> Result<Option<bool>> {
    let hub = code.github_hub().ok_or_else(|| Error::NotFound("GitHub (roll's App isn't configured)".into()))?;
    match hub.client.repository(installation, owner, repo).await {
        Ok(r) => Ok(Some(r.private)),
        Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => Ok(None),
        Err(e) => Err(gh_error(e)),
    }
}

/// `POST /v1/code/owners/{owner}/github/connect {return_to, installation_id?}` → `{url}` and the
/// browser's cookie: GitHub's web flow, whose callback binds the installation (see the module).
pub async fn connect(code: &Code, caller: &Caller, owner: &str, body: &Value) -> Result<Response> {
    let o = managed(code, caller, owner)?;
    if code.github_hub().is_none() || !super::people::enabled(code) {
        return Err(Error::NotFound(
            "connecting GitHub from roll (roll's App with its client id and secret, and ROLL_SECRET_KEY): without them the operator binds an installation (POST …/github/bind)".into(),
        ));
    }
    let installation = match body.get("installation_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| Error::Invalid("installation_id is a number".into()))?),
    };
    super::people::bind_trip(code, &o.id, &by_of(caller), installation, body.get("return_to"))
}

/// `POST /v1/code/owners/{owner}/github/bind {installation_id}` → the owner's connection: the
/// operator binds any installation of the App; someone who manages the owner binds one their own
/// trip verified (`pending`).
pub async fn bind_route(code: &Arc<Code>, caller: &Caller, owner: &str, body: &Value) -> Result<Value> {
    let o = managed(code, caller, owner)?;
    let hub = code.github_hub().ok_or_else(|| Error::NotFound("GitHub (roll's App isn't configured)".into()))?;
    let id = body.get("installation_id").and_then(Value::as_u64).ok_or_else(|| Error::Invalid("installation_id is required".into()))?;
    let by = by_of(caller);
    let c = if *caller == Caller::Admin {
        match hub.client.installation(id).await {
            Ok(i) if i.suspended_at.is_some() => {
                return Err(Error::Coded(409, "suspended", format!("installation {id} is suspended on GitHub: unsuspend it there first")));
            }
            Ok(i) => candidate(&i),
            Err(e) if e.is_not_found() => return Err(Error::NotFound(format!("installation {id} of roll's GitHub App"))),
            Err(e) => return Err(gh_error(e)),
        }
    } else {
        let pick: Option<Candidate> = code
            .db
            .sql()
            .query_row(
                "SELECT account, account_type FROM github_bind_picks WHERE owner_id = ? AND installation_id = ? AND person = ? AND expires_at > ?",
                params![o.id, id as i64, by, crate::db::now()],
                |r| Ok(Candidate { id, account: r.get(0)?, account_type: r.get(1)? }),
            )
            .optional()?;
        pick.ok_or_else(|| Error::Coded(403, "not_verified", "Connect GitHub first: roll binds only an installation GitHub showed you administer.".into()))?
    };
    bind(code, &c, &o.id, &by, may_move_for(code, &by))?;
    show(code, caller, owner).await
}

/// `DELETE /v1/code/owners/{owner}/github/{installation_id}` → 204: the binding goes (audited);
/// repos connected through it stay connected, and members can no longer list or import through it.
pub async fn unbind(code: &Code, caller: &Caller, owner: &str, installation: u64) -> Result<()> {
    let o = managed(code, caller, owner)?;
    if code.github_hub().is_none() {
        return Err(Error::NotFound("GitHub (roll's App isn't configured)".into()));
    }
    let by = by_of(caller);
    let gone = code.db.write(|db| {
        let n = db.execute("DELETE FROM github_bindings WHERE installation_id = ? AND owner_id = ?", params![installation as i64, o.id])?;
        if n == 1 {
            crate::bots::audit(db, &o.id, None, &by, "github.unbound", &json!({ "installation_id": installation }))?;
        }
        Ok(n)
    })?;
    if gone == 0 {
        return Err(Error::NotFound(format!("installation {installation} connected to {}", o.name)));
    }
    code.lookups_changed(&o.id, "github");
    Ok(())
}

// ── the trip's end ──

/// Why a bind trip bound nothing, for the dashboard (`?github=error&reason=…`).
enum Refused {
    NotAdmin,
    BoundElsewhere,
}

/// The callback of a bind trip, with the person's user token from GitHub (used here once, never
/// kept, then revoked): which of their installations they may bind, and the binding. Where the
/// browser goes next.
pub(crate) async fn finish(code: &Arc<Code>, hub: &super::Hub, trip: &super::people::Trip, browser: &str, token: String) -> Result<Response> {
    let outcome = verify(code, hub, trip, &token).await;
    if let Some(h) = code.github_hub().cloned() {
        tokio::spawn(async move {
            if let Err(e) = h.client.revoke_user_token(&token).await {
                tracing::info!(error = %e, "GitHub binding: revoking the bind's token");
            }
        });
    }
    let back = |outcome: &str, reason: Option<&str>| super::people::back(code, &trip.return_to, outcome, reason);
    if code.db.owner_by_id(&trip.owner_id)?.is_none() {
        return Ok(back("error", Some("state")));
    }
    let (eligible, refused, installed_any) = match outcome {
        Ok(v) => v,
        Err(e) => {
            tracing::info!(error = %e, "GitHub binding: reading the person's installations");
            return Ok(back("error", Some("github")));
        }
    };
    let by = trip.started_by.clone().unwrap_or_else(|| "admin".into());
    match (eligible.len(), trip.installation) {
        (1, _) => match bind(code, &eligible[0], &trip.owner_id, &by, may_move_for(code, &by)) {
            Ok(()) => Ok(back("connected", None)),
            Err(Error::Coded(_, "bound_elsewhere", _)) => Ok(back("error", Some("bound_elsewhere"))),
            Err(e) => {
                tracing::warn!(error = %e, "GitHub binding: keeping it");
                Ok(back("error", Some("github")))
            }
        },
        (0, _) if matches!(refused, Some(Refused::BoundElsewhere)) => Ok(back("error", Some("bound_elsewhere"))),
        (0, Some(_)) if matches!(refused, Some(Refused::NotAdmin)) => Ok(back("error", Some("not_admin"))),
        (0, Some(_)) => Ok(back("error", Some("not_installed"))),
        // Already bound here, nothing new.
        (0, None) if installed_any && refused.is_none() => Ok(back("connected", None)),
        // Installed nowhere they administer: on to GitHub's install page, the trip going on (its
        // setup URL comes back with the new installation's id, and a second trip binds it).
        (0, None) => super::people::on_to_install(code, hub, browser, trip),
        (_, _) => {
            let expires = crate::db::now() + PICK_TTL_S;
            code.db.write(|db| {
                db.execute("DELETE FROM github_bind_picks WHERE owner_id = ? AND person = ?", params![trip.owner_id, by])?;
                for c in &eligible {
                    db.execute(
                        "INSERT INTO github_bind_picks (owner_id, installation_id, account, account_type, person, expires_at) VALUES (?, ?, ?, ?, ?, ?) \
                         ON CONFLICT (owner_id, installation_id) DO UPDATE SET account = excluded.account, account_type = excluded.account_type, person = excluded.person, expires_at = excluded.expires_at",
                        params![trip.owner_id, c.id as i64, c.account, c.account_type, by, expires],
                    )?;
                }
                Ok(())
            })?;
            Ok(back("pick", None))
        }
    }
}

/// The person's installations they may bind to the trip's owner (the one the trip names, when it
/// names one): live, theirs (a user account) or administered by them (an organisation), and not
/// bound elsewhere unless they manage that owner too. Also why one was refused, and whether any is
/// already bound here.
async fn verify(code: &Code, hub: &super::Hub, trip: &super::people::Trip, token: &str) -> std::result::Result<(Vec<Candidate>, Option<Refused>, bool), code_github::Error> {
    let who = hub.client.user(token).await?;
    let page = hub.client.user_installations(token).await?;
    let by = trip.started_by.clone().unwrap_or_else(|| "admin".into());
    let may_move = may_move_for(code, &by);
    let (mut eligible, mut refused, mut here) = (Vec::new(), None, false);
    for i in page.items.iter().filter(|i| i.suspended_at.is_none()).filter(|i| trip.installation.is_none_or(|x| x == i.id)) {
        let c = candidate(i);
        let admin = match c.account_type.as_str() {
            "Organization" => match hub.client.user_org_membership(token, &c.account).await {
                Ok(m) => m.admin(),
                Err(e) if matches!(e.status(), Some(403 | 404)) => false,
                Err(e) => return Err(e),
            },
            _ => i.account.as_ref().is_some_and(|a| a.id == who.id),
        };
        if !admin {
            refused.get_or_insert(Refused::NotAdmin);
            continue;
        }
        match bound_to(code, c.id).ok().flatten() {
            Some(o) if o == trip.owner_id => here = true,
            Some(o) if !may_move(&o) => refused = Some(Refused::BoundElsewhere),
            _ => eligible.push(c),
        }
    }
    Ok((eligible, refused, here))
}
