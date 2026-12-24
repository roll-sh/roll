//! Each subscription provider: how a person signs in, how its tokens are renewed, and where (and
//! how) a request goes, ported from CLIProxyAPI v8.1.4 (MIT; the same in v8.1.20), file by file:
//!
//! - Claude: `internal/auth/claude/anthropic_auth.go` (the browser sign-in, its code exchange and
//!   refresh) and `internal/runtime/executor/claude_executor_request.go` (the bearer token and
//!   the `oauth-2025-04-20` beta on `/v1/messages`).
//! - Codex: `internal/auth/codex/openai_auth.go` (browser sign-in, exchange, refresh),
//!   `sdk/auth/codex_device.go` (the device flow) and
//!   `internal/runtime/executor/codex_executor_{execute,request}.go` (`chatgpt.com/backend-api/
//!   codex/responses`, `chatgpt-account-id`, always streamed, `store: false`).
//! - Copilot: `internal/auth/copilot/client.go` (GitHub's device flow, Copilot's token exchange,
//!   its trusted API hosts) and `internal/runtime/executor/copilot_executor.go`.
//! - Kimi: `internal/auth/kimi/kimi.go` (device flow, refresh, `X-Msh-*` headers) and
//!   `internal/runtime/executor/helps/kimi_responses.go` (its URLs).
//! - xAI: `internal/auth/xai/{types,xai}.go` (discovery, device flow, refresh) and
//!   `internal/runtime/executor/xai_executor_execute.go` (`/responses`).
//! - Meta: `internal/auth/meta/meta.go` (device flow, then the key it mints) and
//!   `internal/runtime/executor/meta_executor_execute.go` (`/responses`).
//! - Gemini CLI (a Google account's Gemini Code Assist): CLIProxyAPI's own plugin,
//!   `github.com/router-for-me/CLIProxyAPIPlugins/geminicli` (MIT): `internal/auth/oauth.go`
//!   (Google's browser sign-in with PKCE, the code exchange and refresh, `loadCodeAssist` and `onboardUser` for the
//!   account's Code Assist project, a Cloud project of the person's own when their tier needs one)
//!   and `internal/executor/request.go` (`v1internal:generateContent` and
//!   `:streamGenerateContent?alt=sse`, the `{model, project, request}` envelope). Its requests
//!   are Gemini's own API (`wire::gemini_request`).
//!
//! - Antigravity (a Google account's Antigravity, as the Antigravity IDE):
//!   `internal/auth/antigravity/{constants,auth}.go` (the IDE's browser sign-in, its exchange and
//!   refresh, `loadCodeAssist` and `onboardUser` on the daily endpoint) and
//!   `internal/runtime/executor/antigravity_executor{,_request}.go` (`v1internal` on
//!   `daily-cloudcode-pa`, the envelope's `userAgent`, `requestType` and `requestId`). Requests
//!   are Gemini's own API, as Gemini CLI's are.
//! - Devin (as `devin-cli`): `internal/auth/devin/devin_auth.go` (the CLI's browser sign-in with
//!   PKCE, the pasted code exchanged for a session token that doesn't expire, `/v3/self`) and
//!   `internal/runtime/executor/devin_executor.go` (`GetChatMessage` over Connect-RPC with the
//!   session token as `Basic <token>-<token>`). Its requests are protobuf (`wire::devin_proto`).
//!
//! Antigravity and Devin work only as their own clients, so they present roll as them, at the
//! owner's request; every value that does is in [`super::disguise`] and nowhere else.
//!
//! What isn't ported, for every other provider: every header, user agent, device profile, body field or system
//! prompt CLIProxyAPI uses to present a request as another client ("cloaking": Claude Code's
//! axios headers on the token endpoint, `codex-tui`'s user agent and `originator`, Copilot's
//! editor and integration ids, Muse Code's user agent, Gemini CLI's `GeminiCLI/<version>` user
//! agent and the Node SDK's `X-Goog-Api-Client`). Requests go out as
//! `roll-gateway/<version> (<the client's own user agent>)`; a client's own identifying headers
//! (Claude Code's `x-app`, Codex's `originator`, `version` and `session_id`) go on only when that
//! client sent them. A provider that refuses an honest request refuses it; the gateway doesn't
//! work around that.

use super::disguise;
use super::oauth::{self, Body, Hosts};
use crate::net::Net;
use crate::upstream::{Forward, Framing, Outgoing};
use agent_proto::{SigninFlow, SubscriptionProvider as P, WireFormat};
use serde_json::{Value, json};
use zeroize::Zeroizing;

// Claude Code's OAuth client (anthropic_auth.go).
const CLAUDE_AUTHORIZE: &str = "https://claude.ai/oauth/authorize";
const CLAUDE_TOKEN: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_REDIRECT: &str = "http://localhost:54545/callback";
const CLAUDE_SCOPE: &str = "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
const CLAUDE_AUTHORIZE_SCOPE: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
const CLAUDE_API: &str = "https://api.anthropic.com/v1/messages";
const CLAUDE_MODELS: &str = "https://api.anthropic.com/v1/models";
const CLAUDE_OAUTH_BETA: &str = "oauth-2025-04-20";

// Codex's OAuth client (openai_auth.go, codex_device.go).
const CODEX_AUTHORIZE: &str = "https://auth.openai.com/oauth/authorize";
const CODEX_TOKEN: &str = "https://auth.openai.com/oauth/token";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_REDIRECT: &str = "http://localhost:1455/auth/callback";
const CODEX_DEVICE_CODE: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const CODEX_DEVICE_TOKEN: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const CODEX_DEVICE_PAGE: &str = "https://auth.openai.com/codex/device";
const CODEX_DEVICE_REDIRECT: &str = "https://auth.openai.com/deviceauth/callback";
const CODEX_API: &str = "https://chatgpt.com/backend-api/codex/responses";
const CODEX_MODELS: &str = "https://chatgpt.com/backend-api/codex/models";
/// The catalogue leaves out models newer than the Codex release that asks (`gpt-6.3-astra` from
/// 0.177.0). The gateway only reads names from it, so it asks for all of them.
const CODEX_MODELS_VERSION: &str = "999.0.0";

// GitHub Copilot (copilot/client.go).
const GITHUB_DEVICE_CODE: &str = "https://github.com/login/device/code";
const GITHUB_DEVICE_TOKEN: &str = "https://github.com/login/oauth/access_token";
const GITHUB_DEVICE_PAGE: &str = "https://github.com/login/device";
const GITHUB_USER: &str = "https://api.github.com/user";
const COPILOT_TOKEN: &str = "https://api.github.com/copilot_internal/v2/token";
const COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const COPILOT_DEFAULT_API: &str = "https://api.individual.githubcopilot.com";
const COPILOT_HOSTS: &[&str] = &["api.githubcopilot.com", "api.individual.githubcopilot.com", "api.business.githubcopilot.com", "api.enterprise.githubcopilot.com"];
const COPILOT_API_VERSION: &str = "2026-08-01";

// Kimi Code (kimi.go).
const KIMI_CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";

// xAI's Grok CLI (xai/types.go).
const XAI_DISCOVERY: &str = "https://auth.x.ai/.well-known/openid-configuration";
const XAI_HOSTS: &[&str] = &["auth.x.ai"];
const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const XAI_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const XAI_API: &str = "https://api.x.ai/v1";

// Meta's Muse Code (meta/meta.go).
const META_DEVICE_CODE: &str = "https://auth.meta.com/oidc/device/authorization/";
const META_DEVICE_TOKEN: &str = "https://auth.meta.com/oidc/device/token/";
const META_CLIENT_ID: &str = "1031625952748946";
const META_MINT: &str = "https://api.meta.ai/muse-code/key";
const META_DEFAULT_API: &str = "https://api.meta.ai/v1";
const META_HOSTS: &[&str] = &["api.meta.ai", ".meta.ai"];

