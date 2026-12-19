//! A person's own authorization of the App: GitHub's web flow for a GitHub App ("user access
//! tokens"), and the calls roll makes with such a token. A user token reaches only what the App
//! is installed on *and* the person can reach, so it proves which repositories are theirs to
//! pick from (an installation token proves nothing about who's asking).
//!
//! Every call here is impatient (a person waits): a rate limit is [`Error::RateLimited`] at once,
//! nothing is retried, and every answer is read up to [`USER_BYTES`].

use crate::client::{API_VERSION, decode, error_message, read_capped};
use crate::config::percent_encode;
use crate::model::{Installation, Repository};
use crate::{Error, GitHub, ListPage, Result};
use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use serde::Deserialize;
use serde_json::{Value, json};

/// The most one answer to a person's token is read to.
pub const USER_BYTES: usize = 4 << 20;

/// A person's tokens from the web flow (or a refresh). Its `Debug` shows neither token.
#[derive(Clone)]
pub struct UserToken {
    pub access_token: String,
    /// Unix seconds; `None` when the App's tokens don't expire.
    pub expires_at: Option<u64>,
    pub refresh_token: Option<String>,
    /// Unix seconds.
    pub refresh_expires_at: Option<u64>,
}

impl std::fmt::Debug for UserToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserToken")
            .field("access_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("refresh_expires_at", &self.refresh_expires_at)
            .finish()
    }
}

/// Who a user token belongs to (`GET /user`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct GitHubUser {
    pub id: u64,
    pub login: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// A person's membership of an organisation.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct OrgMembership {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub state: String,
}

impl OrgMembership {
    /// An active owner of the organisation: who may install the App there.
    pub fn admin(&self) -> bool {
        self.role == "admin" && self.state == "active"
    }
}

/// GitHub's answer at the token endpoint: tokens, or an `error` (still a 200).
#[derive(Deserialize)]
struct Grant {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    refresh_token_expires_in: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

/// How a request to GitHub authenticates.
enum As<'a> {
    /// A person's user access token.
    User(&'a str),
    /// The App's client id and secret (Basic): revoking a token.
    Client,
    /// Nothing in a header: the token endpoint takes the client secret in its body.
    Nobody,
}

impl GitHub {
    /// Trade the web flow's `code` for a person's tokens (`POST {web}/login/oauth/access_token`).
    /// `redirect_uri` must be the one the authorize URL named.
    pub async fn exchange_code(&self, code: &str, redirect_uri: &str) -> Result<UserToken> {
        let (id, secret) = self.client_credentials()?;
        let body = json!({ "client_id": id, "client_secret": secret, "code": code, "redirect_uri": redirect_uri });
        self.token_endpoint(&body).await
    }

    /// A fresh pair for a refresh token (each refresh token works once).
    pub async fn refresh_user_token(&self, refresh_token: &str) -> Result<UserToken> {
        let (id, secret) = self.client_credentials()?;
        let body = json!({ "client_id": id, "client_secret": secret, "grant_type": "refresh_token", "refresh_token": refresh_token });
        self.token_endpoint(&body).await
    }

    /// Revoke a person's token at GitHub (`DELETE /applications/{client_id}/token`).
    pub async fn revoke_user_token(&self, access_token: &str) -> Result<()> {
        let (id, _) = self.client_credentials()?;
        let url = format!("{}/applications/{}/token", self.config.api_base, percent_encode(id));
        match self.user_call(As::Client, Method::DELETE, &url, Some(&json!({ "access_token": access_token }))).await {
            Err(e) if e.is_not_found() => Ok(()),
            r => r.map(|_| ()),
        }
    }

    /// Who the token belongs to.
    pub async fn user(&self, token: &str) -> Result<GitHubUser> {
        let url = format!("{}/user", self.config.api_base);
        decode(&self.user_call(As::User(token), Method::GET, &url, None).await?.0)
    }

    /// The App's installations the person can reach (`GET /user/installations`), first page of
    /// 100, with whether there are more.
    pub async fn user_installations(&self, token: &str) -> Result<ListPage<Installation>> {
        let url = format!("{}/user/installations?per_page=100", self.config.api_base);
        let (body, more) = self.user_call(As::User(token), Method::GET, &url, None).await?;
        let mut v: Value = decode(&body)?;
        let items = serde_json::from_value(v["installations"].take()).map_err(|e| Error::Decode(format!("installations: {e}")))?;
        Ok(ListPage { items, next: more.then_some(2) })
    }

