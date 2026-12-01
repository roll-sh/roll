//! Another platform's API read from this machine with the user's own token for it, for
//! `roll apps import --from heroku` ([`crate::heroku`]), `--from fly` ([`crate::fly`]), `--from
//! render` ([`crate::render`]) and `--from railway` ([`crate::railway`]): the token goes to the platform's host only and never
//! reaches rolld.
//!
//! One client for all of them: a fixed host (or the tests' fake on a loopback address), no
//! redirects, a timeout on everything, and each answer read up to [`ANSWER_MAX`], whether it was
//! asked for with a GET or with a POST (Railway's GraphQL). Neither the token nor an answer's body
//! goes in an error, a note or a log: a refusal says what to check instead.

use anyhow::{Context, bail, ensure};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};
use serde_json::Value;
use zeroize::Zeroizing;

/// The most of one answer that's read. Nothing these imports read comes near it (Heroku caps an
/// app's config vars at 64 KiB; Render and Railway are asked for 100 items a page).
pub const ANSWER_MAX: usize = 4 << 20;

/// A token from the environment variable `var`, if it holds one.
pub fn env_token(var: &str) -> Option<String> {
    std::env::var(var).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// `token` as it goes in a header, or why it can't: said here, where the error can't hold it.
/// `from` is where it was read (`HEROKU_API_KEY`, a netrc entry).
pub fn checked_token(platform: &str, from: &str, token: String) -> anyhow::Result<Zeroizing<String>> {
    let token = Zeroizing::new(token);
    ensure!(token.bytes().all(|b| b.is_ascii_graphic()), "{from} doesn't hold a {platform} token (it has spaces or characters a token never has)");
    Ok(token)
}

/// The API's base URL: the platform's own (`default`), or what `env` names for roll's own tests.
/// That must be plain http on a loopback address (`http://127.0.0.1:<port>`), so setting it can't
/// send a real token off this machine. The second answer is whether it's the tests'.
fn base(platform: &str, default: &str, env: &str) -> anyhow::Result<(String, bool)> {
    let Some(given) = std::env::var(env).ok().filter(|v| !v.trim().is_empty()) else {
        return Ok((default.into(), false));
    };
    let url = url::Url::parse(given.trim()).ok();
    let loopback = url.as_ref().is_some_and(|u| {
        u.scheme() == "http"
            && match u.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            }
    });
    ensure!(loopback, "{env} is for roll's own tests: it only takes http://127.0.0.1:<port> (unset it to read {platform})");
    Ok((given.trim().trim_end_matches('/').to_string(), true))
}

/// What a status that isn't a success means when the platform's own reading of it
/// ([`Client::get`]'s `refusal`) has nothing to say.
fn refused(platform: &str, status: StatusCode) -> String {
    match status.as_u16() {
        429 => format!("{platform}'s rate limit is used up for this account (429): try again in a few minutes"),
        300..=399 => format!("{platform} answered with a redirect ({status}), which isn't followed"),
        _ => format!("{platform} answered {status}"),
    }
}

/// A platform's API, read with one token.
pub struct Client {
    http: reqwest::Client,
    base: String,
    /// The header the token goes in and its value there (`Bearer <token>`, or the token alone),
    /// marked sensitive.
    auth: (HeaderName, HeaderValue),
    platform: &'static str,
}

impl Client {
    /// `platform`'s API at `default` (an https URL), or at what the tests' `base_env` names,
    /// with `token` as a bearer token.
    pub fn new(platform: &'static str, default: &str, base_env: &str, token: &Zeroizing<String>) -> anyhow::Result<Client> {
        Client::with_auth(platform, default, base_env, AUTHORIZATION, &Zeroizing::new(format!("Bearer {}", token.as_str())))
    }

    /// As [`Client::new`], with the token sent as `value` in the header `header` instead: a
    /// platform's own header for a kind of token (Railway's `Project-Access-Token`).
    pub fn with_auth(platform: &'static str, default: &str, base_env: &str, header: HeaderName, value: &Zeroizing<String>) -> anyhow::Result<Client> {
        let (base, tests) = base(platform, default, base_env)?;
        let mut auth = HeaderValue::from_str(value.as_str()).map_err(|_| anyhow::anyhow!("the {platform} token has characters a header can't hold"))?;
        auth.set_sensitive(true);
        // No redirects (the token is for this host), a timeout on everything, and https only
        // unless it's the tests' fake, which is reached directly: a proxy from the environment
        // has no business between this machine and its own loopback address.
        let mut http = reqwest::Client::builder()
            .user_agent("roll")
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .https_only(!tests);
        if tests {
            http = http.no_proxy();
        }
        Ok(Client { http: http.build()?, base, auth: (header, auth), platform })
    }

    /// `GET <base><path>?<query>`: its JSON, read up to [`ANSWER_MAX`], and the status (a 206
    /// is how Heroku says there's more). `what` names what's read, for the error; `refusal`
    /// says what a status that isn't a success means and what to check, when it knows. The
    /// answer's body is never in an error: it may hold variables.
    pub async fn get(&self, path: &str, query: &[(&str, &str)], headers: &[(HeaderName, &str)], what: &str, refusal: impl FnOnce(StatusCode) -> Option<String>) -> anyhow::Result<(Value, StatusCode)> {
        let mut url = url::Url::parse(&format!("{}{path}", self.base)).map_err(|_| anyhow::anyhow!("{what}: its address isn't a URL"))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut req = self.http.get(url);
        for (name, value) in headers {
            req = req.header(name, *value);
        }
        self.answer(req, what, refusal).await
    }

    /// `POST <base><path>` with `body` as JSON (a GraphQL query and its variables): the answer's
    /// JSON and its status, bounded and refused as [`Client::get`]'s. Neither `body` nor the
    /// answer's is ever in an error.
    pub async fn post(&self, path: &str, body: &Value, what: &str, refusal: impl FnOnce(StatusCode) -> Option<String>) -> anyhow::Result<(Value, StatusCode)> {
        let url = url::Url::parse(&format!("{}{path}", self.base)).map_err(|_| anyhow::anyhow!("{what}: its address isn't a URL"))?;
        self.answer(self.http.post(url).json(body), what, refusal).await
    }

    /// `req` sent with the token: its JSON, read up to [`ANSWER_MAX`], and the status.
    async fn answer(&self, req: reqwest::RequestBuilder, what: &str, refusal: impl FnOnce(StatusCode) -> Option<String>) -> anyhow::Result<(Value, StatusCode)> {
        // reqwest's error names the URL (no token is in it) and why; never a header or a body.
        let mut res = req.header(&self.auth.0, self.auth.1.clone()).send().await.with_context(|| what.to_string())?;
        let status = res.status();
        if !status.is_success() {
            bail!("{what}: {}", refusal(status).unwrap_or_else(|| refused(self.platform, status)));
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.with_context(|| what.to_string())? {
            ensure!(body.len() + chunk.len() <= ANSWER_MAX, "{what}: the answer is over {} MiB", ANSWER_MAX >> 20);
            body.extend_from_slice(&chunk);
        }
        let v = serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("{what}: the answer isn't JSON"))?;
        Ok((v, status))
    }
}