// Gemini CLI's installed-app OAuth client (published in google-gemini/gemini-cli's
// `packages/core/src/code_assist/oauth2.ts`, and in the plugin's `internal/auth/oauth.go`; an
// installed app's secret isn't one) and Code Assist.
const GOOGLE_AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO: &str = "https://www.googleapis.com/oauth2/v1/userinfo?alt=json";
const GOOGLE_PROJECTS: &str = "https://cloudresourcemanager.googleapis.com/v1/projects";
const GEMINI_CLIENT_ID: &str = "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
const GEMINI_CLIENT_SECRET: &str = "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";
const GEMINI_REDIRECT: &str = "http://localhost:8085/oauth2callback";
const GEMINI_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile";
const CODE_ASSIST: &str = "https://cloudcode-pa.googleapis.com/v1internal";
// Antigravity's Code Assist (antigravity/constants.go `DailyAPIEndpoint`, `UserInfoEndpoint`):
// its client and identity are `disguise::antigravity`.
const ANTIGRAVITY_API: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";
const GOOGLE_USERINFO_V2: &str = "https://www.googleapis.com/oauth2/v2/userinfo?alt=json";

// Devin (devin_auth.go, devin_wire.go): its identity is `disguise::devin`.
const DEVIN_AUTHORIZE: &str = "https://app.devin.ai/auth/cli/continue";
const DEVIN_TOKEN: &str = "https://api.devin.ai/auth/cli/token";
const DEVIN_SELF: &str = "https://api.devin.ai/v3/self";
const DEVIN_CHAT: &str = "https://server.codeium.com/exa.api_server_pb.ApiServerService/GetChatMessage";
/// The prefix a Devin session token carries (`FormatSessionToken`).
const DEVIN_TOKEN_PREFIX: &str = "devin-session-token$";

/// Code Assist's tier for individuals: it makes the project itself.
const FREE_TIER: &str = "free-tier";
/// `onboardUser` is asked again this many times (2 s apart) until its operation is done.
const ONBOARD_POLLS: u32 = 10;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// A device code that names no expiry waits this long (seconds).
const DEVICE_DEFAULT_EXPIRY: u64 = 900;
/// The longest any sign-in waits (seconds).
pub const SIGNIN_MAX: u64 = 1800;

fn kimi_hosts(p: P) -> (&'static str, &'static str) {
    match p {
        P::KimiAi => ("https://auth.kimi.ai", "https://api.kimi.ai/coding"),
        _ => ("https://auth.kimi.com", "https://api.kimi.com/coding"),
    }
}

/// An account's tokens and the provider's ids for it. Wiped when dropped; never printed.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Tokens {
    pub access: Zeroizing<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<Zeroizing<String>>,
    /// When `access` expires (ms); unset: it doesn't, or the provider didn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Codex: the ChatGPT account (`chatgpt-account-id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Copilot's API, Meta's base URL (checked against their hosts when they were given).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Kimi: the device id roll made for this account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// xAI: its token endpoint, from discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_url: Option<String>,
    /// Gemini CLI, Antigravity: the account's Code Assist project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens").field("refresh", &self.refresh.is_some()).field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

/// Who a sign-in was: what the account is shown as, and what tells one account from another
/// (signing the same one in again replaces its tokens).
#[derive(Clone, Debug, Default)]
pub struct Who {
    pub label: Option<String>,
    pub email: Option<String>,
    /// Unset: every sign-in is a new account.
    pub key: Option<String>,
}

/// A finished sign-in.
pub struct Signed {
    pub tokens: Tokens,
    pub who: Who,
}

/// A started sign-in.
pub enum Started {
    Browser { url: String, verifier: Zeroizing<String>, state: String },
    Device { url: String, code: String, poll: Poll, expires_in: u64, interval: u64 },
}

/// How a device sign-in is polled.
pub enum Poll {
    /// RFC 8628: `device_code` to `token_url` until it answers tokens.
    Standard { token_url: url::Url, device_code: Zeroizing<String>, device_id: Option<String> },
    /// Codex's own: `device_auth_id` and `user_code` until it answers a code to exchange.
    Codex { device_auth_id: String, user_code: String },
}

pub enum Polled {
    Pending,
    SlowDown,
    Done(Box<Signed>),
    Failed(String),
}

/// Why a refresh failed.
pub enum RefreshError {
    /// The provider no longer takes the sign-in: the person signs in again.
    Refused(String),
    /// It couldn't be asked, or it failed for now.
    Failed(String),
}

pub fn now_ms() -> u64 {
    crate::now_ms()
}

/// A token field, held so it's wiped when dropped.
fn zt(v: &Value, pointer: &str) -> Option<Zeroizing<String>> {
    oauth::text(v, pointer).map(Zeroizing::new)
}

fn expires(v: &Value, now: u64) -> Option<u64> {
    oauth::seconds(v, "/expires_in").map(|s| now + s * 1000)
}

/// Kimi's headers on every call: roll's own platform name, and the account's device id.
fn kimi_headers(device_id: &str) -> Vec<(&'static str, String)> {
    vec![("x-msh-platform", "roll-gateway".into()), ("x-msh-version", env!("CARGO_PKG_VERSION").into()), ("x-msh-device-id", device_id.to_string())]
}

/// Starts a sign-in of `p` by `flow`.
pub async fn start(net: &Net, hosts: &Hosts, p: P, flow: SigninFlow) -> Result<Started, String> {
    match (p, flow) {
        (P::Claude, SigninFlow::Browser) => {
            let (verifier, challenge) = oauth::pkce();
            let state = oauth::random_token();
            let mut u = hosts.url(CLAUDE_AUTHORIZE)?;
            u.query_pairs_mut()
                .append_pair("code", "true")
                .append_pair("client_id", CLAUDE_CLIENT_ID)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", CLAUDE_REDIRECT)
                .append_pair("scope", CLAUDE_AUTHORIZE_SCOPE)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state);
            Ok(Started::Browser { url: u.to_string(), verifier, state })
        }
        (P::Codex, SigninFlow::Browser) => {
            let (verifier, challenge) = oauth::pkce();
            let state = oauth::random_token();
            let mut u = hosts.url(CODEX_AUTHORIZE)?;
            u.query_pairs_mut()
                .append_pair("client_id", CODEX_CLIENT_ID)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", CODEX_REDIRECT)
                .append_pair("scope", "openid email profile offline_access")
                .append_pair("state", &state)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("prompt", "login")
                .append_pair("id_token_add_organizations", "true")
                .append_pair("codex_cli_simplified_flow", "true");
            Ok(Started::Browser { url: u.to_string(), verifier, state })
        }
        (P::GeminiCli, SigninFlow::Browser) => {
            let (verifier, challenge) = oauth::pkce();
            let state = oauth::random_token();
            let mut u = hosts.url(GOOGLE_AUTHORIZE)?;
            u.query_pairs_mut()
                .append_pair("client_id", GEMINI_CLIENT_ID)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", GEMINI_REDIRECT)
                .append_pair("scope", GEMINI_SCOPE)
                .append_pair("access_type", "offline")
                .append_pair("prompt", "consent")
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state);
            Ok(Started::Browser { url: u.to_string(), verifier, state })
        }
        (P::Antigravity, SigninFlow::Browser) => {
            let (verifier, challenge) = oauth::pkce();
            let state = oauth::random_token();
            let mut u = hosts.url(GOOGLE_AUTHORIZE)?;
            u.query_pairs_mut()
                .append_pair("access_type", "offline")
                .append_pair("client_id", disguise::antigravity::CLIENT_ID)
                .append_pair("prompt", "consent")
                .append_pair("redirect_uri", disguise::antigravity::REDIRECT)
                .append_pair("response_type", "code")
                .append_pair("scope", disguise::antigravity::SCOPE)
                .append_pair("state", &state)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            Ok(Started::Browser { url: u.to_string(), verifier, state })
        }
        (P::Devin, SigninFlow::Browser) => {
            // `devin-cli`'s manual flow (`cli_pkce_marker=1`, no redirect): the page shows a code
            // to paste back.
            let (verifier, challenge) = oauth::pkce();
            let state = oauth::random_token();
            let mut u = hosts.url(DEVIN_AUTHORIZE)?;
            u.query_pairs_mut()
                .append_pair("state", &state)
                .append_pair("prompt", "select_account")
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("cli_pkce_marker", "1");
            Ok(Started::Browser { url: u.to_string(), verifier, state })
        }
        (P::Codex, SigninFlow::Device) => {
            let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(CODEX_DEVICE_CODE)?, &[], Body::Json(json!({ "client_id": CODEX_CLIENT_ID }))).await?;
            if !(200..300).contains(&status) {
                return Err(format!("OpenAI's device sign-in: {}", oauth::why(status, &v)));
            }
            let code = oauth::text(&v, "/user_code").or_else(|| oauth::text(&v, "/usercode")).ok_or("OpenAI answered no device code")?;
            let id = oauth::text(&v, "/device_auth_id").ok_or("OpenAI answered no device id")?;
            let interval = oauth::seconds(&v, "/interval").filter(|i| *i > 0).unwrap_or(5);
            Ok(Started::Device { url: hosts.url(CODEX_DEVICE_PAGE)?.to_string(), code: code.clone(), poll: Poll::Codex { device_auth_id: id, user_code: code }, expires_in: DEVICE_DEFAULT_EXPIRY, interval })
        }
        (P::Copilot, SigninFlow::Device) => {
            let form = [("client_id", COPILOT_CLIENT_ID), ("scope", "read:user")];
            standard_device(net, hosts, &hosts.url(GITHUB_DEVICE_CODE)?, &form, &[], hosts.url(GITHUB_DEVICE_TOKEN)?, Some(GITHUB_DEVICE_PAGE), None).await
        }
        (P::Kimi | P::KimiAi, SigninFlow::Device) => {
            let (auth, _) = kimi_hosts(p);
            let device_id = oauth::random_uuid();
            let form = [("client_id", KIMI_CLIENT_ID)];
            let headers = kimi_headers(&device_id);
            let token = hosts.url(&format!("{auth}/api/oauth/token"))?;
            standard_device(net, hosts, &hosts.url(&format!("{auth}/api/oauth/device_authorization"))?, &form, &headers, token, None, Some(device_id)).await
        }
        (P::Xai, SigninFlow::Device) => {
            let (status, d) = oauth::call(net, hosts, reqwest::Method::GET, &hosts.url(XAI_DISCOVERY)?, &[], Body::None).await?;
            if status != 200 {
                return Err(format!("xAI's sign-in discovery: {}", oauth::why(status, &d)));
            }
            let device = hosts.trusted(&oauth::text(&d, "/device_authorization_endpoint").ok_or("xAI names no device endpoint")?, XAI_HOSTS)?;
            let token = hosts.trusted(&oauth::text(&d, "/token_endpoint").ok_or("xAI names no token endpoint")?, XAI_HOSTS)?;
            let form = [("client_id", XAI_CLIENT_ID), ("scope", XAI_SCOPE)];
            standard_device(net, hosts, &device, &form, &[], token, None, None).await
        }
        (P::Meta, SigninFlow::Device) => {
            let form = [("client_id", META_CLIENT_ID)];
            standard_device(net, hosts, &hosts.url(META_DEVICE_CODE)?, &form, &[], hosts.url(META_DEVICE_TOKEN)?, None, None).await
        }
        (p, f) => Err(format!("{} has no {} sign-in", p.label(), if f == SigninFlow::Device { "device" } else { "browser" })),
    }
}

