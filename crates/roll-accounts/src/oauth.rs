//! Sign-in with GitHub (OAuth 2.0) and Google (OpenID Connect), both with state and PKCE (S256).
//!
//! - The state row is single use, lives 10 minutes, and is bound to the browser that started
//!   the flow by a cookie (only its hash is stored): a callback URL carried to another browser
//!   does nothing.
//! - Only verified emails count: GitHub's primary verified email (`GET /user/emails`), Google's
//!   ID token with `email_verified` true. Google's ID token comes straight from its token
//!   endpoint over TLS, so its signature isn't checked (OpenID Connect Core 3.1.3.7); its
//!   issuer, audience, expiry and nonce are.
//! - An identity no account has never joins an account by email: linking needs the person
//!   signed in (`intent: link`).
//! - A signed-in person confirms it's them with an identity already theirs (`intent: confirm`,
//!   sudo mode): it proves their session, and signs nobody in and links nothing.

use crate::{Accounts, Error, MINUTE, NewUser, Result, Secret, normalize_email, random, sha256_hex};
use base64::Engine as _;
use code_sql::{OptionalExtension, params};
use serde_json::Value;
use roll_crypto::sha2::{Digest, Sha256};

const STATE_TTL_MS: i64 = 10 * MINUTE;
/// The most we read of a provider's answer.
const MAX_BODY: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Github,
    Google,
}

impl Provider {
    pub fn parse(s: &str) -> Option<Provider> {
        match s {
            "github" => Some(Provider::Github),
            "google" => Some(Provider::Google),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Github => "github",
            Provider::Google => "google",
        }
    }
}

/// An OAuth client: its id, and its secret (never shown).
#[derive(Clone, Debug)]
pub struct OAuthApp {
    pub client_id: String,
    pub client_secret: Secret,
}

/// A provider's client and endpoints (the real ones by default; tests point them at fakes).
#[derive(Clone, Debug)]
pub struct ProviderConfig {
    pub provider: Provider,
    pub app: OAuthApp,
    pub authorize_url: String,
    pub token_url: String,
    /// GitHub: the REST API (`https://api.github.com`). Google: the ID token's issuer.
    pub api_url: String,
}

impl ProviderConfig {
    pub fn new(provider: Provider, app: OAuthApp) -> ProviderConfig {
        let (authorize_url, token_url, api_url) = match provider {
            Provider::Github => ("https://github.com/login/oauth/authorize", "https://github.com/login/oauth/access_token", "https://api.github.com"),
            Provider::Google => ("https://accounts.google.com/o/oauth2/v2/auth", "https://oauth2.googleapis.com/token", "https://accounts.google.com"),
        };
        ProviderConfig { provider, app, authorize_url: authorize_url.into(), token_url: token_url.into(), api_url: api_url.into() }
    }
}

/// A flow just started: where to send the browser, and the browser-binding cookie's value.
pub(crate) struct Started {
    pub url: String,
    pub browser: String,
}

