//! An owner's connections to hosts (docs/code/hosts.md, "Connections"): a kind, a base URL and a
//! token (with a username where the host needs one), checked against the host when made. The
//! token is sealed with `ROLL_SECRET_KEY`, bound to its row, and never answered, logged or put in
//! an error: only the forge that sends it opens it. A plain git remote's own login, and a
//! connected repo's webhook secret, are kept the same way per repo (`host_repo_keys`).
//!
//! Managing them is the owner's: `Code::manages` (agent tokens can't).

use super::{Remote, forge_error, remote_of, remote_repos};
use crate::model::Owner;
use crate::{Caller, Code, Error, Result, new_id};
use code_forge::{HostKind, Login, PageRequest, Secret};
use code_review::secret::Sealer;
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

/// A connection, as answers show it: never its token.
#[derive(Clone, Debug, Serialize)]
pub struct Connection {
    pub id: String,
    #[serde(skip)]
    pub owner_id: String,
    pub kind: HostKind,
    pub base_url: String,
    /// How the host takes the token (`access`, `oauth`, `api`…, the host's words); `None`: its
    /// usual kind.
    pub scheme: Option<String>,
    /// The account's username or email, where the host needs one.
    pub username: Option<String>,
    /// Bitbucket's workspace.
    pub workspace: Option<String>,
    pub label: Option<String>,
    pub created_by: Option<String>,
    pub created_at: i64,
    /// The account the token acts as on the host, as its records name it: what roll writes there
    /// comes back under it, and is never taken for a person's. `None` until the host says.
    pub account: Option<String>,
    /// Why the host can't say who the token is, when it can't: until it can, comments and verdicts
    /// on its repos aren't read as anyone's (no `@roll` commands, no host approvals).
    pub account_note: Option<String>,
    /// The host's stable id for the account, where it has one: what roll's own is told by.
    #[serde(skip)]
    pub account_id: Option<String>,
    /// Which product the host is, where one kind is several: `gitea` or `forgejo`.
    pub product: Option<String>,
    /// When the host was last asked who the token is (`None`: not yet).
    #[serde(skip)]
    pub learned_at: Option<i64>,
}

const COLS: &str = "id, owner_id, kind, base_url, scheme, username, workspace, label, created_by, created_at, account, account_note, account_id, product, learned_at";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Option<Connection>> {
    let Some(kind) = HostKind::parse(&r.get::<_, String>(2)?) else { return Ok(None) };
    Ok(Some(Connection {
        id: r.get(0)?,
        owner_id: r.get(1)?,
        kind,
        base_url: r.get(3)?,
        scheme: r.get(4)?,
        username: r.get(5)?,
        workspace: r.get(6)?,
        label: r.get(7)?,
        created_by: r.get(8)?,
        created_at: r.get(9)?,
        account: r.get(10)?,
        account_note: r.get(11)?,
        account_id: r.get(12)?,
        product: r.get(13)?,
        learned_at: r.get(14)?,
    }))
}

fn sealer(code: &Code) -> Result<&Sealer> {
    code.ai.sealer.as_ref().ok_or_else(|| {
        Error::Unprocessable("connecting hosts needs ROLL_SECRET_KEY (at least 32 characters) on the server: their tokens are kept sealed with it, never in the clear".into())
    })
}

fn token_scope(id: &str) -> String {
    format!("host-token:{id}")
}

fn repo_scope(field: &str, repo_id: &str) -> String {
    format!("host-{field}:{repo_id}")
}

pub(crate) fn get(code: &Code, id: &str) -> Result<Option<Connection>> {
    Ok(code.db.sql().query_row(&format!("SELECT {COLS} FROM host_connections WHERE id = ?"), [id], row).optional()?.flatten())
}