/// An RFC 8628 device authorization: its code and page.
#[allow(clippy::too_many_arguments)]
async fn standard_device(
    net: &Net,
    hosts: &Hosts,
    url: &url::Url,
    form: &[(&str, &str)],
    headers: &[(&str, String)],
    token_url: url::Url,
    page: Option<&str>,
    device_id: Option<String>,
) -> Result<Started, String> {
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, url, headers, Body::Form(form)).await?;
    if !(200..300).contains(&status) {
        return Err(format!("the device sign-in: {}", oauth::why(status, &v)));
    }
    let device_code = oauth::text(&v, "/device_code").ok_or("the provider answered no device code")?;
    let code = oauth::text(&v, "/user_code").ok_or("the provider answered no user code")?;
    let shown = oauth::text(&v, "/verification_uri_complete").or_else(|| oauth::text(&v, "/verification_uri"));
    let url = match (page, shown) {
        // GitHub's page is fixed: its answer must name it.
        (Some(fixed), Some(s)) if s.trim_end_matches('/') == fixed => hosts.url(fixed)?.to_string(),
        (Some(_), Some(_)) => return Err("GitHub answered a device page that isn't github.com/login/device".into()),
        (Some(fixed), None) => hosts.url(fixed)?.to_string(),
        (None, Some(s)) if s.starts_with("https://") || hosts.allow_private() => s,
        (None, _) => return Err("the provider answered no device page".into()),
    };
    let expires_in = oauth::seconds(&v, "/expires_in").filter(|e| *e > 0).unwrap_or(DEVICE_DEFAULT_EXPIRY).min(SIGNIN_MAX);
    let interval = oauth::seconds(&v, "/interval").filter(|i| *i > 0).unwrap_or(5).min(60);
    Ok(Started::Device { url, code, poll: Poll::Standard { token_url, device_code: Zeroizing::new(device_code), device_id }, expires_in, interval })
}

/// Asks once whether a device sign-in was approved.
pub async fn poll(net: &Net, hosts: &Hosts, p: P, poll: &Poll) -> Polled {
    match poll {
        Poll::Codex { device_auth_id, user_code } => {
            let body = json!({ "device_auth_id": device_auth_id, "user_code": user_code });
            let (status, v) = match oauth::call(net, hosts, reqwest::Method::POST, &match hosts.url(CODEX_DEVICE_TOKEN) {
                Ok(u) => u,
                Err(e) => return Polled::Failed(e),
            }, &[], Body::Json(body))
            .await
            {
                Ok(a) => a,
                // A network hiccup: ask again next time.
                Err(_) => return Polled::Pending,
            };
            match status {
                403 | 404 => Polled::Pending,
                200..=299 => {
                    let (Some(code), Some(verifier)) = (oauth::text(&v, "/authorization_code"), oauth::text(&v, "/code_verifier")) else {
                        return Polled::Failed("OpenAI's answer is missing its code".into());
                    };
                    let verifier = Zeroizing::new(verifier);
                    match codex_exchange(net, hosts, &code, &verifier, CODEX_DEVICE_REDIRECT).await {
                        Ok(s) => Polled::Done(Box::new(s)),
                        Err(e) => Polled::Failed(e),
                    }
                }
                _ => Polled::Failed(format!("OpenAI's device sign-in: {}", oauth::why(status, &v))),
            }
        }
        Poll::Standard { token_url, device_code, device_id } => {
            let client_id = match p {
                P::Copilot => COPILOT_CLIENT_ID,
                P::Kimi | P::KimiAi => KIMI_CLIENT_ID,
                P::Xai => XAI_CLIENT_ID,
                P::Meta => META_CLIENT_ID,
                _ => return Polled::Failed("no device sign-in".into()),
            };
            let form = [("client_id", client_id), ("device_code", device_code.as_str()), ("grant_type", DEVICE_GRANT)];
            let headers = device_id.as_deref().map(kimi_headers).unwrap_or_default();
            let (status, v) = match oauth::call(net, hosts, reqwest::Method::POST, token_url, &headers, Body::Form(&form)).await {
                Ok(a) => a,
                Err(_) => return Polled::Pending,
            };
            // GitHub answers its errors with a 200.
            match oauth::oauth_error(&v).as_deref() {
                Some("authorization_pending") => return Polled::Pending,
                Some("slow_down") => return Polled::SlowDown,
                Some("expired_token") => return Polled::Failed("the code expired: start again".into()),
                Some("access_denied") => return Polled::Failed("the sign-in was declined".into()),
                Some(_) => return Polled::Failed(oauth::why(status, &v)),
                None => {}
            }
            if !(200..300).contains(&status) || oauth::text(&v, "/access_token").is_none() {
                return Polled::Failed(oauth::why(status, &v));
            }
            match device_done(net, hosts, p, &v, token_url, device_id.clone()).await {
                Ok(s) => Polled::Done(Box::new(s)),
                Err(e) => Polled::Failed(e),
            }
        }
    }
}

