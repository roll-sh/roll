//! Enterprise-Managed Authorization, the identity provider's half (docs/accounts.md,
//! "Enterprise-managed authorization"; docs/mcp.md, "Through a person's enterprise sign-in"): MCP's
//! extension that was Cross App Access, the IETF's Identity Assertion JWT Authorization Grant
//! (ID-JAG). A person signed in to roll through a connection whose admin turned it on; roll asks
//! that connection's provider, as roll's own client there, for an ID-JAG naming another app's
//! authorization server (RFC 8693 token exchange of the person's ID token), and roll's MCP gateway
//! trades it there for the person's token.
//!
//! - **What a sign-in keeps.** Only on such a connection: `offline_access` is asked for, and the
//!   provider's refresh token (what mints a fresh ID token: they last about an hour) and the ID
//!   token are kept sealed with `ROLL_SECRET_KEY` on the session's own row, bound to the session,
//!   the person and the connection. The row going (sign-out, back-channel logout, an admin or SCIM
//!   disabling them, deletion, an expired session) takes it with it; the connection removed or its
//!   toggle turned off clears it. It's never answered, logged or `Debug`-printed.
//! - **A provider without refresh tokens**: the ID token from sign-in is used while it has a minute
//!   left, then there's no ID-JAG (the gateway falls back to Connect).
//! - **Every URL is the provider's**, fetched through the guarded client (no private address, no
//!   redirect), its answer bounded. A refusal is roll's words and the provider's error code at
//!   most: nothing else it says is passed on.

use crate::sso::{Connection, Endpoints};
use crate::twofactor::Sealer;
use crate::{Accounts, Error, Result};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub const ID_JAG: &str = "urn:ietf:params:oauth:token-type:id-jag";
const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ID_TOKEN: &str = "urn:ietf:params:oauth:token-type:id_token";
/// An ID token is sent as it is only while it has this long left.
const FRESH_FOR_S: i64 = 60;
/// A token's length at most, and a token endpoint's answer's.
const TOKEN_LEN_MAX: usize = 16 << 10;
const ANSWER_MAX: usize = 64 << 10;

/// What an SSO sign-in keeps for EMA, sealed on its session's row. It has no `Debug`.
pub(crate) struct SsoGrant {
    pub(crate) refresh: Option<String>,
    pub(crate) id_token: String,
    pub(crate) id_exp: i64,
    pub(crate) subject: String,
}

impl std::fmt::Debug for SsoGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SsoGrant([redacted])")
    }
}

impl SsoGrant {
    fn text(&self) -> String {
        json!({ "refresh": self.refresh, "id_token": self.id_token, "id_exp": self.id_exp, "subject": self.subject }).to_string()
    }

    fn parse(text: &str) -> Option<SsoGrant> {
        let v: Value = serde_json::from_str(text).ok()?;
        Some(SsoGrant { refresh: v["refresh"].as_str().map(str::to_string), id_token: v["id_token"].as_str()?.to_string(), id_exp: v["id_exp"].as_i64()?, subject: v["subject"].as_str()?.to_string() })
    }
}

/// What a grant is sealed to: the session, the person and the connection.
pub(crate) fn grant_bound(session: &str, user: &str, connection: &str) -> String {
    format!("sso-grant\n{session}\n{user}\n{connection}")
}

/// A token as a provider may answer one: one line of visible characters, within a length.
pub(crate) fn token_shaped(t: &str) -> bool {
    !t.is_empty() && t.len() <= TOKEN_LEN_MAX && t.bytes().all(|b| (0x21..0x7f).contains(&b))
}

/// What the MCP gateway asks for: an ID-JAG for `audience` (the other app's authorization server)
/// and `resource` (its MCP server), for `user` signed in through `connection`: in `session` (a
/// request in a session of theirs), or in their newest live session from it (a token of theirs,
/// which has no session of its own).
pub struct IdJagAsk<'a> {
    pub user: &'a str,
    pub session: Option<&'a str>,
    pub connection: &'a str,
    pub audience: &'a str,
    pub resource: &'a str,
    pub scope: Option<&'a str>,
}

/// An ID-JAG, and the session whose sign-in it came from. It has no `Debug` that prints it.
pub struct IdJag {
    pub assertion: zeroize::Zeroizing<String>,
    pub session: String,
}