/// How a callback ended well.
pub(crate) enum Finished {
    /// Sign the browser in as this user (`new`: made now from an invite, `invite`; by SSO's
    /// provisioning, `provisioned`; or an account linked now by its email, `linked`).
    /// `sid`: an SSO provider's own session id for it (OIDC Back-Channel Logout ends it by that).
    /// `grant`: what an SSO connection doing enterprise-managed authorization keeps on the session.
    SignIn { user: String, return_to: String, new: Option<&'static str>, sid: Option<String>, grant: Option<crate::ema::SsoGrant> },
    /// The identity is now linked to the signed-in user.
    Linked { return_to: String },
    /// The provider vouched for `user` again (sudo mode): their session is proved by the callback,
    /// which knows it.
    Confirmed { user: String, return_to: String },
    /// A visitor's sign-in ([`VisitGate`]): no account, no session of roll's; the browser goes
    /// on to `to`.
    Visit { to: String },
}

/// The `back` a visitor's sign-in carries: a failure is a page of roll's, never the dashboard's
/// sign-in screen (they have no account).
pub(crate) const VISIT_BACK: &str = "!visit";

/// Someone a provider vouched for, signing in only to visit what another product gates
/// (`intent: visit`; roll apps' `access.sso`): never an account of roll's.
#[derive(Clone, Debug)]
pub struct Visitor {
    /// `github` or `google`.
    pub provider: String,
    /// The provider's own id for them.
    pub subject: String,
    /// Verified, lower case.
    pub email: String,
    /// GitHub's login, or the email.
    pub login: String,
    /// GitHub organisations they're a member of (lower case), when the sign-in asked
    /// (`read:org`); otherwise none.
    pub orgs: Vec<String>,
    /// Google's `hd`: the Workspace domain the account belongs to (none for a consumer account,
    /// whatever its email).
    pub hosted_domain: Option<String>,
    /// For an organisation's SSO connection (`provider` "sso"): the groups its ID token names
    /// (`groups`: Okta's, Entra ID's when it sends names), lower case; otherwise none.
    pub groups: Vec<String>,
}

/// Where a visitor's sign-in goes (rolld: roll apps). `request` is what the product put in the
/// start's `r`, untouched; the answer is where to send the browser, or why not (shown to them).
#[async_trait::async_trait]
pub trait VisitGate: Send + Sync {
    async fn admit(&self, request: &str, who: &Visitor) -> std::result::Result<String, String>;
    /// Whether `request` is one the product made and that's still good (its signature and
    /// time), checked before a public start costs anything: a throttle or a state row.
    async fn plausible(&self, _request: &str) -> bool {
        true
    }
}

/// A callback's state row, used up.
pub(crate) struct State {
    pub intent: String,
    pub user_id: Option<String>,
    pub invite_id: Option<String>,
    pub verifier: String,
    pub nonce: String,
    pub return_to: String,
}

/// What the provider says about the person, with a verified email.
struct Verified {
    subject: String,
    email: String,
    login: String,
    name: Option<String>,
    /// GitHub's organisations, read only for a visitor's sign-in that asked.
    orgs: Vec<String>,
    /// Google's `hd` claim, lower case.
    hosted_domain: Option<String>,
}

/// What a signed-in person starts a provider's flow for: linking it to their account, or confirming
/// it's them with one already linked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum For {
    Link,
    Confirm,
}

impl For {
    pub(crate) fn intent(self) -> &'static str {
        match self {
            For::Link => "link",
            For::Confirm => "confirm",
        }
    }

    /// Where it lands when the caller names nowhere: `/signin?step=confirmed` closes its window.
    pub(crate) fn lands(self) -> &'static str {
        match self {
            For::Link => "/dashboard/account",
            For::Confirm => "/signin?step=confirmed",
        }
    }
}

/// A confirmation's end: `holder` (whose identity the provider vouched for) is the person who asked.
pub(crate) fn confirmed(holder: Option<String>, st: State) -> Result<Finished> {
    match (holder, st.user_id) {
        (Some(h), Some(u)) if h == u => Ok(Finished::Confirmed { user: u, return_to: st.return_to }),
        _ => Err(Error::BadRequest("that isn't the account you're signed in with".into(), Some("other_account"))),
    }
}

/// `return_to` if it's a path on the dashboard (`/…`, not `//…` or `/\…`), else `default`.
pub(crate) fn safe_return(return_to: Option<&str>, default: &str) -> String {
    match return_to.map(str::trim) {
        Some(p) if p.starts_with('/') && !p.starts_with("//") && !p.starts_with("/\\") && p.len() <= 512 && !p.bytes().any(|b| b.is_ascii_control()) => p.to_string(),
        _ => default.to_string(),
    }
}

pub(crate) fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// Sign-ins with a provider that one network (an IPv4 /24, an IPv6 /48) starts in a minute: each is a row, and one more question to
/// the provider when it comes back.
const STARTS_PER_NETWORK: u32 = 300;