/// A device flow's tokens made into an account (Copilot and Meta make one more call).
async fn device_done(net: &Net, hosts: &Hosts, p: P, v: &Value, token_url: &url::Url, device_id: Option<String>) -> Result<Signed, String> {
    let now = now_ms();
    let access = oauth::text(v, "/access_token").unwrap_or_default();
    match p {
        P::Copilot => {
            let github = Zeroizing::new(access);
            let (status, user) = oauth::call(net, hosts, reqwest::Method::GET, &hosts.url(GITHUB_USER)?, &[("authorization", format!("Bearer {}", github.as_str()))], Body::None).await?;
            if status != 200 {
                return Err(format!("GitHub: {}", oauth::why(status, &user)));
            }
            let login = oauth::text(&user, "/login");
            let id = user.get("id").and_then(Value::as_i64).map(|i| i.to_string());
            let mut tokens = Tokens { refresh: Some(github), ..Default::default() };
            copilot_exchange(net, hosts, &mut tokens).await.map_err(|e| match e {
                RefreshError::Refused(e) | RefreshError::Failed(e) => e,
            })?;
            Ok(Signed { tokens, who: Who { label: login, email: None, key: id } })
        }
        P::Meta => {
            let dca = Zeroizing::new(access);
            let (status, m) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(META_MINT)?, &[("authorization", format!("Bearer {}", dca.as_str()))], Body::Json(json!({ "dca_token": dca.as_str() }))).await?;
            if !(200..300).contains(&status) {
                return Err(format!("Meta's key: {}", oauth::why(status, &m)));
            }
            let key = oauth::text(&m, "/api_key").ok_or("Meta answered no key")?;
            let base = match oauth::text(&m, "/base_url") {
                Some(b) => hosts.trusted(&b, META_HOSTS)?.to_string(),
                None => hosts.url(META_DEFAULT_API)?.to_string(),
            };
            let email = oauth::text(&m, "/user_email");
            let tokens = Tokens { access: Zeroizing::new(key), base_url: Some(base), ..Default::default() };
            Ok(Signed { tokens, who: Who { label: oauth::text(&m, "/user_full_name"), key: email.clone(), email } })
        }
        P::Xai => {
            let claims = oauth::text(v, "/id_token").and_then(|t| oauth::jwt_claims(&t)).unwrap_or(Value::Null);
            let email = oauth::text(&claims, "/email");
            let tokens = Tokens { access: Zeroizing::new(access), refresh: zt(v, "/refresh_token"), expires_at: expires(v, now), token_url: Some(token_url.to_string()), ..Default::default() };
            Ok(Signed { tokens, who: Who { label: None, key: oauth::text(&claims, "/sub").or_else(|| email.clone()), email } })
        }
        _ => {
            // Kimi.
            let claims = oauth::jwt_claims(&access).unwrap_or(Value::Null);
            let key = oauth::text(&claims, "/sub").or_else(|| oauth::text(&claims, "/user_id"));
            let tokens = Tokens { access: Zeroizing::new(access), refresh: zt(v, "/refresh_token"), expires_at: expires(v, now), device_id, ..Default::default() };
            Ok(Signed { tokens, who: Who { label: None, email: None, key } })
        }
    }
}

/// Finishes a browser sign-in with the code the person pasted.
pub async fn finish_browser(net: &Net, hosts: &Hosts, p: P, code: &str, state: &str, verifier: &str) -> Result<Signed, String> {
    match p {
        P::Claude => {
            let body = json!({
                "grant_type": "authorization_code",
                "code": code,
                "redirect_uri": CLAUDE_REDIRECT,
                "client_id": CLAUDE_CLIENT_ID,
                "code_verifier": verifier,
                "state": state,
            });
            let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(CLAUDE_TOKEN)?, &[], Body::Json(body)).await?;
            if status != 200 || oauth::text(&v, "/access_token").is_none() {
                return Err(format!("Claude refused the code: {}", oauth::why(status, &v)));
            }
            let tokens = Tokens { access: zt(&v, "/access_token").unwrap_or_default(), refresh: zt(&v, "/refresh_token"), expires_at: expires(&v, now_ms()), ..Default::default() };
            let email = oauth::text(&v, "/account/email_address");
            let who = Who { label: oauth::text(&v, "/organization/name"), key: oauth::text(&v, "/account/uuid").or_else(|| email.clone()), email };
            Ok(Signed { tokens, who })
        }
        P::Codex => codex_exchange(net, hosts, code, verifier, CODEX_REDIRECT).await,
        P::GeminiCli => gemini_signin(net, hosts, code, verifier).await,
        P::Antigravity => antigravity_signin(net, hosts, code, verifier).await,
        P::Devin => devin_signin(net, hosts, code, verifier).await,
        p => Err(format!("{} has no browser sign-in", p.label())),
    }
}

/// Google's code exchanged, the person's Google account read, and their Code Assist project set
/// up (Gemini CLI's own `setupUser`).
async fn gemini_signin(net: &Net, hosts: &Hosts, code: &str, verifier: &str) -> Result<Signed, String> {
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", GEMINI_CLIENT_ID),
        ("client_secret", GEMINI_CLIENT_SECRET),
        ("code", code),
        ("redirect_uri", GEMINI_REDIRECT),
        ("code_verifier", verifier),
    ];
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(GOOGLE_TOKEN)?, &[], Body::Form(&form)).await?;
    if status != 200 || oauth::text(&v, "/access_token").is_none() {
        return Err(format!("Google refused the code: {}", oauth::why(status, &v)));
    }
    let mut tokens = Tokens { access: zt(&v, "/access_token").unwrap_or_default(), refresh: zt(&v, "/refresh_token"), expires_at: expires(&v, now_ms()), ..Default::default() };
    if tokens.refresh.is_none() {
        return Err("Google gave no refresh token: remove roll's access at myaccount.google.com/connections and sign in again".into());
    }
    let auth = [("authorization", format!("Bearer {}", tokens.access.as_str()))];
    let (status, user) = oauth::call(net, hosts, reqwest::Method::GET, &hosts.url(GOOGLE_USERINFO)?, &auth, Body::None).await?;
    if status != 200 {
        return Err(format!("Google's account: {}", oauth::why(status, &user)));
    }
    let email = oauth::text(&user, "/email");
    let id = oauth::text(&user, "/id");
    let (project, tier) = code_assist_project(net, hosts, &auth).await?;
    tokens.project = Some(project);
    Ok(Signed { tokens, who: Who { label: tier, key: id.or_else(|| email.clone()), email } })
}

/// A Code Assist call (`loadCodeAssist`, `onboardUser`).
async fn code_assist(net: &Net, hosts: &Hosts, auth: &[(&str, String)], method: &str, body: Value) -> Result<Value, String> {
    code_assist_at(net, hosts, CODE_ASSIST, auth, method, body).await
}

async fn code_assist_at(net: &Net, hosts: &Hosts, base: &str, auth: &[(&str, String)], method: &str, body: Value) -> Result<Value, String> {
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(&format!("{base}:{method}"))?, auth, Body::Json(body)).await?;
    if !(200..300).contains(&status) {
        let message = v.pointer("/error/message").and_then(Value::as_str).map(|m| oauth::clip(m, 200)).unwrap_or_else(|| oauth::why(status, &v));
        return Err(format!("Gemini Code Assist ({method}): {message}"));
    }
    Ok(v)
}