impl std::fmt::Debug for IdJag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IdJag([redacted], {})", self.session)
    }
}

/// Why there's no ID-JAG, in roll's words.
#[derive(Debug)]
pub enum IdJagError {
    /// The person isn't signed in through that connection now (another way, or not at all), or it
    /// doesn't do this: nothing was asked of the provider.
    NotSignedIn(String),
    /// The provider said no (its error code, at most).
    Refused(String),
    /// It couldn't be asked, or answered nothing usable.
    Unreachable(String),
}

/// What ended people's enterprise sign-ins, for whoever holds what was made from them (rolld: the
/// MCP gateway drops the tokens they gave).
#[derive(Clone, Debug)]
pub enum SsoEnded {
    /// One person's session (or every one of a connection's for them) ended.
    Person(String),
    /// A connection was removed, or its admin turned EMA off: everyone's through it.
    Connection(String),
}

pub type OnSsoEnded = Box<dyn Fn(SsoEnded) + Send + Sync>;

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default()
}

/// A provider's error code: a word of RFC 6749's, nothing else it said.
fn error_code(v: &Value) -> String {
    v["error"].as_str().unwrap_or_default().chars().filter(|c| c.is_ascii_lowercase() || *c == '_').take(64).collect()
}

impl Accounts {
    /// Run `f` whenever enterprise sign-ins end (best effort: what it drops is checked on every use too).
    pub fn on_sso_ended(&self, f: OnSsoEnded) {
        self.on_sso_ended.write().unwrap_or_else(|e| e.into_inner()).push(f);
    }

    pub(crate) fn sso_ended(&self, what: SsoEnded) {
        for f in self.on_sso_ended.read().unwrap_or_else(|e| e.into_inner()).iter() {
            f(what.clone());
        }
    }

    /// Keep what a sign-in through an EMA connection gave, sealed on its session's row.
    pub(crate) fn keep_sso_grant(&self, session: &str, user: &str, connection: &str, grant: &SsoGrant) -> Result<()> {
        let sealed = self.sso_grant_sealer()?.seal(&grant_bound(session, user, connection), &grant.text());
        self.db.write(|c| c.execute("UPDATE sessions SET sso_grant = ? WHERE id = ? AND user_id = ? AND sso_connection = ?", params![sealed, session, user, connection]))?;
        Ok(())
    }

    /// A session's grant, sealed again for the session that replaces it (its second factor passed).
    pub(crate) fn reseal_sso_grant(&self, from: &str, to: &str, user: &str, connection: &str, sealed: &str) -> Option<String> {
        let sealer = self.sso_grant_sealer().ok()?;
        let text = sealer.open(&grant_bound(from, user, connection), sealed)?;
        Some(sealer.seal(&grant_bound(to, user, connection), &text))
    }

    /// Whether `session` of `user` still signs them in through `connection` with what EMA needs:
    /// live (as [`Accounts::session_live`] decides), its grant kept, and the connection still
    /// doing EMA. Nothing is cached. Blocking.
    pub fn sso_session_live(&self, user: &str, session: &str, connection: &str) -> Result<bool> {
        let kept = self.db.read(|c| c.query_row("SELECT 1 FROM sessions WHERE id = ? AND user_id = ? AND sso_connection = ? AND sso_grant IS NOT NULL", [session, user, connection], |_| Ok(())).optional())?;
        Ok(kept.is_some() && self.session_live(user, session)? && self.sso_connection(connection).is_ok_and(|c| c.ema))
    }