/// A connection's login, opened to send: only when it's `owner_id`'s.
pub(crate) fn login(code: &Code, id: &str, owner_id: &str) -> Result<Login> {
    type Found = (Option<String>, Option<String>, Option<String>, String);
    let found: Option<Found> = code
        .db
        .sql()
        .query_row("SELECT scheme, username, workspace, token FROM host_connections WHERE id = ? AND owner_id = ?", params![id, owner_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let (scheme, username, workspace, sealed) = found.ok_or_else(|| Error::Unprocessable("the repository's host connection was removed".into()))?;
    let token = sealer(code)?.open(&token_scope(id), &sealed).map_err(|e| Error::Unprocessable(format!("the host connection's token: {e}")))?;
    Ok(Login { scheme, username, token: Secret::new(token), workspace })
}

/// What the host said the connection's token acts as (`Ok`), or why it can't say (`Err`).
pub(crate) fn set_account(code: &Code, id: &str, account: std::result::Result<&code_forge::Me, &str>) -> Result<()> {
    let (name, account_id, product, note) = match account {
        Ok(me) => (Some(me.name.chars().take(200).collect::<String>()), me.id.clone(), me.product.clone(), None),
        Err(why) => (None, None, None, Some(why.to_string())),
    };
    code.db.sql().execute(
        "UPDATE host_connections SET account = ?, account_id = ?, product = COALESCE(?, product), account_note = ?, learned_at = ? WHERE id = ?",
        params![name, account_id, product, note, crate::db::now(), id],
    )?;
    Ok(())
}

/// The note a connection gets when its host can't say who the token is.
pub(crate) fn never_note(e: &code_forge::ForgeError) -> String {
    format!(
        "the host doesn't say which account this token is ({e}), so roll can't tell its own comments and approvals there from a person's: \
         @roll commands from the host's comments and the host's approvals aren't read for its repos"
    )
}

/// A plain remote's own login, if it was given one.
pub(crate) fn repo_login(code: &Code, repo_id: &str) -> Result<Option<Login>> {
    let found: Option<(Option<String>, Option<String>)> =
        code.db.sql().query_row("SELECT username, token FROM host_repo_keys WHERE repo_id = ?", [repo_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((username, Some(sealed))) = found else { return Ok(None) };
    let token = sealer(code)?.open(&repo_scope("git", repo_id), &sealed).map_err(|e| Error::Unprocessable(format!("the remote's token: {e}")))?;
    Ok(Some(Login { username, token: Secret::new(token), ..Default::default() }))
}

pub(crate) fn set_repo_login(code: &Code, repo_id: &str, login: &Login) -> Result<()> {
    let sealed = sealer(code)?.seal(&repo_scope("git", repo_id), login.token.expose());
    code.db.write(|c| {
        c.execute(
            "INSERT INTO host_repo_keys (repo_id, username, token) VALUES (?, ?, ?) ON CONFLICT (repo_id) DO UPDATE SET username = excluded.username, token = excluded.token",
            params![repo_id, login.username, sealed],
        )?;
        Ok(())
    })?;
    Ok(())
}

/// The secret a repo's webhook deliveries are checked with, made (and kept sealed) the first
/// time it's asked for.
pub(crate) fn hook_secret(code: &Code, repo_id: &str) -> Result<String> {
    let s = sealer(code)?;
    let kept: Option<Option<String>> = code.db.sql().query_row("SELECT hook_secret FROM host_repo_keys WHERE repo_id = ?", [repo_id], |r| r.get(0)).optional()?;
    if let Some(Some(sealed)) = kept {
        return s.open(&repo_scope("hook", repo_id), &sealed).map_err(|e| Error::Unprocessable(format!("the webhook's secret: {e}")));
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| Error::Internal(anyhow::anyhow!("randomness: {e}")))?;
    let secret = hex::encode(raw);
    let sealed = s.seal(&repo_scope("hook", repo_id), &secret);
    code.db.write(|c| {
        c.execute(
            "INSERT INTO host_repo_keys (repo_id, hook_secret) VALUES (?, ?) ON CONFLICT (repo_id) DO UPDATE SET hook_secret = COALESCE(host_repo_keys.hook_secret, excluded.hook_secret)",
            params![repo_id, sealed],
        )?;
        Ok(())
    })?;
    // Whichever node wrote first decides.
    hook_secret_kept(code, repo_id)?.ok_or_else(|| Error::Internal(anyhow::anyhow!("the webhook's secret wasn't kept")))
}

/// The webhook secret, only if there is one (deliveries are checked against it).
pub(crate) fn hook_secret_kept(code: &Code, repo_id: &str) -> Result<Option<String>> {
    let kept: Option<Option<String>> = code.db.sql().query_row("SELECT hook_secret FROM host_repo_keys WHERE repo_id = ?", [repo_id], |r| r.get(0)).optional()?;
    match kept.flatten() {
        Some(sealed) => Ok(Some(sealer(code)?.open(&repo_scope("hook", repo_id), &sealed).map_err(|e| Error::Unprocessable(format!("the webhook's secret: {e}")))?)),
        None => Ok(None),
    }
}

impl Code {
    /// The owner whose connections `caller` manages: writes are 401/403 to anyone else, reads
    /// 404 (they don't learn what's there).
    fn host_owner(&self, caller: &Caller, owner: &str, write: bool) -> Result<Owner> {
        let o = self.owner_or_404(owner)?;
        if write {
            self.check_manages_owner(caller, &o, "manage the host connections of")?;
        } else if !Self::manages(caller, &o.id) {
            return Err(Error::NotFound(format!("owner {owner}")));
        }
        Ok(o)
    }

    /// `GET /v1/code/owners/{owner}/hosts`: the owner's connections, each with the repos
    /// connected through it.
    pub fn host_connections(&self, caller: &Caller, owner: &str) -> Result<Value> {
        let o = self.host_owner(caller, owner, false)?;
        let list: Vec<Connection> =
            self.db.sql().query(&format!("SELECT {COLS} FROM host_connections WHERE owner_id = ? ORDER BY created_at, id"), [&o.id], row)?.into_iter().flatten().collect();
        let repos = remote_repos(self)?;
        let out: Vec<Value> = list
            .into_iter()
            .map(|c| {
                let names: Vec<String> =
                    repos.iter().filter(|r| remote_of(r).is_some_and(|rm| rm.connection.as_deref() == Some(c.id.as_str()))).map(|r| r.full_name()).collect();
                let mut v = serde_json::to_value(&c).unwrap_or_default();
                v["repos"] = json!(names);
                v
            })
            .collect();
        Ok(json!({ "connections": out }))
    }

    /// `POST /v1/code/owners/{owner}/hosts` `{kind, base_url?, scheme?, username?, workspace?,
    /// token, label?}`: a connection, made only once the host takes the token.
    pub async fn create_host_connection(&self, caller: &Caller, owner: &str, input: &Value) -> Result<Connection> {
        let o = self.host_owner(caller, owner, true)?;
        let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
        let kind = s("kind").and_then(HostKind::parse).ok_or_else(|| Error::Invalid("kind must be gitlab, bitbucket, bitbucket-dc, gitea or azure".into()))?;
        if !kind.takes_token() || kind == HostKind::Git {
            return Err(Error::Invalid(match kind {
                HostKind::GitHub => "GitHub connects through roll's GitHub App (source.github when creating a repo)".into(),
                _ => "a plain git remote's login goes with the repo (source.git when creating it)".into(),
            }));
        }
        let base = match s("base_url").or(kind.default_base_url()) {
            Some(b) => self.check_host_url(b)?.as_str().trim_end_matches('/').to_string(),
            None => return Err(Error::Invalid(format!("{} needs base_url: {}", kind.display(), if kind == HostKind::Azure { "https://dev.azure.com/<organization>" } else { "your server's address" }))),
        };
        let token = s("token").ok_or_else(|| Error::Invalid("token is required".into()))?;
        let username = s("username").map(str::to_string);
        let scheme = s("scheme").map(|v| v.to_ascii_lowercase()).filter(|v| v.len() <= 20);
        let workspace = s("workspace").map(|v| v.chars().take(200).collect::<String>());
        if kind.needs_workspace() && workspace.is_none() {
            return Err(Error::Invalid(format!("{} needs workspace: the one whose repositories it reaches", kind.display())));
        }
        let label = s("label").map(|l| l.chars().take(100).collect::<String>());
        let sealer = sealer(self)?;
        // The host's word that the token works, before anything is kept.
        let login = Login { scheme: scheme.clone(), username: username.clone(), token: Secret::new(token), workspace: workspace.clone() };
        let forge = self.host_forge(kind, &base, Some(login))?;
        forge.repositories(PageRequest { limit: 1, ..Default::default() }).await.map_err(|e| match e {
            code_forge::ForgeError::Unauthorized | code_forge::ForgeError::NotFound => Error::Unprocessable(format!("{} refused the token", kind.display())),
            e @ (code_forge::ForgeError::Transient(_) | code_forge::ForgeError::RateLimited { .. }) => Error::Unprocessable(format!("couldn't reach {}: {e}", kind.display())),
            e => forge_error(e),
        })?;
        // Who it acts as, so what roll writes there is recognised when it comes back. A host that
        // can't answer now is asked again when it's needed; one that can't say at all is noted.
        let (me, account_note, learned_at) = match forge.whoami().await {
            Ok(me) => (Some(me), None, Some(crate::db::now())),
            Err(code_forge::ForgeError::Transient(_) | code_forge::ForgeError::RateLimited { .. }) => (None, None, None),
            Err(e) => (None, Some(never_note(&e)), Some(crate::db::now())),
        };
        let c = Connection {
            id: new_id("hc"),
            owner_id: o.id.clone(),
            kind,
            base_url: base,
            scheme,
            username,
            workspace,
            label,
            created_by: caller.identity(),
            created_at: crate::db::now(),
            account: me.as_ref().map(|m| m.name.chars().take(200).collect()),
            account_note,
            account_id: me.as_ref().and_then(|m| m.id.clone()),
            product: me.and_then(|m| m.product),
            learned_at,
        };
        let sealed = sealer.seal(&token_scope(&c.id), token);
        self.db.write(|db| {
            db.execute(
                "INSERT INTO host_connections (id, owner_id, kind, base_url, scheme, username, workspace, token, label, created_by, created_at, account, account_note, account_id, product, learned_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![c.id, c.owner_id, c.kind.as_str(), c.base_url, c.scheme, c.username, c.workspace, sealed, c.label, c.created_by, c.created_at, c.account, c.account_note, c.account_id, c.product, c.learned_at],
            )?;
            Ok(())
        })?;
        Ok(c)
    }

    /// `DELETE /v1/code/owners/{owner}/hosts/{id}`: the token is forgotten; repos connected
    /// through it stay in roll, disconnected (their mirror paused) until connected again.
    pub fn delete_host_connection(&self, caller: &Caller, owner: &str, id: &str) -> Result<()> {
        let o = self.host_owner(caller, owner, true)?;
        get(self, id)?.filter(|c| c.owner_id == o.id).ok_or_else(|| Error::NotFound(format!("host connection {id}")))?;
        for r in remote_repos(self)?.into_iter().filter(|r| remote_of(r).is_some_and(|rm| rm.connection.as_deref() == Some(id))) {
            super::update_remote(self, &r.id, |rm: &mut Remote| {
                rm.connected = false;
                rm.mirror.state = "paused".into();
                rm.mirror.error = Some("the host connection was removed".into());
            })?;
            super::forget(self, &r.id);
            if self.cluster().is_some() && !self.owns_repo(&r.id) {
                self.kick_owner(&r.id);
            }
        }
        self.db.sql().execute("DELETE FROM host_connections WHERE id = ? AND owner_id = ?", params![id, o.id])?;
        Ok(())
    }

    /// `GET /v1/code/owners/{owner}/hosts/{id}/repos?cursor=&search=&limit=`: what the connection
    /// reaches, for the picker, each with the roll repo it's connected to.
    pub async fn host_connection_repos(&self, caller: &Caller, owner: &str, id: &str, q: &std::collections::HashMap<String, String>) -> Result<Value> {
        let o = self.host_owner(caller, owner, false)?;
        let c = get(self, id)?.filter(|c| c.owner_id == o.id).ok_or_else(|| Error::NotFound(format!("host connection {id}")))?;
        let forge = self.host_forge(c.kind, &c.base_url, Some(login(self, id, &o.id)?))?;
        let limit = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(30).clamp(1, code_forge::MAX_PAGE);
        let page = forge
            .repositories(PageRequest { cursor: q.get("cursor").cloned(), limit, search: q.get("search").cloned().filter(|s| !s.trim().is_empty()) })
            .await
            .map_err(forge_error)?;
        // The owner's own repos only: another owner's connection of the same repository is theirs.
        let connected: Vec<(Remote, String)> =
            remote_repos(self)?.iter().filter(|r| r.owner_id == o.id).filter_map(|r| remote_of(r).filter(|rm| rm.connected).map(|rm| (rm, r.full_name()))).collect();
        let repos: Vec<Value> = page
            .items
            .iter()
            .take(limit)
            .map(|r| {
                json!({
                    "path": r.path.as_str(),
                    "id": r.id,
                    "description": r.description,
                    "private": r.private,
                    "archived": r.archived,
                    "default_branch": r.default_branch,
                    "web_url": r.web_url,
                    "can_push": r.can_push,
                    "connected_repo": connected.iter().find(|(rm, _)| rm.matches(c.kind, &c.base_url, Some(r.id.as_str()), r.path.as_str())).map(|(_, n)| n.clone()),
                })
            })
            .collect();
        Ok(json!({ "repos": repos, "next": page.next }))
    }
}