/// Antigravity: Google's code exchanged on the IDE's client, the account read, and its Code
/// Assist project found or made as the IDE does (`fetchProject`).
async fn antigravity_signin(net: &Net, hosts: &Hosts, code: &str, verifier: &str) -> Result<Signed, String> {
    use disguise::antigravity as ide;
    let form = [
        ("code", code),
        ("client_id", ide::CLIENT_ID),
        ("client_secret", ide::CLIENT_SECRET),
        ("redirect_uri", ide::REDIRECT),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ];
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(GOOGLE_TOKEN)?, &[], Body::Form(&form)).await?;
    if status != 200 || oauth::text(&v, "/access_token").is_none() {
        return Err(format!("Google refused the code: {}", oauth::why(status, &v)));
    }
    let mut tokens = Tokens { access: zt(&v, "/access_token").unwrap_or_default(), refresh: zt(&v, "/refresh_token"), expires_at: expires(&v, now_ms()), ..Default::default() };
    if tokens.refresh.is_none() {
        return Err("Google gave no refresh token: remove Antigravity's access at myaccount.google.com/connections and sign in again".into());
    }
    let auth = [("authorization", format!("Bearer {}", tokens.access.as_str())), ("user-agent", ide::user_agent())];
    let (status, user) = oauth::call(net, hosts, reqwest::Method::GET, &hosts.url(GOOGLE_USERINFO_V2)?, &auth[..1], Body::None).await?;
    if status != 200 {
        return Err(format!("Google's account: {}", oauth::why(status, &user)));
    }
    let email = oauth::text(&user, "/email");
    let id = oauth::text(&user, "/id");
    let metadata = json!({ "ideType": ide::IDE_TYPE });
    let load = code_assist_at(net, hosts, ANTIGRAVITY_API, &auth, "loadCodeAssist", json!({ "metadata": metadata, "mode": "FULL_ELIGIBILITY_CHECK" })).await?;
    let tier_name = |t: Option<&Value>| t.and_then(|t| oauth::text(t, "/name"));
    let label = tier_name(load.get("paidTier")).or_else(|| tier_name(load.get("currentTier")));
    let project = match project_of(load.get("cloudaicompanionProject")) {
        Some(p) => p,
        None => {
            // `defaultAntigravityTierID`: the default allowed tier, else the current one.
            let tiers = load.get("allowedTiers").and_then(Value::as_array).cloned().unwrap_or_default();
            let tier = tiers
                .iter()
                .find(|t| t.get("isDefault").and_then(Value::as_bool) == Some(true))
                .and_then(|t| oauth::text(t, "/id"))
                .or_else(|| load.get("currentTier").and_then(|t| oauth::text(t, "/id")))
                .unwrap_or_else(|| FREE_TIER.into());
            antigravity_onboard(net, hosts, &auth, &tier, metadata).await?
        }
    };
    tokens.project = Some(project);
    Ok(Signed { tokens, who: Who { label, key: id.or_else(|| email.clone()), email } })
}

async fn antigravity_onboard(net: &Net, hosts: &Hosts, auth: &[(&str, String)], tier: &str, metadata: Value) -> Result<String, String> {
    let req = json!({ "tierId": tier, "metadata": metadata });
    for i in 0..ONBOARD_POLLS {
        let op = code_assist_at(net, hosts, ANTIGRAVITY_API, auth, "onboardUser", req.clone()).await?;
        if op.get("done").and_then(Value::as_bool) == Some(true) {
            return project_of(op.pointer("/response/cloudaicompanionProject")).ok_or_else(|| "Antigravity set the account up without a project".into());
        }
        if i + 1 < ONBOARD_POLLS {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }
    Err("Antigravity is still setting the account up: sign in again in a minute".into())
}

/// Devin: the pasted code exchanged for a session token (or the session token itself, pasted, as
/// `devin-cli`'s manual flow allows), then the account read.
async fn devin_signin(net: &Net, hosts: &Hosts, code: &str, verifier: &str) -> Result<Signed, String> {
    let token = if code.starts_with(DEVIN_TOKEN_PREFIX) || code.starts_with("eyJ") {
        code.to_string()
    } else {
        let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(DEVIN_TOKEN)?, &[], Body::Json(json!({ "code": code, "code_verifier": verifier }))).await?;
        if !(200..300).contains(&status) {
            return Err(format!("Devin refused the code: {}", oauth::why(status, &v)));
        }
        oauth::text(&v, "/token").ok_or("Devin answered no session token")?
    };
    // `FormatSessionToken`: a bare JWT gets the prefix; anything else stays as it came.
    let token = Zeroizing::new(if token.starts_with("eyJ") { format!("{DEVIN_TOKEN_PREFIX}{token}") } else { token });
    let (status, me) = oauth::call(net, hosts, reqwest::Method::GET, &hosts.url(DEVIN_SELF)?, &[("authorization", format!("Bearer {}", token.as_str()))], Body::None).await?;
    if status == 401 || status == 403 {
        return Err(format!("Devin refused the session: {}", oauth::why(status, &me)));
    }
    let (name, id) = if status == 200 { (oauth::text(&me, "/user_name"), oauth::text(&me, "/user_id")) } else { (None, None) };
    let email = oauth::text(&me, "/email");
    Ok(Signed { tokens: Tokens { access: token, ..Default::default() }, who: Who { label: name, key: id.or_else(|| email.clone()), email } })
}

/// A Code Assist answer's project: a string or `{id}`.
fn project_of(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Object(o) => o.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        _ => None,
    }
}

/// The account's Code Assist project and what its tier is called: the one it has, else the one
/// onboarding makes (individuals' free tier) or the person's first Cloud project (a tier that
/// needs one of theirs; the plugin's fallback). Its `metadata` says no IDE is in use and names
/// the product (`GEMINI`), as Gemini CLI's own does: not another client.
async fn code_assist_project(net: &Net, hosts: &Hosts, auth: &[(&str, String)]) -> Result<(String, Option<String>), String> {
    let metadata = json!({ "ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" });
    let load = code_assist(net, hosts, auth, "loadCodeAssist", json!({ "metadata": metadata })).await?;
    let current = load.get("currentTier");
    let name = |t: Option<&Value>| t.and_then(|t| oauth::text(t, "/name"));
    if current.is_some()
        && let Some(p) = project_of(load.get("cloudaicompanionProject"))
    {
        return Ok((p, name(current)));
    }
    let tiers = load.get("allowedTiers").and_then(Value::as_array).cloned().unwrap_or_default();
    let tier = tiers.iter().find(|t| t.get("isDefault").and_then(Value::as_bool) == Some(true)).or(current).cloned().unwrap_or_else(|| json!({ "id": "legacy-tier", "userDefinedCloudaicompanionProject": true }));
    let tier_id = oauth::text(&tier, "/id").unwrap_or_else(|| "legacy-tier".into());
    let own = if tier_id == FREE_TIER {
        None
    } else {
        match project_of(load.get("cloudaicompanionProject")) {
            Some(p) => Some(p),
            None => first_cloud_project(net, hosts, auth).await?,
        }
    };
    if tier.get("userDefinedCloudaicompanionProject").and_then(Value::as_bool) == Some(true) && own.is_none() {
        return Err("this Google account's Gemini Code Assist needs a Google Cloud project, and it has none: make one at console.cloud.google.com, then sign in again".into());
    }
    let mut req = json!({ "tierId": tier_id, "metadata": metadata });
    if let Some(p) = &own {
        req["cloudaicompanionProject"] = json!(p);
    }
    for i in 0..ONBOARD_POLLS {
        let op = code_assist(net, hosts, auth, "onboardUser", req.clone()).await?;
        if op.get("done").and_then(Value::as_bool) == Some(true) {
            let project = project_of(op.pointer("/response/cloudaicompanionProject")).or(own).ok_or("Gemini Code Assist set the account up without a project")?;
            return Ok((project, name(Some(&tier))));
        }
        if i + 1 < ONBOARD_POLLS {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }
    Err("Gemini Code Assist is still setting the account up: sign in again in a minute".into())
}

/// The first of the person's Google Cloud projects (none: `None`).
async fn first_cloud_project(net: &Net, hosts: &Hosts, auth: &[(&str, String)]) -> Result<Option<String>, String> {
    let (status, v) = oauth::call(net, hosts, reqwest::Method::GET, &hosts.url(GOOGLE_PROJECTS)?, auth, Body::None).await?;
    if status != 200 {
        return Ok(None);
    }
    Ok(v.get("projects").and_then(Value::as_array).into_iter().flatten().find_map(|p| oauth::text(p, "/projectId")))
}

async fn codex_exchange(net: &Net, hosts: &Hosts, code: &str, verifier: &str, redirect: &str) -> Result<Signed, String> {
    let form = [("grant_type", "authorization_code"), ("client_id", CODEX_CLIENT_ID), ("code", code), ("redirect_uri", redirect), ("code_verifier", verifier)];
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &hosts.url(CODEX_TOKEN)?, &[], Body::Form(&form)).await?;
    if status != 200 || oauth::text(&v, "/access_token").is_none() {
        return Err(format!("OpenAI refused the code: {}", oauth::why(status, &v)));
    }
    let mut tokens = Tokens::default();
    codex_tokens(&v, &mut tokens);
    let claims = oauth::text(&v, "/id_token").and_then(|t| oauth::jwt_claims(&t)).unwrap_or(Value::Null);
    let email = oauth::text(&claims, "/email");
    let plan = claims.pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type").and_then(Value::as_str).map(|p| format!("ChatGPT {p}"));
    let key = tokens.account_id.clone().or_else(|| email.clone());
    Ok(Signed { tokens, who: Who { label: plan, email, key } })
}