impl Accounts {
    /// Whether somebody from `ip` may start one more.
    pub(crate) fn may_start(&self, ip: Option<std::net::IpAddr>) -> Result<()> {
        match ip.is_none_or(|ip| self.starts.allow(&crate::places::network_of(ip), STARTS_PER_NETWORK)) {
            true => Ok(()),
            false => Err(Error::Unavailable("too many sign-ins from this network: try again in a minute".into(), "too_many_requests")),
        }
    }

    /// Start a sign-in (`person: None`), or what the signed-in person does with the provider.
    pub(crate) fn oauth_start(&self, p: Provider, person: Option<(&str, For)>, invite: Option<&str>, return_to: Option<&str>) -> Result<Started> {
        let cfg = self.config.provider(p).ok_or_else(|| Error::NotFound(format!("sign-in with {} isn't configured", p.as_str())))?;
        let invite_id = match invite.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => Some(self.valid_invite(t)?.ok_or_else(|| Error::BadRequest("the invite is used, revoked or expired".into(), Some("invite_invalid")))?.0),
            None => None,
        };
        let (state, verifier, nonce, browser) = (hex::encode(random::<32>()), b64url(&random::<32>()), hex::encode(random::<16>()), hex::encode(random::<32>()));
        let intent = person.map_or("signin", |(_, what)| what.intent());
        let return_to = safe_return(return_to, person.map_or("/dashboard", |(_, what)| what.lands()));
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            // Old, unused states go with each new one: the table stays small without a sweeper.
            c.execute("DELETE FROM oauth_states WHERE expires_at <= ?", [now])?;
            c.execute(
                "INSERT INTO oauth_states (state_hash, provider, intent, user_id, invite_id, verifier, nonce, browser_hash, return_to, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![sha256_hex(&state), p.as_str(), intent, person.map(|(u, _)| u), invite_id, verifier, nonce, sha256_hex(&browser), return_to, now, now + STATE_TTL_MS],
            )
        })?;
        let mut url = url::Url::parse(&cfg.authorize_url).map_err(|e| Error::Internal(format!("{} authorize URL: {e}", p.as_str())))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("client_id", &cfg.app.client_id)
                .append_pair("redirect_uri", &self.redirect_uri(p))
                .append_pair("state", &state)
                .append_pair("code_challenge", &b64url(&Sha256::digest(verifier.as_bytes())))
                .append_pair("code_challenge_method", "S256");
            match p {
                Provider::Github => q.append_pair("scope", "read:user user:email").append_pair("allow_signup", "false"),
                Provider::Google => q.append_pair("scope", "openid email profile").append_pair("nonce", &nonce).append_pair("prompt", "select_account"),
            };
        }
        Ok(Started { url: url.into(), browser })
    }

    /// Start a visitor's sign-in (`GET …/oauth/{provider}/visit?r=…`): `request` is the product's,
    /// handed back to the [`VisitGate`] untouched; `orgs`: GitHub asks to read their
    /// organisations too.
    pub(crate) fn oauth_visit_start(&self, p: Provider, request: &str, orgs: bool) -> Result<Started> {
        let cfg = self.config.provider(p).ok_or_else(|| Error::NotFound(format!("sign-in with {} isn't configured", p.as_str())))?;
        if request.is_empty() || request.len() > 2048 || !request.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b)) {
            return Err(Error::BadRequest("r is the product's request, as it gave it".into(), None));
        }
        let orgs = orgs && p == Provider::Github;
        let (state, verifier, nonce, browser) = (hex::encode(random::<32>()), b64url(&random::<32>()), hex::encode(random::<16>()), hex::encode(random::<32>()));
        let intent = if orgs { "visit_orgs" } else { "visit" };
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.execute("DELETE FROM oauth_states WHERE expires_at <= ?", [now])?;
            c.execute(
                "INSERT INTO oauth_states (state_hash, provider, intent, user_id, invite_id, verifier, nonce, browser_hash, return_to, created_at, expires_at) VALUES (?, ?, ?, NULL, NULL, ?, ?, ?, ?, ?, ?)",
                params![sha256_hex(&state), p.as_str(), intent, verifier, nonce, sha256_hex(&browser), request, now, now + STATE_TTL_MS],
            )
        })?;
        let mut url = url::Url::parse(&cfg.authorize_url).map_err(|e| Error::Internal(format!("{} authorize URL: {e}", p.as_str())))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("client_id", &cfg.app.client_id)
                .append_pair("redirect_uri", &self.redirect_uri(p))
                .append_pair("state", &state)
                .append_pair("code_challenge", &b64url(&Sha256::digest(verifier.as_bytes())))
                .append_pair("code_challenge_method", "S256");
            match p {
                Provider::Github => q.append_pair("scope", if orgs { "read:user user:email read:org" } else { "read:user user:email" }).append_pair("allow_signup", "false"),
                Provider::Google => q.append_pair("scope", "openid email profile").append_pair("nonce", &nonce).append_pair("prompt", "select_account"),
            };
        }
        Ok(Started { url: url.into(), browser })
    }

    fn redirect_uri(&self, p: Provider) -> String {
        format!("{}/v1/accounts/oauth/{}/callback", self.config.api_url, p.as_str())
    }

    /// Use up a state for the provider named so (`github`, `sso:<id>`), bound to whichever of
    /// `browsers` (the browser's sign-in and visit cookies) started it.
    pub(crate) fn take_state_any(&self, provider: &str, state: &str, browsers: &[Option<String>; 2]) -> Result<State> {
        let now = self.db.now_ms()?;
        let bad = || Error::BadRequest("the sign-in expired or came from another browser; start again".into(), Some("state"));
        let hash = sha256_hex(state);
        let row = self.db.write(|c| {
            let row = c
                .query_row(
                    "SELECT intent, user_id, invite_id, verifier, nonce, browser_hash, return_to, expires_at FROM oauth_states WHERE state_hash = ? AND provider = ?",
                    [hash.as_str(), provider],
                    |r| {
                        Ok((
                            State { intent: r.get(0)?, user_id: r.get(1)?, invite_id: r.get(2)?, verifier: r.get(3)?, nonce: r.get(4)?, return_to: r.get(6)? },
                            r.get::<_, String>(5)?,
                            r.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()?;
            if row.is_some() {
                c.execute("DELETE FROM oauth_states WHERE state_hash = ?", [hash.as_str()])?;
            }
            Ok::<_, Error>(row)
        })?;
        let Some((st, browser_hash, expires)) = row else { return Err(bad()) };
        let same_browser = browsers.iter().flatten().any(|b| roll_auth::constant_eq(sha256_hex(b).as_bytes(), browser_hash.as_bytes()));
        if expires <= now || !same_browser {
            return Err(bad());
        }
        Ok(st)
    }

    /// Finish a flow: check the state, trade the code, read the verified identity, and sign in
    /// or link. `Err` carries the `?error=` code; the second value is where to send the browser.
    /// `browsers`: the binding cookies the browser holds (a sign-in's, a visit's); the state's
    /// must be one of them.
    pub(crate) async fn oauth_callback(self: &std::sync::Arc<Self>, p: Provider, code: &str, state: &str, browsers: [Option<String>; 2]) -> (Result<Finished>, String) {
        let fallback = "/signin".to_string();
        let this = self.clone();
        let (state, code_owned) = (state.to_string(), code.to_string());
        let st = match tokio::task::spawn_blocking(move || this.take_state_any(p.as_str(), &state, &browsers)).await {
            Ok(Ok(st)) => st,
            Ok(Err(e)) => return (Err(e), fallback),
            Err(e) => return (Err(Error::Internal(e.to_string())), fallback),
        };
        let visit = st.intent.starts_with("visit");
        let back = if matches!(st.intent.as_str(), "link" | "confirm") { st.return_to.clone() } else if visit { VISIT_BACK.to_string() } else { fallback };
        let verified = match self.verified_identity(p, &code_owned, &st).await {
            Ok(v) => v,
            Err(e) => {
                tracing::info!(provider = p.as_str(), error = %e, "accounts: sign-in with the provider failed");
                return (Err(e), back);
            }
        };
        if visit {
            let Some(gate) = self.visit_gate() else { return (Err(Error::NotFound("nothing here takes visitors' sign-ins".into())), back) };
            let who = Visitor { provider: p.as_str().into(), subject: verified.subject, email: verified.email, login: verified.login, orgs: verified.orgs, hosted_domain: verified.hosted_domain, groups: Vec::new() };
            let done = match gate.admit(&st.return_to, &who).await {
                Ok(to) => Ok(Finished::Visit { to }),
                Err(why) => Err(Error::Forbidden(why, "visit_denied")),
            };
            return (done, back);
        }
        let this = self.clone();
        let done = tokio::task::spawn_blocking(move || this.finish(p, st, verified)).await.unwrap_or_else(|e| Err(Error::Internal(e.to_string())));
        (done, back)
    }

    fn finish(&self, p: Provider, st: State, v: Verified) -> Result<Finished> {
        let provider = p.as_str();
        let linked_to = self.db.read(|c| c.query_row("SELECT user_id FROM identities WHERE provider = ? AND subject = ?", [provider, v.subject.as_str()], |r| r.get::<_, String>(0)).optional())?;
        if st.intent == "confirm" {
            return confirmed(linked_to, st);
        }
        if st.intent == "link" {
            let user = st.user_id.ok_or_else(|| Error::BadRequest("sign in first".into(), Some("state")))?;
            let elsewhere = || Error::BadRequest("this identity belongs to another account".into(), Some("linked_elsewhere"));
            let now = self.db.now_ms()?;
            // One write: who has the identity, whether the user may still link, and the link. Two
            // accounts linking the same identity at once can't both win (the loser's write fails
            // and keeps its old link).
            self.db.write(|c| {
                let enabled = c.query_row("SELECT disabled FROM users WHERE id = ?", [user.as_str()], |r| r.get::<_, bool>(0)).optional()?;
                if enabled != Some(false) {
                    return Err(Error::Forbidden("this account is disabled".into(), "disabled"));
                }
                let holder = c.query_row("SELECT user_id FROM identities WHERE provider = ? AND subject = ?", [provider, v.subject.as_str()], |r| r.get::<_, String>(0)).optional()?;
                match holder {
                    Some(other) if other != user => Err(elsewhere()),
                    Some(_) => {
                        c.execute("UPDATE identities SET login = ? WHERE provider = ? AND subject = ? AND login <> ?", params![v.login, provider, v.subject, v.login])?;
                        Ok(())
                    }
                    None => {
                        // One identity per provider per user: a new link replaces the old one.
                        c.execute("DELETE FROM identities WHERE user_id = ? AND provider = ?", [user.as_str(), provider])?;
                        let n = c.execute(
                            "INSERT INTO identities (provider, subject, user_id, email, login, created_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (provider, subject) DO NOTHING",
                            params![provider, v.subject, user, v.email, v.login, now],
                        )?;
                        if n == 0 { Err(elsewhere()) } else { Ok(()) }
                    }
                }
            })?;
            return Ok(Finished::Linked { return_to: st.return_to });
        }
        if let Some(user) = linked_to {
            // A login renamed at the provider since: the name roll knows them by follows it.
            self.db.write(|c| c.execute("UPDATE identities SET login = ? WHERE provider = ? AND subject = ? AND login <> ?", params![v.login, provider, v.subject, v.login]).map(|_| ()))?;
            return Ok(Finished::SignIn { user, return_to: st.return_to, new: None, sid: None, grant: None });
        }
        if let Some(invite) = &st.invite_id {
            let hint = (p == Provider::Github).then_some(v.login.as_str());
            let user = self.create_user(NewUser { invite_id: invite, email: &v.email, hint, name: v.name.as_deref(), identity: Some((provider, &v.subject, &v.login)) })?;
            return Ok(Finished::SignIn { user, return_to: st.return_to, new: Some("invite"), sid: None, grant: None });
        }
        if self.db.read(|c| c.query_row("SELECT 1 FROM users WHERE email = ?", [v.email.as_str()], |_| Ok(())).optional())?.is_some() {
            return Err(Error::BadRequest("an account has this email: sign in another way, then link it in settings".into(), Some("link_required")));
        }
        let policy = self.domain_policy()?;
        if !policy.allows(&v.email) {
            return Err(policy.refusal());
        }
        let hint = (p == Provider::Github).then_some(v.login.as_str());
        // An admin added this address: the provider verified it, which is what the invite asks.
        if let Some(invite) = self.invite_for(&v.email)? {
            let user = self.create_user(NewUser { invite_id: &invite, email: &v.email, hint, name: v.name.as_deref(), identity: Some((provider, &v.subject, &v.login)) })?;
            return Ok(Finished::SignIn { user, return_to: st.return_to, new: Some("invite"), sid: None, grant: None });
        }
        // Their domain lets people join. The domain is all that vouches for them, so the address
        // must be theirs today: Google says so when its Workspace for that domain signed them in
        // (`hd`). An address GitHub or a personal Google account verified once may be long gone,
        // so those join with a link by email first.
        if policy.joins(&v.email) {
            let domain = v.email.rsplit_once('@').map(|(_, d)| d).unwrap_or_default();
            if p == Provider::Google && v.hosted_domain.as_deref() == Some(domain) {
                let user = self.provision_user(&v.email, v.name.as_deref(), Some((provider, &v.subject, &v.login)), "domain", None)?;
                return Ok(Finished::SignIn { user, return_to: st.return_to, new: Some("joined"), sid: None, grant: None });
            }
            return Err(Error::BadRequest("the first sign-in is by a link to your email: link this provider in settings afterwards".into(), Some("email_first")));
        }
        // The beta: in if an admin let this address in, else on the list (`beta_requested`).
        if policy.beta {
            let user = self.beta_join(&v.email, v.name.as_deref(), Some((provider, &v.subject, &v.login)))?;
            return Ok(Finished::SignIn { user, return_to: st.return_to, new: Some("beta"), sid: None, grant: None });
        }
        Err(Error::BadRequest("no account has this identity, and nobody added its address".into(), Some("not_invited")))
    }

    async fn verified_identity(&self, p: Provider, code: &str, st: &State) -> Result<Verified> {
        let cfg = self.config.provider(p).ok_or_else(|| Error::NotFound(format!("sign-in with {} isn't configured", p.as_str())))?;
        let failed = |what: &str| Error::BadRequest(format!("{}: {what}", p.as_str()), Some("provider"));
        let redirect = self.redirect_uri(p);
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect.as_str()),
            ("client_id", cfg.app.client_id.as_str()),
            ("client_secret", cfg.app.client_secret.expose()),
            ("code_verifier", st.verifier.as_str()),
        ];
        let resp = self.http.post(&cfg.token_url).header("accept", "application/json").form(&form).send().await.map_err(|e| failed(&format!("token endpoint: {}", e.without_url())))?;
        let token = read_json(resp).await.map_err(|e| failed(&e))?;
        let access = token.get("access_token").and_then(Value::as_str).filter(|t| !t.is_empty()).ok_or_else(|| failed("no access token"))?;
        match p {
            Provider::Github => {
                let get = |path: &str| self.http.get(format!("{}{path}", cfg.api_url.trim_end_matches('/'))).bearer_auth(access).header("accept", "application/vnd.github+json").send();
                let user = read_json(get("/user").await.map_err(|e| failed(&e.without_url().to_string()))?).await.map_err(|e| failed(&e))?;
                let emails = read_json(get("/user/emails").await.map_err(|e| failed(&e.without_url().to_string()))?).await.map_err(|e| failed(&e))?;
                let subject = user.get("id").and_then(Value::as_u64).ok_or_else(|| failed("no user id"))?.to_string();
                let login = user.get("login").and_then(Value::as_str).unwrap_or_default().to_string();
                let primary = emails.as_array().into_iter().flatten().find(|e| e.get("primary").and_then(Value::as_bool) == Some(true) && e.get("verified").and_then(Value::as_bool) == Some(true));
                let email = primary.and_then(|e| e.get("email")).and_then(Value::as_str).ok_or_else(|| Error::BadRequest("GitHub has no verified primary email for this account".into(), Some("unverified_email")))?;
                let name = user.get("name").and_then(Value::as_str).map(str::to_string);
                // A visitor's sign-in that asked: the organisations they're a member of (the
                // first hundred), by login.
                let orgs = match st.intent == "visit_orgs" {
                    true => {
                        let list = read_json(get("/user/orgs?per_page=100").await.map_err(|e| failed(&e.without_url().to_string()))?).await.map_err(|e| failed(&e))?;
                        list.as_array().into_iter().flatten().filter_map(|o| o.get("login").and_then(Value::as_str)).map(str::to_ascii_lowercase).take(100).collect()
                    }
                    false => Vec::new(),
                };
                Ok(Verified { subject, email: normalize_email(email)?, login, name, orgs, hosted_domain: None })
            }
            Provider::Google => {
                let id_token = token.get("id_token").and_then(Value::as_str).ok_or_else(|| failed("no ID token"))?;
                let claims = id_token.split('.').nth(1).and_then(|p| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()).ok_or_else(|| failed("an unreadable ID token"))?;
                let s = |k: &str| claims.get(k).and_then(Value::as_str);
                let issuer = cfg.api_url.trim_end_matches('/');
                let iss_ok = s("iss").is_some_and(|i| i == issuer || Some(i) == issuer.strip_prefix("https://"));
                let aud_ok = match claims.get("aud") {
                    Some(Value::String(a)) => *a == cfg.app.client_id,
                    Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(cfg.app.client_id.as_str())),
                    _ => false,
                };
                let now_s = self.db.now_ms()? / 1000;
                let exp_ok = claims.get("exp").and_then(Value::as_i64).is_some_and(|e| e > now_s);
                let nonce_ok = s("nonce").is_some_and(|n| roll_auth::constant_eq(n.as_bytes(), st.nonce.as_bytes()));
                if !(iss_ok && aud_ok && exp_ok && nonce_ok) {
                    return Err(failed("the ID token isn't for this sign-in"));
                }
                let verified = matches!(claims.get("email_verified"), Some(Value::Bool(true))) || s("email_verified") == Some("true");
                let email = s("email").filter(|_| verified).ok_or_else(|| Error::BadRequest("Google has no verified email for this account".into(), Some("unverified_email")))?;
                let subject = s("sub").filter(|x| !x.is_empty()).ok_or_else(|| failed("no subject"))?.to_string();
                let email = normalize_email(email)?;
                Ok(Verified { subject, login: email.clone(), email, name: s("name").map(str::to_string), orgs: Vec::new(), hosted_domain: s("hd").map(str::to_ascii_lowercase) })
            }
        }
    }
}

/// A provider's JSON answer, at most [`MAX_BODY`] bytes; a non-2xx status or an `error` field
/// is an error (its text, never a token).
pub(crate) async fn read_json(mut resp: reqwest::Response) -> std::result::Result<Value, String> {
    let status = resp.status();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        if body.len() + chunk.len() > MAX_BODY {
            return Err("the answer is too big".into());
        }
        body.extend_from_slice(&chunk);
    }
    let v: Value = serde_json::from_slice(&body).map_err(|_| format!("HTTP {status}: not JSON"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        return Err(format!("refused: {}", e.chars().take(100).collect::<String>()));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_paths_stay_on_the_dashboard() {
        assert_eq!(safe_return(Some("/dashboard/code?x=1"), "/d"), "/dashboard/code?x=1");
        for bad in ["//evil.example", "https://evil.example", "/\\evil.example", "dashboard", ""] {
            assert_eq!(safe_return(Some(bad), "/d"), "/d", "{bad}");
        }
    }
}