    /// One page (of 100) of an installation's repositories that the person can reach.
    pub async fn user_installation_repositories(&self, token: &str, installation: u64, page: u32) -> Result<ListPage<Repository>> {
        let url = format!("{}/user/installations/{installation}/repositories?per_page=100&page={page}", self.config.api_base);
        let (body, more) = self.user_call(As::User(token), Method::GET, &url, None).await?;
        let mut v: Value = decode(&body)?;
        let items = serde_json::from_value(v["repositories"].take()).map_err(|e| Error::Decode(format!("repositories: {e}")))?;
        Ok(ListPage { items, next: more.then_some(page + 1) })
    }

    /// The person's membership of organisation `org` (`GET /user/memberships/orgs/{org}`): its
    /// `role` (`admin` or `member`) and `state` (`active` or `pending`). 404 or 403 when they
    /// aren't in it (or the App can't read their memberships).
    pub async fn user_org_membership(&self, token: &str, org: &str) -> Result<OrgMembership> {
        let url = format!("{}/user/memberships/orgs/{}", self.config.api_base, percent_encode(org));
        decode(&self.user_call(As::User(token), Method::GET, &url, None).await?.0)
    }

    /// A repository as the person sees it (with their `permissions`); 404 when they can't.
    pub async fn user_repository(&self, token: &str, owner: &str, repo: &str) -> Result<Repository> {
        let url = format!("{}/repos/{}/{}", self.config.api_base, percent_encode(owner), percent_encode(repo));
        decode(&self.user_call(As::User(token), Method::GET, &url, None).await?.0)
    }

    fn client_credentials(&self) -> Result<(&str, &str)> {
        match (self.config.client_id.as_deref(), self.config.client_secret.as_deref()) {
            (Some(id), Some(secret)) => Ok((id, secret)),
            _ => Err(Error::Config("ROLL_GITHUB_CLIENT_ID and ROLL_GITHUB_CLIENT_SECRET aren't set".into())),
        }
    }

    async fn token_endpoint(&self, body: &Value) -> Result<UserToken> {
        let url = format!("{}/login/oauth/access_token", self.config.web_base);
        let (raw, _) = self.user_call(As::Nobody, Method::POST, &url, Some(body)).await?;
        let g: Grant = decode(&raw)?;
        let now = crate::auth::unix_now();
        match (g.access_token, g.error) {
            (Some(access_token), None) if !access_token.is_empty() => Ok(UserToken {
                access_token,
                expires_at: g.expires_in.map(|s| now + s),
                refresh_token: g.refresh_token.filter(|t| !t.is_empty()),
                refresh_expires_at: g.refresh_token_expires_in.map(|s| now + s),
            }),
            // `bad_verification_code`, `bad_refresh_token`, `incorrect_client_credentials`…: GitHub's
            // code only (its description can echo what was sent).
            (_, error) => Err(Error::Auth(error.unwrap_or_else(|| "no access_token in GitHub's answer".into()))),
        }
    }

    /// One request; its body and whether a `Link: rel="next"` follows.
    async fn user_call(&self, who: As<'_>, method: Method, url: &str, body: Option<&Value>) -> Result<(bytes::Bytes, bool)> {
        let mut req = self
            .http
            .request(method, url)
            .header(ACCEPT, "application/json")
            .header("x-github-api-version", API_VERSION)
            .header(USER_AGENT, &self.opts.user_agent);
        req = match who {
            As::User(token) => req.header(AUTHORIZATION, format!("Bearer {token}")),
            As::Client => {
                let (id, secret) = self.client_credentials()?;
                req.basic_auth(id, Some(secret))
            }
            As::Nobody => req,
        };
        if let Some(body) = body {
            req = req.json(body);
        }
        let res = req.send().await?;
        let status = res.status();
        let more = crate::client::next_link(res.headers()).is_some();
        let limited = res.headers().get("x-ratelimit-remaining").and_then(|v| v.to_str().ok()) == Some("0");
        let reset = res.headers().get("x-ratelimit-reset").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
        let bytes = read_capped(res, USER_BYTES).await?;
        if status.is_success() {
            return Ok((bytes, more));
        }
        if status.as_u16() == 429 || (status.as_u16() == 403 && limited) {
            return Err(Error::RateLimited { reset: reset.unwrap_or_else(|| crate::auth::unix_now() + 60) });
        }
        Err(Error::Status { status: status.as_u16(), message: error_message(&bytes) })
    }
}