/// Codex's token answer into `t` (a refresh may leave out the refresh and id tokens).
fn codex_tokens(v: &Value, t: &mut Tokens) {
    let now = now_ms();
    if let Some(a) = zt(v, "/access_token") {
        t.access = a;
    }
    if let Some(r) = zt(v, "/refresh_token") {
        t.refresh = Some(r);
    }
    t.expires_at = expires(v, now).or_else(|| oauth::jwt_claims(t.access.as_str()).and_then(|c| c.get("exp").and_then(Value::as_u64)).map(|s| s * 1000));
    let claims = oauth::text(v, "/id_token").and_then(|t| oauth::jwt_claims(&t));
    if let Some(id) = claims.and_then(|c| c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id").and_then(Value::as_str).map(str::to_string)) {
        t.account_id = Some(id);
    }
}

/// Copilot's token for the GitHub token in `t.refresh`.
async fn copilot_exchange(net: &Net, hosts: &Hosts, t: &mut Tokens) -> Result<(), RefreshError> {
    let github = t.refresh.clone().ok_or_else(|| RefreshError::Refused("no GitHub sign-in".into()))?;
    let url = hosts.url(COPILOT_TOKEN).map_err(RefreshError::Failed)?;
    let (status, v) = oauth::call(net, hosts, reqwest::Method::GET, &url, &[("authorization", format!("Bearer {}", github.as_str()))], Body::None).await.map_err(RefreshError::Failed)?;
    match status {
        200 => {}
        401 | 403 | 404 => return Err(RefreshError::Refused(format!("GitHub has no Copilot for this account ({status})"))),
        _ => return Err(RefreshError::Failed(oauth::why(status, &v))),
    }
    let token = oauth::text(&v, "/token").ok_or_else(|| RefreshError::Failed("GitHub answered no Copilot token".into()))?;
    let api = match oauth::text(&v, "/endpoints/api") {
        Some(a) => hosts.trusted(&a, COPILOT_HOSTS).map_err(RefreshError::Failed)?.to_string(),
        None => hosts.url(COPILOT_DEFAULT_API).map_err(RefreshError::Failed)?.to_string(),
    };
    t.access = Zeroizing::new(token);
    t.expires_at = v.get("expires_at").and_then(Value::as_u64).map(|s| s * 1000);
    t.base_url = Some(api.trim_end_matches('/').to_string());
    Ok(())
}

/// Whether `p` renews its tokens (Meta's minted key and Devin's session token don't expire).
pub fn refreshes(p: P) -> bool {
    !matches!(p, P::Meta | P::Devin)
}

