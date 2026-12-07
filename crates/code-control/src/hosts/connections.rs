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
    /// When the host last refused the token (401: revoked, expired), until a call with it works
    /// again or it's replaced ([`Code::replace_host_token`]).
    pub refused_at: Option<i64>,
    /// When the token was last replaced in place.
    pub replaced_at: Option<i64>,
}

const COLS: &str = "id, owner_id, kind, base_url, scheme, username, workspace, label, created_by, created_at, account, account_note, account_id, product, learned_at, refused_at, replaced_at";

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
        refused_at: r.get(15)?,
        replaced_at: r.get(16)?,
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

/// What the host said the connection's token acts as (`Ok`), or why it can't say (`Err`), asked at
/// `asked`: an answer about a token replaced since is the old token's, and is dropped.
pub(crate) fn set_account(code: &Code, id: &str, asked: i64, account: std::result::Result<&code_forge::Me, &str>) -> Result<()> {
    let (name, account_id, product, note) = match account {
        Ok(me) => (Some(me.name.chars().take(200).collect::<String>()), me.id.clone(), me.product.clone(), None),
        Err(why) => (None, None, None, Some(why.to_string())),
    };
    code.db.sql().execute(
        "UPDATE host_connections SET account = ?, account_id = ?, product = COALESCE(?, product), account_note = ?, learned_at = ? \
         WHERE id = ? AND COALESCE(replaced_at, 0) < ?",
        params![name, account_id, product, note, crate::db::now(), id, asked],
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

/// What the host said of a call made with connection `id`'s token, begun at `asked`: a 401 marks
/// the token refused (unless it was replaced since the call began: the refusal was the old
/// token's), and a call that worked clears that (unless the refusal came after the call began: a
/// slow answer from before the token was revoked says nothing about it now).
pub(crate) fn heard<T>(code: &Code, id: &str, asked: i64, answer: &code_forge::Result<T>) {
    let done = match answer {
        Ok(_) => code.db.sql().execute("UPDATE host_connections SET refused_at = NULL WHERE id = ? AND refused_at IS NOT NULL AND refused_at <= ?", params![id, asked]),
        Err(code_forge::ForgeError::Unauthorized) => code.db.sql().execute(
            "UPDATE host_connections SET refused_at = ? WHERE id = ? AND refused_at IS NULL AND COALESCE(replaced_at, 0) < ?",
            params![crate::db::now(), id, asked],
        ),
        Err(_) => return,
    };
    if let Err(e) = done {
        tracing::warn!(connection = %id, error = %e, "noting whether the host took a connection's token");
    }
}

/// A host's refusal of a token being checked, in words for the person who gave it.
fn checked(kind: HostKind, e: code_forge::ForgeError) -> Error {
    match e {
        code_forge::ForgeError::Unauthorized | code_forge::ForgeError::NotFound => Error::Unprocessable(format!("{} refused the token", kind.display())),
        e @ (code_forge::ForgeError::Transient(_) | code_forge::ForgeError::RateLimited { .. }) => Error::Unprocessable(format!("couldn't reach {}: {e}", kind.display())),
        e => forge_error(e),
    }
}

/// How the host's account `me` compares with the one connection `c` was made as.
#[derive(Debug, PartialEq, Eq)]
enum Same {
    /// The same account, by the host's id for it.
    ById,
    /// The same name, and no id to compare: a connection that learned its account before roll
    /// kept the host's id for it (Azure DevOps' until then), whose token was refused before it
    /// could learn it ([`super::trust::account`]).
    ByName,
    /// Another account.
    Other,
    /// The connection never learned its account.
    Unknown,
}

/// By the host's id for the account when both have one (a name can be changed or handed to
/// someone else; on Azure DevOps a tenant's admin does both), else by name.
fn same_account(c: &Connection, me: &code_forge::Me) -> Same {
    match (&c.account_id, &me.id, &c.account) {
        (Some(a), Some(b), _) if a == b => Same::ById,
        (Some(_), Some(_), _) => Same::Other,
        (_, _, Some(a)) if a.eq_ignore_ascii_case(me.name.chars().take(200).collect::<String>().as_str()) => Same::ByName,
        (_, _, Some(_)) => Same::Other,
        (_, _, None) if c.account_id.is_some() => Same::Other,
        (_, _, None) => Same::Unknown,
    }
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
        forge.repositories(PageRequest { limit: 1, ..Default::default() }).await.map_err(|e| checked(kind, e))?;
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
            refused_at: None,
            replaced_at: None,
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

    /// `PUT /v1/code/owners/{owner}/hosts/{id}` `{token, username?, scheme?}`: the connection's
    /// token replaced in place (one the host refused, or rotated), so its repositories stay
    /// connected. The host must take the new token, and it must act as the account the connection
    /// was made as, by the host's id for it: a token of another account would silently re-point
    /// every repository connected through it, and roll would read its own earlier comments and
    /// approvals there as a person's, so that is a new connection and `PUT …/remote` repo by repo.
    /// A GitLab project or group access token is a new bot account every time: the refusal says to
    /// rotate the token instead. A connection that knows only its account's name (no id yet), or
    /// never learned its account (its host couldn't say), needs the new token to reach each of its
    /// repositories as well, as the same repository by the host's id. Bitbucket's workspace and the
    /// base URL stay. Then the repositories are woken: their next look runs now, and their mirrors
    /// retry within their backoff.
    pub async fn replace_host_token(self: &std::sync::Arc<Self>, caller: &Caller, owner: &str, id: &str, input: &Value) -> Result<Connection> {
        let o = self.host_owner(caller, owner, true)?;
        let c = get(self, id)?.filter(|c| c.owner_id == o.id).ok_or_else(|| Error::NotFound(format!("host connection {id}")))?;
        let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
        let token = s("token").ok_or_else(|| Error::Invalid("token is required".into()))?;
        let username = s("username").map(str::to_string).or_else(|| c.username.clone());
        let scheme = s("scheme").map(|v| v.to_ascii_lowercase()).filter(|v| v.len() <= 20).or_else(|| c.scheme.clone());
        let sealer = sealer(self)?;
        let host = match c.product.as_deref() {
            Some("forgejo") => "Forgejo",
            _ => c.kind.display(),
        };
        let login = Login { scheme: scheme.clone(), username: username.clone(), token: Secret::new(token), workspace: c.workspace.clone() };
        let forge = self.host_forge(c.kind, &c.base_url, Some(login))?;
        forge.repositories(PageRequest { limit: 1, ..Default::default() }).await.map_err(|e| checked(c.kind, e))?;
        let (me, never) = match forge.whoami().await {
            Ok(me) => (Some(me), None),
            Err(e @ (code_forge::ForgeError::Transient(_) | code_forge::ForgeError::RateLimited { .. })) => {
                return Err(Error::Unprocessable(format!("couldn't ask {host} which account the token is ({e}): try again")));
            }
            Err(e) => (None, Some(never_note(&e))),
        };
        let was = c.account.as_deref().unwrap_or("the account it was made as");
        match (me.as_ref().map(|m| same_account(&c, m)), c.account.is_some() || c.account_id.is_some()) {
            (Some(Same::ById), _) => {}
            (Some(Same::Other), _) => {
                let m = me.as_ref().expect("compared");
                let now = m.name.as_str();
                return Err(Error::Conflict(if m.bot && c.kind == HostKind::GitLab {
                    format!(
                        "this token is {now}'s on GitLab, a new bot GitLab made for this access token, and the connection is {was}'s: GitLab makes a new bot \
                         for every project or group access token, and roll tells its own comments and approvals on GitLab by the connection's account, so \
                         another bot's token would make roll read its own earlier ones as a person's, and leave its approvals where it can't take them back. \
                         Rotate the connection's token on GitLab instead (Settings → Access tokens → Rotate keeps the same bot) and give roll the rotated \
                         one, or add this token as a new connection and reconnect the repositories through it"
                    )
                } else {
                    format!(
                        "this token is {now}'s on {host}, and the connection is {was}'s: replacing it would move every repository connected through it to \
                         another account. Add it as a new connection and reconnect the repositories you mean to move through it"
                    )
                }));
            }
            (None, true) => {
                return Err(Error::Unprocessable(format!("{host} doesn't say which account this token is, so roll can't tell it's {was}'s")));
            }
            // The same name with no id to compare, or a connection that never learned its account:
            // the new token must also reach every repository connected through it, as the same
            // repository.
            _ => {
                let repos: Vec<Remote> = remote_repos(self)?
                    .iter()
                    .filter(|r| r.owner_id == o.id)
                    .filter_map(remote_of)
                    .filter(|rm| rm.connected && rm.connection.as_deref() == Some(id))
                    .collect();
                for rm in repos {
                    let by = rm.id.clone().unwrap_or_else(|| rm.path.clone());
                    let found = match forge.repository(&code_forge::RepoPath(by)).await {
                        Err(code_forge::ForgeError::Unsupported { .. }) => forge.repository(&rm.repo_path()).await,
                        found => found,
                    };
                    match found {
                        Ok(r) if rm.id.as_deref().is_none_or(|i| i == r.id) => {}
                        Ok(_) | Err(code_forge::ForgeError::NotFound | code_forge::ForgeError::Unauthorized) => {
                            return Err(Error::Conflict(format!(
                                "this token doesn't reach {} on {host} as the connection did, so it may be another account's: add it as a new connection",
                                rm.path
                            )));
                        }
                        Err(e) => return Err(checked(c.kind, e)),
                    }
                }
            }
        }
        let (account, account_id, product) = match &me {
            Some(m) => (Some(m.name.chars().take(200).collect::<String>()), m.id.clone(), m.product.clone()),
            None => (None, None, None),
        };
        let sealed = sealer.seal(&token_scope(id), token);
        let now = crate::db::now();
        self.db.write(|db| {
            db.execute(
                "UPDATE host_connections SET token = ?, scheme = ?, username = ?, account = COALESCE(?, account), account_id = COALESCE(?, account_id), \
                 product = COALESCE(?, product), account_note = ?, learned_at = ?, refused_at = NULL, replaced_at = ? WHERE id = ? AND owner_id = ?",
                params![sealed, scheme, username, account, account_id, product, never, now, now, id, o.id],
            )?;
            Ok(())
        })?;
        for r in remote_repos(self)?.into_iter().filter(|r| remote_of(r).is_some_and(|rm| rm.connected && rm.connection.as_deref() == Some(id))) {
            super::trust::forget(self, &r.id);
            if self.cluster().is_some() && !self.owns_repo(&r.id) {
                self.kick_owner(&r.id);
                continue;
            }
            super::resume(self, &r);
            if r.import.as_ref().and_then(|i| i["state"].as_str()) == Some("done") && tokio::runtime::Handle::try_current().is_ok() {
                let (code, repo) = (self.clone(), r.id.clone());
                tokio::spawn(async move {
                    if let Some(Err(e)) = code.while_owner(&repo, super::sync::reconcile(&code, &repo)).await {
                        tracing::warn!(repo = %repo, error = %e, "reconciling with the host after its token was replaced");
                    }
                });
            }
        }
        get(self, id)?.ok_or_else(|| Error::NotFound(format!("host connection {id}")))
    }

    /// `GET /v1/code/owners/{owner}/hosts/{id}/repos?cursor=&search=&limit=`: what the connection
    /// reaches, for the picker, each with the roll repo it's connected to.
    pub async fn host_connection_repos(&self, caller: &Caller, owner: &str, id: &str, q: &std::collections::HashMap<String, String>) -> Result<Value> {
        let o = self.host_owner(caller, owner, false)?;
        let c = get(self, id)?.filter(|c| c.owner_id == o.id).ok_or_else(|| Error::NotFound(format!("host connection {id}")))?;
        let forge = self.host_forge(c.kind, &c.base_url, Some(login(self, id, &o.id)?))?;
        let limit = q.get("limit").and_then(|l| l.parse().ok()).unwrap_or(30).clamp(1, code_forge::MAX_PAGE);
        let asked = crate::db::now();
        let page = forge.repositories(PageRequest { cursor: q.get("cursor").cloned(), limit, search: q.get("search").cloned().filter(|s| !s.trim().is_empty()) }).await;
        heard(self, id, asked, &page);
        let page = page.map_err(forge_error)?;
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