    /// Whether `user` is signed in through `connection` with what EMA needs: in `session`, or
    /// (`None`) in any session of theirs. Blocking.
    pub fn sso_signed_in(&self, user: &str, session: Option<&str>, connection: &str) -> Result<bool> {
        if let Some(s) = session {
            return self.sso_session_live(user, s, connection);
        }
        let now = self.db.now_ms()?;
        let ids: Vec<String> = self.db.read(|c| c.query("SELECT id FROM sessions WHERE user_id = ? AND sso_connection = ? AND level = 'full' AND sso_grant IS NOT NULL AND expires_at > ? ORDER BY created_at DESC LIMIT 20", params![user, connection, now], |r| r.get(0)))?;
        for id in ids {
            if self.sso_session_live(user, &id, connection)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The session to ask for, its grant opened, and the connection with its client secret: or
    /// why there's none.
    fn ema_session(&self, ask: &IdJagAsk<'_>) -> std::result::Result<(Connection, zeroize::Zeroizing<String>, String, SsoGrant, String), IdJagError> {
        let internal = |e: Error| IdJagError::Unreachable(e.to_string());
        let not = |why: &str| IdJagError::NotSignedIn(why.to_string());
        let conn = self.sso_connection(ask.connection).map_err(|_| not("that enterprise sign-in connection is gone"))?;
        if !conn.ema {
            return Err(not("that enterprise sign-in connection doesn't do enterprise-managed authorization"));
        }
        let now = self.db.now_ms().map_err(|e| internal(e.into()))?;
        let rows: Vec<(String, String)> = self
            .db
            .read(|c| {
                c.query(
                    "SELECT id, sso_grant FROM sessions WHERE user_id = ? AND sso_connection = ? AND level = 'full' AND sso_grant IS NOT NULL AND expires_at > ? ORDER BY created_at DESC, id LIMIT 20",
                    params![ask.user, ask.connection, now],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .map_err(|e| internal(e.into()))?;
        let sealer = self.sso_grant_sealer().map_err(internal)?;
        for (id, sealed) in rows {
            if ask.session.is_some_and(|s| s != id) || !self.session_live(ask.user, &id).map_err(internal)? {
                continue;
            }
            let Some(grant) = sealer.open(&grant_bound(&id, ask.user, ask.connection), &sealed).and_then(|t| SsoGrant::parse(&t)) else { continue };
            // Still the identity this connection links to the person, and still in its domains.
            let provider = format!("sso:{}", ask.connection);
            let linked = self.db.read(|c| c.query_row("SELECT 1 FROM identities WHERE provider = ? AND subject = ? AND user_id = ?", [provider.as_str(), grant.subject.as_str(), ask.user], |_| Ok(())).optional()).map_err(|e| internal(e.into()))?;
            let email = self.user(ask.user).map_err(internal)?.email;
            if linked.is_none() || !self.sso_vouches(ask.connection, &email) {
                return Err(not("your enterprise sign-in no longer vouches for this account"));
            }
            let secret = self.sso_client_secret(ask.connection).map_err(internal)?;
            return Ok((conn, secret, id, grant, sealed));
        }
        Err(not(match ask.session {
            Some(_) => "this session didn't come from that enterprise sign-in",
            None => "you have no live session from that enterprise sign-in",
        }))
    }

    /// One request to the provider's token endpoint as roll's client there (its secret as HTTP
    /// Basic, or in the body), through the guarded client: the status and what it answered.
    async fn provider_token(&self, ep: &Endpoints, conn: &Connection, secret: &str, mut form: Vec<(&str, &str)>) -> std::result::Result<(u16, Value), String> {
        let url = self.sso_url(&ep.token)?;
        if !ep.basic_auth {
            form.extend([("client_id", conn.client_id.as_str()), ("client_secret", secret)]);
        }
        let mut req = self.sso_http.post(url).header("accept", "application/json");
        if ep.basic_auth {
            req = req.basic_auth(&conn.client_id, Some(secret));
        }
        let mut resp = req.form(&form).send().await.map_err(|e| format!("its token endpoint couldn't be reached ({})", if e.is_timeout() { "it timed out" } else { "the connection failed; a private address is never one" }))?;
        let status = resp.status().as_u16();
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| "its token endpoint's answer broke off".to_string())? {
            if buf.len() + chunk.len() > ANSWER_MAX {
                return Err("its token endpoint answered too much".into());
            }
            buf.extend_from_slice(&chunk);
        }
        Ok((status, serde_json::from_slice(&buf).unwrap_or(Value::Null)))
    }

    /// A fresh ID token for the session: its kept one while it has a minute left, else one its
    /// refresh token mints (checked as a sign-in's is, for the same person), kept again.
    async fn fresh_id_token(self: &Arc<Self>, conn: &Connection, secret: &str, session: &str, user: &str, grant: SsoGrant, sealed: &str) -> std::result::Result<String, IdJagError> {
        if grant.id_exp - now_s() > FRESH_FOR_S {
            return Ok(grant.id_token);
        }
        let Some(refresh) = grant.refresh.clone() else { return Err(IdJagError::NotSignedIn("your enterprise sign-in's ID token lapsed, and its provider gave roll nothing to renew it with: sign in again".into())) };
        let ep = self.discover(&conn.issuer).await.map_err(IdJagError::Unreachable)?;
        let (status, answer) = self.provider_token(&ep, conn, secret, vec![("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())]).await.map_err(IdJagError::Unreachable)?;
        if status != 200 {
            let code = error_code(&answer);
            if code == "invalid_grant" {
                // Withdrawn at the provider: what was kept goes (resealed meanwhile or not), and the
                // person signs in again.
                let started = zeroize::Zeroizing::new(grant.text());
                let (id, u, c, old) = (session.to_string(), user.to_string(), conn.id.clone(), sealed.to_string());
                let _ = blocking(self, move |a| {
                    let sealer = a.sso_grant_sealer()?;
                    Ok(a.db.write(|db| swap_grant(db, &sealer, &grant_bound(&id, &u, &c), &id, &old, &started, None))?)
                })
                .await;
            }
            return Err(IdJagError::Refused(format!("the identity provider refused to renew your sign-in ({})", if code.is_empty() { format!("HTTP {status}") } else { code })));
        }
        let id_token = answer["id_token"].as_str().filter(|t| token_shaped(t)).ok_or_else(|| IdJagError::Unreachable("the identity provider renewed your sign-in without an ID token".into()))?.to_string();
        let jwt = roll_oidc::Jwt::parse(&id_token).map_err(|_| IdJagError::Unreachable("the identity provider's ID token doesn't read".into()))?;
        let now = now_s();
        let check = |jwks: &str| roll_oidc::Keys::default().verify(None, Some(jwks), &jwt, &ep.issuer, &conn.client_id, now);
        let jwks = self.keys(&conn.issuer, &ep, false).await.map_err(IdJagError::Unreachable)?;
        if check(&jwks).is_err() {
            let fresh = self.keys(&conn.issuer, &ep, true).await.map_err(IdJagError::Unreachable)?;
            check(&fresh).map_err(|_| IdJagError::Unreachable("the identity provider's renewed ID token doesn't check".into()))?;
        }
        if jwt.str("sub") != Some(grant.subject.as_str()) || (jwt.claims.get("aud").and_then(Value::as_array).is_some_and(|a| a.len() > 1) && jwt.str("azp") != Some(conn.client_id.as_str())) {
            return Err(IdJagError::Unreachable("the identity provider renewed someone else's sign-in".into()));
        }
        let id_exp = jwt.claims.get("exp").and_then(Value::as_i64).unwrap_or(now);
        // A provider that rotates refresh tokens gives a new one; one that doesn't keeps the old.
        let refresh = answer["refresh_token"].as_str().filter(|t| token_shaped(t)).map(str::to_string).or(Some(refresh));
        let started = zeroize::Zeroizing::new(grant.text());
        let renewed = SsoGrant { refresh, id_token: id_token.clone(), id_exp, subject: grant.subject };
        let (a, id, u, c, old) = (self.clone(), session.to_string(), user.to_string(), conn.id.clone(), sealed.to_string());
        let kept = tokio::task::spawn_blocking(move || -> Result<bool> {
            let sealer = a.sso_grant_sealer()?;
            let bound = grant_bound(&id, &u, &c);
            let new = sealer.seal(&bound, &renewed.text());
            // The provider just retired the refresh token the kept grant holds: the renewal
            // replaces it even when a reseal sealed it again meanwhile.
            Ok(a.db.write(|db| swap_grant(db, &sealer, &bound, &id, &old, &started, Some(new.as_str())))?)
        })
        .await;
        match kept {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => tracing::warn!(connection = %conn.id, "accounts: a renewed enterprise sign-in wasn't kept: another renewal of it won"),
            _ => tracing::warn!(connection = %conn.id, "accounts: a renewed enterprise sign-in wasn't kept"),
        }
        Ok(id_token)
    }

    /// An ID-JAG for another app ([`IdJagAsk`]): a fresh ID token of the person's, exchanged at
    /// their connection's provider (RFC 8693) as roll's client there. One exchange per session at a
    /// time on this node, so a rotating refresh token is used once.
    pub async fn id_jag(self: &Arc<Self>, ask: IdJagAsk<'_>) -> std::result::Result<IdJag, IdJagError> {
        let (a, owned) = (self.clone(), (ask.user.to_string(), ask.session.map(str::to_string), ask.connection.to_string()));
        let found = tokio::task::spawn_blocking(move || {
            let (user, session, connection) = &owned;
            a.ema_session(&IdJagAsk { user, session: session.as_deref(), connection, audience: "", resource: "", scope: None })
        })
        .await
        .map_err(|e| IdJagError::Unreachable(e.to_string()))??;
        let (conn, secret, session, _, _) = &found;
        let lock = self.sso_grant_locks.lock().unwrap_or_else(|e| e.into_inner()).entry(session.clone()).or_default().clone();
        let _one = lock.lock().await;
        // Read again under the lock: another exchange may have renewed it meanwhile.
        let (a, owned) = (self.clone(), (ask.user.to_string(), session.clone(), ask.connection.to_string()));
        let (_, _, _, grant, sealed) = tokio::task::spawn_blocking(move || {
            let (user, session, connection) = &owned;
            a.ema_session(&IdJagAsk { user, session: Some(session), connection, audience: "", resource: "", scope: None })
        })
        .await
        .map_err(|e| IdJagError::Unreachable(e.to_string()))??;
        let id_token = self.fresh_id_token(conn, secret, session, ask.user, grant, &sealed).await?;
        let ep = self.discover(&conn.issuer).await.map_err(IdJagError::Unreachable)?;
        let mut form = vec![("grant_type", TOKEN_EXCHANGE), ("requested_token_type", ID_JAG), ("audience", ask.audience), ("resource", ask.resource), ("subject_token", id_token.as_str()), ("subject_token_type", ID_TOKEN)];
        if let Some(s) = ask.scope {
            form.push(("scope", s));
        }
        let (status, answer) = self.provider_token(&ep, conn, secret, form).await.map_err(IdJagError::Unreachable)?;
        self.sso_grant_locks.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, l| Arc::strong_count(l) > 1);
        if status != 200 {
            let code = error_code(&answer);
            return Err(IdJagError::Refused(format!("the identity provider refused an ID-JAG for it ({})", if code.is_empty() { format!("HTTP {status}") } else { code })));
        }
        if answer["issued_token_type"].as_str() != Some(ID_JAG) {
            return Err(IdJagError::Unreachable("the identity provider answered something other than an ID-JAG".into()));
        }
        let assertion = answer["access_token"].as_str().filter(|t| token_shaped(t)).ok_or_else(|| IdJagError::Unreachable("the identity provider answered no usable ID-JAG".into()))?;
        Ok(IdJag { assertion: zeroize::Zeroizing::new(assertion.to_string()), session: session.clone() })
    }
}

/// Replace session `id`'s kept grant `old` (sealed to `bound`) with `new` (none: clear it), inside
/// a write: while it's still `old`, or the same grant (`started`, its text) that a key rotation's
/// reseal sealed again meanwhile. Anything else is another renewal's, which won: `false`.
fn swap_grant(db: &code_sql::Conn<'_>, sealer: &Sealer, bound: &str, id: &str, old: &str, started: &str, new: Option<&str>) -> code_sql::Result<bool> {
    let swap = |was: &str| db.execute("UPDATE sessions SET sso_grant = ? WHERE id = ? AND sso_grant = ?", params![new, id, was]);
    if swap(old)? == 1 {
        return Ok(true);
    }
    let Some(now) = db.query_row("SELECT sso_grant FROM sessions WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten() else { return Ok(false) };
    let same = now != old && sealer.open(bound, &now).and_then(|t| SsoGrant::parse(&t)).is_some_and(|g| g.text() == started);
    Ok(same && swap(&now)? == 1)
}

async fn blocking<T: Send + 'static>(a: &Arc<Accounts>, f: impl FnOnce(&Accounts) -> Result<T> + Send + 'static) -> Result<T> {
    let a = a.clone();
    tokio::task::spawn_blocking(move || f(&a)).await.map_err(|e| Error::Internal(e.to_string()))?
}