/// Renews `t`'s access token.
pub async fn refresh(net: &Net, hosts: &Hosts, p: P, t: &mut Tokens) -> Result<(), RefreshError> {
    if p == P::Copilot {
        return copilot_exchange(net, hosts, t).await;
    }
    let refresh = t.refresh.clone().ok_or_else(|| RefreshError::Refused("the sign-in has no refresh token".into()))?;
    let fail = RefreshError::Failed;
    let (url, headers, body): (url::Url, Vec<(&str, String)>, Body) = match p {
        P::Claude => (
            hosts.url(CLAUDE_TOKEN).map_err(fail)?,
            vec![],
            Body::Json(json!({ "client_id": CLAUDE_CLIENT_ID, "grant_type": "refresh_token", "refresh_token": refresh.as_str(), "scope": CLAUDE_SCOPE })),
        ),
        P::Codex => {
            let form = [("client_id", CODEX_CLIENT_ID), ("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("scope", "openid profile email")];
            return refresh_form(net, hosts, p, t, hosts.url(CODEX_TOKEN).map_err(fail)?, &[], &form).await;
        }
        P::Kimi | P::KimiAi => {
            let (auth, _) = kimi_hosts(p);
            let headers = t.device_id.as_deref().map(kimi_headers).unwrap_or_default();
            let form = [("client_id", KIMI_CLIENT_ID), ("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())];
            return refresh_form(net, hosts, p, t, hosts.url(&format!("{auth}/api/oauth/token")).map_err(fail)?, &headers, &form).await;
        }
        P::Xai => {
            let url = match &t.token_url {
                Some(u) => hosts.trusted(u, XAI_HOSTS).map_err(fail)?,
                None => return Err(RefreshError::Refused("xAI's token endpoint isn't known: sign in again".into())),
            };
            let form = [("client_id", XAI_CLIENT_ID), ("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())];
            return refresh_form(net, hosts, p, t, url, &[], &form).await;
        }
        P::GeminiCli => {
            let form = [("client_id", GEMINI_CLIENT_ID), ("client_secret", GEMINI_CLIENT_SECRET), ("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())];
            return refresh_form(net, hosts, p, t, hosts.url(GOOGLE_TOKEN).map_err(fail)?, &[], &form).await;
        }
        P::Antigravity => {
            use disguise::antigravity as ide;
            let form = [("client_id", ide::CLIENT_ID), ("client_secret", ide::CLIENT_SECRET), ("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())];
            return refresh_form(net, hosts, p, t, hosts.url(GOOGLE_TOKEN).map_err(fail)?, &[], &form).await;
        }
        P::Copilot | P::Meta | P::Devin => return Ok(()),
    };
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &url, &headers, body).await.map_err(fail)?;
    apply_refresh(p, t, status, &v)
}

async fn refresh_form(net: &Net, hosts: &Hosts, p: P, t: &mut Tokens, url: url::Url, headers: &[(&str, String)], form: &[(&str, &str)]) -> Result<(), RefreshError> {
    let (status, v) = oauth::call(net, hosts, reqwest::Method::POST, &url, headers, Body::Form(form)).await.map_err(RefreshError::Failed)?;
    apply_refresh(p, t, status, &v)
}

fn apply_refresh(p: P, t: &mut Tokens, status: u16, v: &Value) -> Result<(), RefreshError> {
    if !(200..300).contains(&status) || oauth::text(v, "/access_token").is_none() {
        let why = oauth::why(status, v);
        // The refresh token itself was refused: only signing in again helps.
        let refused = matches!(oauth::oauth_error(v).as_deref(), Some("invalid_grant" | "unauthorized_client" | "invalid_client" | "refresh_token_expired" | "refresh_token_reused"))
            || matches!(status, 400 | 401 | 403);
        return Err(if refused { RefreshError::Refused(why) } else { RefreshError::Failed(why) });
    }
    if p == P::Codex {
        codex_tokens(v, t);
        return Ok(());
    }
    t.access = zt(v, "/access_token").unwrap_or_default();
    if let Some(r) = zt(v, "/refresh_token") {
        t.refresh = Some(r);
    }
    t.expires_at = expires(v, now_ms());
    Ok(())
}

/// The APIs a subscription of `p` speaks for `model`, the one it's sent in first when the client's
/// isn't among them.
pub fn speaks(p: P, model: &str) -> &'static [WireFormat] {
    use WireFormat::*;
    match p {
        P::Claude => &[Messages],
        P::Codex | P::Meta => &[Responses],
        P::Copilot if model.starts_with("claude") => &[Messages, Chat],
        P::Copilot => &[Chat, Responses],
        P::Kimi | P::KimiAi => &[Messages, Chat, Responses],
        P::Xai => &[Responses, Chat],
        // Gemini's own API (or Devin's protobuf) goes up; its answers come back as Messages
        // (`Framing::Gemini`, `Framing::Devin`).
        P::GeminiCli | P::Antigravity | P::Devin => &[Messages],
    }
}

/// Whether `p`'s requests are Gemini's `generateContent` (made by `wire::gemini_request` from
/// the client's own request, not from [`speaks`]'s).
pub fn speaks_gemini(p: P) -> bool {
    matches!(p, P::GeminiCli | P::Antigravity)
}

/// The host an upstream of `p` sends requests to (`route::same_provider`).
pub fn api_host(p: P) -> &'static str {
    match p {
        P::Claude => "api.anthropic.com",
        P::Codex => "chatgpt.com",
        P::Copilot => "api.githubcopilot.com",
        P::Kimi => "api.kimi.com",
        P::KimiAi => "api.kimi.ai",
        P::Xai => "api.x.ai",
        P::Meta => "api.meta.ai",
        P::GeminiCli => "cloudcode-pa.googleapis.com",
        P::Antigravity => "daily-cloudcode-pa.googleapis.com",
        P::Devin => "server.codeium.com",
    }
}

/// A generation request to `p` on the account's `tokens`: `body` already in `format` with the
/// model set (Gemini's request for a Gemini provider, `wire::devin_request`'s for Devin). The
/// bool says the upstream streams even though the client didn't ask (Codex's backend only
/// streams): its stream is read whole and its last response kept. `session`: the client's
/// session (affinity), which Antigravity and Devin keep a conversation id for.
#[allow(clippy::too_many_arguments)]
pub fn request(hosts: &Hosts, p: P, spec: &agent_proto::UpstreamSpec, tokens: &Tokens, format: WireFormat, mut body: Value, stream: bool, fwd: &Forward, session: Option<&str>) -> Result<(Outgoing, bool), String> {
    let mut headers = vec![("user-agent".to_string(), fwd.user_agent.clone()), ("content-type".to_string(), "application/json".to_string())];
    let mut bearer = format!("Bearer {}", tokens.access.as_str());
    let mut collect = false;
    let mut framing = Framing::Http;
    // A body that isn't JSON (Devin's protobuf).
    let mut raw: Option<Vec<u8>> = None;
    let client = |names: &[&str], headers: &mut Vec<(String, String)>| {
        for (k, v) in &fwd.client {
            if names.contains(&k.as_str()) {
                headers.push((k.clone(), v.clone()));
            }
        }
    };
    let anthropic = |headers: &mut Vec<(String, String)>, oauth_beta: bool| {
        headers.push(("anthropic-version".into(), fwd.anthropic_version.clone().unwrap_or_else(|| "2023-06-01".into())));
        let mut betas: Vec<String> = fwd.anthropic_beta.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|b| !b.is_empty()).map(str::to_string).collect();
        if oauth_beta && !betas.iter().any(|b| b == CLAUDE_OAUTH_BETA) {
            betas.push(CLAUDE_OAUTH_BETA.into());
        }
        if !betas.is_empty() {
            headers.push(("anthropic-beta".into(), betas.join(",")));
        }
    };
    let url = match (p, format) {
        (P::Claude, WireFormat::Messages) => {
            anthropic(&mut headers, true);
            client(&["x-app"], &mut headers);
            crate::cloak::claude_request(spec, &mut body, &mut headers, fwd, session, true, true);
            hosts.url(CLAUDE_API)?
        }
        (P::Codex, WireFormat::Responses) => {
            if let Some(o) = body.as_object_mut() {
                for k in [
                    "previous_response_id",
                    "prompt_cache_options",
                    "prompt_cache_retention",
                    "safety_identifier",
                    "stream_options",
                    "max_completion_tokens",
                    "max_tokens",
                    "temperature",
                    "top_p",
                    "truncation",
                    "user",
                ] {
                    o.remove(k);
                }
                codex_input(o);
                o.insert("stream".into(), Value::Bool(true));
                o.insert("store".into(), Value::Bool(false));
                if o.get("instructions").is_none_or(Value::is_null) {
                    o.insert("instructions".into(), Value::String(String::new()));
                }
            }
            collect = !stream;
            if let Some(a) = &tokens.account_id {
                headers.push(("chatgpt-account-id".into(), a.clone()));
            }
            client(&["originator", "version", "session_id"], &mut headers);
            crate::cloak::codex_request(spec, &mut headers, fwd);
            hosts.url(CODEX_API)?
        }
        (P::Copilot, f) => {
            let base = tokens.base_url.as_deref().unwrap_or(COPILOT_DEFAULT_API);
            let base = hosts.trusted(base, COPILOT_HOSTS)?;
            headers.push(("x-github-api-version".into(), COPILOT_API_VERSION.into()));
            let path = match f {
                WireFormat::Messages => {
                    anthropic(&mut headers, false);
                    "/v1/messages"
                }
                WireFormat::Chat => "/chat/completions",
                WireFormat::Responses => "/responses",
            };
            join(&base, path)?
        }
        (P::Kimi | P::KimiAi, f) => {
            let (_, api) = kimi_hosts(p);
            for (k, v) in kimi_headers(tokens.device_id.as_deref().unwrap_or_default()) {
                headers.push((k.into(), v));
            }
            let path = match f {
                WireFormat::Messages => {
                    anthropic(&mut headers, false);
                    "/v1/messages"
                }
                WireFormat::Chat => "/v1/chat/completions",
                WireFormat::Responses => "/v1/responses",
            };
            hosts.url(&format!("{api}{path}"))?
        }
        (P::Xai, WireFormat::Responses) => hosts.url(&format!("{XAI_API}/responses"))?,
        (P::Xai, WireFormat::Chat) => hosts.url(&format!("{XAI_API}/chat/completions"))?,
        (P::Meta, WireFormat::Responses) => {
            let base = hosts.trusted(tokens.base_url.as_deref().unwrap_or(META_DEFAULT_API), META_HOSTS)?;
            join(&base, "/responses")?
        }
        (P::GeminiCli, _) => {
            // `body` is already Gemini's request (`wire::gemini_request`): it goes in Code
            // Assist's envelope with the model and the account's project.
            let project = tokens.project.clone().ok_or("the account has no Code Assist project: sign in again")?;
            let model = body.get("model").and_then(Value::as_str).map(str::to_string).unwrap_or_default();
            if let Some(o) = body.as_object_mut() {
                o.remove("model");
            }
            body = json!({ "model": model, "project": project, "request": body });
            framing = Framing::Gemini;
            if stream { hosts.url(&format!("{CODE_ASSIST}:streamGenerateContent?alt=sse"))? } else { hosts.url(&format!("{CODE_ASSIST}:generateContent"))? }
        }
        (P::Antigravity, _) => {
            // Gemini's request in Code Assist's envelope, as the IDE sends it
            // (`geminiToAntigravityDocForAuthWithFailover`): its `userAgent`, an agent turn, and
            // the conversation's ids.
            use disguise::antigravity as ide;
            let project = tokens.project.clone().ok_or("the account has no Code Assist project: sign in again")?;
            let model = body.get("model").and_then(Value::as_str).map(str::to_string).unwrap_or_default();
            let cascade = conversation_id(&project, session);
            let trajectory = oauth::random_uuid();
            if let Some(o) = body.as_object_mut() {
                o.remove("model");
                o.insert("sessionId".into(), Value::String(cascade.clone()));
                o.insert("labels".into(), json!({ "cascade_id": cascade, "trajectory_id": trajectory, "request_id": format!("{trajectory}-1") }));
            }
            let request_id = format!("{}/{cascade}/{}/{trajectory}/1", ide::REQUEST_TYPE, now_ms());
            body = json!({
                "model": model,
                "project": project,
                "userAgent": ide::BODY_USER_AGENT,
                "requestType": ide::REQUEST_TYPE,
                "requestId": request_id,
                "request": body,
            });
            headers[0].1 = ide::user_agent();
            framing = Framing::Gemini;
            if stream { hosts.url(&format!("{ANTIGRAVITY_API}:streamGenerateContent?alt=sse"))? } else { hosts.url(&format!("{ANTIGRAVITY_API}:generateContent"))? }
        }
        (P::Devin, _) => {
            // `devin-cli`'s `GetChatMessage`: always a stream of Connect frames, read as Messages
            // (`Framing::Devin`); its auth is the session token twice.
            let cascade = conversation_id(tokens.access.as_str(), session);
            let proto = crate::wire::devin_proto(&body, tokens.access.as_str(), &cascade).map_err(|e| e.to_string())?;
            raw = Some(crate::wire::connect_frame(&proto));
            headers.clear();
            if disguise::devin::SENDS_USER_AGENT {
                headers.push(("user-agent".into(), fwd.user_agent.clone()));
            }
            headers.push(("content-type".into(), "application/connect+proto".into()));
            headers.push(("connect-protocol-version".into(), "1".into()));
            headers.push(("accept".into(), "*/*".into()));
            headers.push(("sentry-trace".into(), disguise::devin::sentry_trace()));
            bearer = format!("Basic {0}-{0}", tokens.access.as_str());
            framing = Framing::Devin;
            hosts.url(DEVIN_CHAT)?
        }
        (p, f) => return Err(format!("{} doesn't speak {f:?}", p.label())),
    };
    headers.push(("authorization".into(), bearer));
    if (stream || collect) && raw.is_none() {
        headers.push(("accept".into(), "text/event-stream".into()));
    }
    let body = match raw {
        Some(b) => b,
        None => serde_json::to_vec(&body).map_err(|e| e.to_string())?,
    };
    Ok((Outgoing { method: reqwest::Method::POST, url, headers, body: Some(body), framing }, collect))
}

/// What OpenAI's Responses API takes as `input` and Codex's backend refuses, as it takes it
/// (`codex_openai-responses_request.go`): a plain string is one user message, `system` is
/// `developer`, and a call without arguments has `{}`.
fn codex_input(o: &mut serde_json::Map<String, Value>) {
    if let Some(Value::String(s)) = o.get("input") {
        let text = json!([{ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": s }] }]);
        o.insert("input".into(), text);
    }
    for item in o.get_mut("input").and_then(Value::as_array_mut).into_iter().flatten() {
        if item["role"] == "system" {
            item["role"] = Value::from("developer");
        }
        if item["type"] == "function_call" && item["arguments"].as_str().is_some_and(|a| a.trim().is_empty()) {
            item["arguments"] = Value::from("{}");
        }
    }
}

/// The models `p` says the account may use, newest catalogue each time. `Ok(None)`: it has no
/// such list (Code Assist for Gemini CLI, Devin): [`known_models`] stands in.
pub async fn list(net: &Net, hosts: &Hosts, p: P, tokens: &Tokens) -> Result<Option<Vec<String>>, String> {
    let mut headers = vec![("user-agent".to_string(), crate::server::user_agent(None)), ("accept".to_string(), "application/json".to_string())];
    headers.push(("authorization".into(), format!("Bearer {}", tokens.access.as_str())));
    let mut post: Option<Value> = None;
    let url = match p {
        P::Claude => {
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            headers.push(("anthropic-beta".into(), CLAUDE_OAUTH_BETA.into()));
            hosts.url(&format!("{CLAUDE_MODELS}?limit=1000"))?
        }
        P::Codex => {
            if let Some(a) = &tokens.account_id {
                headers.push(("chatgpt-account-id".into(), a.clone()));
            }
            hosts.url(&format!("{CODEX_MODELS}?client_version={CODEX_MODELS_VERSION}"))?
        }
        P::Copilot => {
            headers.push(("x-github-api-version".into(), COPILOT_API_VERSION.into()));
            join(&hosts.trusted(tokens.base_url.as_deref().unwrap_or(COPILOT_DEFAULT_API), COPILOT_HOSTS)?, "/models")?
        }
        P::Kimi | P::KimiAi => {
            for (k, v) in kimi_headers(tokens.device_id.as_deref().unwrap_or_default()) {
                headers.push((k.into(), v));
            }
            hosts.url(&format!("{}/v1/models", kimi_hosts(p).1))?
        }
        P::Xai => hosts.url(&format!("{XAI_API}/models"))?,
        P::Meta => join(&hosts.trusted(tokens.base_url.as_deref().unwrap_or(META_DEFAULT_API), META_HOSTS)?, "/models")?,
        P::Antigravity => {
            headers[0].1 = disguise::antigravity::user_agent();
            headers.push(("content-type".into(), "application/json".into()));
            post = Some(tokens.project.as_ref().map_or_else(|| json!({}), |p| json!({ "project": p })));
            hosts.url(&format!("{ANTIGRAVITY_API}:fetchAvailableModels"))?
        }
        P::GeminiCli | P::Devin => return Ok(None),
    };
    let method = if post.is_some() { reqwest::Method::POST } else { reqwest::Method::GET };
    let body = post.map(|b| b.to_string().into_bytes());
    let out = Outgoing { method, url, headers, body, framing: Framing::Http };
    let resp = crate::upstream::send_on(net, out, hosts.allow_private())?.send().await.map_err(|e| crate::server::error_chain(&e))?;
    let status = resp.status();
    let body = crate::server::read_capped(resp, crate::upstream::MAX_LIST).await?;
    if !status.is_success() {
        return Err(format!("{status}"));
    }
    let ids = model_ids(&serde_json::from_slice(&body).map_err(|_| "the answer isn't JSON".to_string())?);
    if ids.is_empty() { Err("the answer lists no models".into()) } else { Ok(Some(ids)) }
}

/// The ids in a model list: `data[].id` (OpenAI's and Anthropic's shape), Codex's
/// `models[].slug` less the ones it hides, or Antigravity's `models` by id.
fn model_ids(v: &Value) -> Vec<String> {
    let ids: Vec<&str> = match (v.get("data"), v.get("models")) {
        (Some(Value::Array(a)), _) => a.iter().filter_map(|m| m["id"].as_str()).collect(),
        (_, Some(Value::Array(a))) => a.iter().filter(|m| m["visibility"] != "hide").filter_map(|m| m["slug"].as_str()).collect(),
        (_, Some(Value::Object(o))) => o.keys().map(String::as_str).collect(),
        _ => Vec::new(),
    };
    ids.into_iter().filter(|id| !id.is_empty() && id.len() <= 256).take(crate::upstream::MAX_MODELS).map(str::to_string).collect()
}

/// What `p` is known to serve (CLIProxyAPI's catalogue, `internal/registry/models`, December
/// 2026): shown only while the provider's own list can't be had. It limits nothing: a model
/// that isn't here is still served when it's asked for.
pub fn known_models(p: P) -> &'static [&'static str] {
    match p {
        P::Claude => &[
            "claude-opus-5-6",
            "claude-opus-5-5",
            "claude-sonnet-5-6",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
            "claude-fable-5-1",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4-8",
            "claude-sonnet-4-6",
            "claude-haiku-4-5-20251001",
        ],
        P::Codex => &["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-astra", "gpt-6-sol", "gpt-6-luna", "gpt-5.6-luna"],
        P::Copilot => &["claude-opus-5.6", "claude-sonnet-5.6", "claude-haiku-5.5", "gpt-6.2-sol", "gpt-6.2-astra", "gpt-6-luna", "gemini-4-argon", "gemini-4-carbon", "grok-4.7"],
        P::Kimi | P::KimiAi => &["kimi-k3.1-pro", "kimi-k3", "kimi-k2.8", "kimi-k2.8-code"],
        P::Xai => &["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"],
        P::Meta => &["muse-ember-1.1", "muse-wonder-full-1.0", "muse-wonder-1.0", "muse-spark-1.3"],
        P::GeminiCli => &[
            "gemini-3.1-pro-preview",
            "gemini-3-pro-preview",
            "gemini-3-flash-preview",
            "gemini-3.1-flash-lite-preview",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
        P::Antigravity => &["gemini-4-argon-high", "gemini-4-carbon-high", "gemini-3.8-flash-high", "claude-opus-5-5-high", "claude-sonnet-5-5-high"],
        P::Devin => &["swe-2-1", "swe-2", "swe-2-flash"],
    }
}

/// A conversation's id at a provider that keeps one (Antigravity's session and cascade, Devin's
/// cascade): the same for a client's session on one account, a new one without a session.
fn conversation_id(account: &str, session: Option<&str>) -> String {
    let Some(session) = session else { return oauth::random_uuid() };
    let digest = <roll_crypto::sha2::Sha256 as roll_crypto::sha2::Digest>::digest(format!("{account}\0{session}").as_bytes());
    oauth::uuid_of(digest[..16].try_into().unwrap_or_default())
}

fn join(base: &url::Url, path: &str) -> Result<url::Url, String> {
    let mut u = base.clone();
    let joined = format!("{}{path}", u.path().trim_end_matches('/'));
    u.set_path(&joined);
    Ok(u)
}
