//! roll's model gateway (docs/code/gateway.md): one of the owner's machines runs
//! `crates/model-gateway` inside its daemon, and the owner's other machines send their providers'
//! model requests to it with a client key of their own.
//!
//! Its upstreams are API keys and compatible base URLs the owner pays for, and the owner's own
//! subscription sign-ins (`subscription` upstreams, [`SubscriptionProvider`]): signed in on the
//! host (`gateway.signin.*`), kept only there, and taken in turn, the next after a 429 (the
//! owner's choice). It never presents one client as another, and never moves between API keys of
//! one provider to get around that provider's rate limits: it fails over between upstreams on
//! errors and outages, by the owner's priority.
//!
//! - **Settings** ([`GatewaySettings`]) hold no secret: upstream keys arrive sealed to the gateway
//!   daemon (`gateway.key`, the endpoints' `roll-seal-v1` box with the context
//!   [`upstream_key_context`]), and client keys are minted by the gateway, sealed straight to the
//!   machine that uses them (`gateway.client.issue`), and kept by the gateway only as a hash.
//! - **What the daemon reports** ([`GatewayInfo`], in `MachineConfig::gateway`) is the settings,
//!   where each upstream's key comes from, the clients and whether it runs. Health, usage and the
//!   request log are queries (`gateway.status`, `gateway.usage`, `gateway.log`).
//! - **The plan** ([`GatewayPlan`]) is the owner's, kept on the relay: which machine hosts the
//!   gateway, the URLs members reach it by, and which machines use it. The relay joins a machine
//!   by asking the host for a client key sealed to that machine and passing the box on in
//!   `endpoint.set`; it never calls the gateway itself.

use crate::{KeyChange, KeyState, MachineId, Millis, ProviderId, SealedSecret};
use serde::{Deserialize, Serialize};

/// The limits [`GatewaySettings::check`] holds settings to, and the queries' caps.
pub mod gateway_limits {
    pub const ID: usize = 64;
    pub const NAME: usize = 64;
    pub const URL: usize = 2048;
    /// Upstreams per gateway.
    pub const UPSTREAMS: usize = 32;
    /// Routes per gateway.
    pub const ROUTES: usize = 256;
    /// Targets per route.
    pub const TARGETS: usize = 16;
    /// Model patterns per upstream, and price rows.
    pub const MODELS: usize = 256;
    pub const MODEL: usize = 256;
    /// Extra listen addresses (besides loopback).
    pub const LISTEN: usize = 8;
    /// Client keys (one per machine that uses the gateway, plus a few by hand).
    pub const CLIENTS: usize = 256;
    /// Extra headers per upstream.
    pub const HEADERS: usize = 16;
    pub const HEADER: usize = 1024;
    /// Request log entries one `gateway.log` answers.
    pub const LOG_PAGE: u16 = 200;
    /// Rows one `gateway.usage` answers.
    pub const USAGE_ROWS: usize = 5000;
    /// The members' endpoint id (`EndpointSpec::id`) on every machine that uses the gateway.
    pub const ENDPOINT_ID: &str = "roll-gateway";
    /// A move's box (`gateway.export` → `gateway.import`), base64url: every upstream key and
    /// account sign-in at once.
    pub const MOVE_SEALED: usize = 2 << 20;
    /// A move's id (`gwm_` and hex).
    pub const MOVE_ID: usize = 64;
    /// Model patterns one key may name.
    pub const KEY_MODELS: usize = 32;
    /// Client keys one `gateway.usage` may be narrowed to (a person's own, "Your model access").
    pub const USAGE_CLIENTS: usize = 64;
    /// Public keys one person may hold on a gateway they don't manage.
    pub const PERSON_KEYS: usize = 16;
    /// Accounts one person may connect to a gateway they don't manage.
    pub const PERSON_ACCOUNTS: usize = 16;
    /// A roll user id (`added_by`, `created_by`).
    pub const USER_ID: usize = 128;
    /// Models one person's page lists.
    pub const ME_ROWS: usize = 8;
}

/// The associated data an upstream's key is sealed with (`gateway.key`), so a box made for one
/// upstream (or for an endpoint) never opens as another's key.
pub fn upstream_key_context(upstream: &str) -> String {
    format!("roll-gateway-upstream:{upstream}")
}

/// The associated data roll's relay seals an upstream's `roll://` key with
/// (`gateway.upstream_key`): not [`upstream_key_context`], so one never opens as the other.
pub fn upstream_ref_context(upstream: &str) -> String {
    format!("roll-gateway-upstream-ref:{upstream}")
}

/// Why a move from a gateway too old to export (a roll from before moves) left an upstream's key
/// behind, word for word: the dashboard counts them ("2 API keys need adding again").
pub const MOVE_OLD_KEY: &str = "the old machine's roll was too old to move it: add it again";
/// The same for an account's sign-in.
pub const MOVE_OLD_SIGNIN: &str = "the old machine's roll was too old to move it: sign in again";

/// The associated data a move's box is sealed with (`gateway.export` on the gateway's machine,
/// `gateway.import` on the one it moves to): it opens only on the machine it was sealed to, and
/// only for that move, never as any other key.
pub fn move_context(move_id: &str) -> String {
    format!("roll-gateway-move:{move_id}")
}

/// A move's id: 1 to [`gateway_limits::MOVE_ID`] of `a-z`, `0-9` and `_`.
pub fn check_move_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > gateway_limits::MOVE_ID || !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
        return Err(format!("a move's id is 1 to {} of a-z, 0-9 and _", gateway_limits::MOVE_ID));
    }
    Ok(())
}

/// A move's box: its shape, at most [`gateway_limits::MOVE_SEALED`] (only its recipient can tell
/// whether it opens).
pub fn check_move_box(sealed: &SealedSecret) -> Result<(), String> {
    roll_seal::Sealed::from(sealed).check_shape(gateway_limits::MOVE_SEALED).map(|_| ()).map_err(|_| "a move's box isn't a roll-seal-v1 or roll-seal-v2-p256 box of at most 2 MiB".into())
}

/// An API a request or an upstream speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireFormat {
    /// Anthropic Messages (`POST /v1/messages`): Claude Code.
    Messages,
    /// OpenAI Chat Completions (`POST /v1/chat/completions`): most ACP agents and SDKs.
    Chat,
    /// OpenAI Responses (`POST /v1/responses`): Codex.
    Responses,
}

/// Who an upstream is, which decides its URL, how it's authenticated and what it speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamKind {
    /// api.anthropic.com (or `base_url`): Messages, `x-api-key`.
    Anthropic,
    /// api.openai.com/v1 (or `base_url`): Chat and Responses, a bearer key.
    Openai,
    /// Azure OpenAI: `base_url` is `https://<resource>.openai.azure.com`; the `api-key` header;
    /// Chat and Responses through its `/openai/v1` API. Model names are deployment names.
    AzureOpenai,
    /// Amazon Bedrock in `region`: Anthropic models through InvokeModel(WithResponseStream).
    /// The key is a Bedrock API key (a bearer token), or `ACCESS_KEY_ID:SECRET_ACCESS_KEY` for
    /// SigV4.
    Bedrock,
    /// Google Vertex AI in `project` and `region`: Anthropic models through `rawPredict`, other
    /// models through its OpenAI-compatible Chat endpoint. The key is a service account's JSON.
    Vertex,
    /// openrouter.ai/api/v1 (or `base_url`): Chat, a bearer key.
    Openrouter,
    /// Any base URL that speaks Messages (`<base>/v1/messages`).
    AnthropicCompatible,
    /// Any base URL that speaks Chat (`<base>/chat/completions`, `base_url` includes `/v1`), and
    /// Responses too when `responses` is set.
    OpenaiCompatible,
    /// The owner's subscription sign-ins of `provider` (docs/code/gateway.md, "Subscriptions"):
    /// the accounts signed in on this gateway (`gateway.signin.*`), one per request, moving to
    /// the next after a 429. No key and no base URL: each provider's hosts are fixed.
    Subscription,
}

/// A provider whose subscription sign-ins the gateway holds (docs/code/gateway.md,
/// "Subscriptions"): CLIProxyAPI's sign-ins (v8.1.20 and its own Gemini CLI plugin). Every one
/// goes out as roll except Antigravity and Devin, which work only as their own clients and
/// present roll as them at the owner's request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SubscriptionProvider {
    /// Claude Pro/Max: Claude Code's OAuth (a browser sign-in, its code pasted back).
    #[serde(rename = "claude")]
    Claude,
    /// ChatGPT plans through Codex's OAuth (a device code, or a browser sign-in).
    #[serde(rename = "codex")]
    Codex,
    /// GitHub Copilot: GitHub's device flow, then Copilot's own token.
    #[serde(rename = "copilot")]
    Copilot,
    /// Kimi Code on kimi.com (a device code).
    #[serde(rename = "kimi")]
    Kimi,
    /// Kimi Code on kimi.ai (a device code).
    #[serde(rename = "kimi-ai")]
    KimiAi,
    /// xAI's Grok CLI sign-in (a device code).
    #[serde(rename = "xai")]
    Xai,
    /// Meta's Muse Code sign-in (a device code; the key it mints).
    #[serde(rename = "meta")]
    Meta,
    /// A Google account's Gemini Code Assist (Gemini CLI's OAuth: a browser sign-in, the address
    /// pasted back; requests to Code Assist's `v1internal` API).
    #[serde(rename = "gemini-cli")]
    GeminiCli,
    /// A Google account's Antigravity (the Antigravity IDE's OAuth: a browser sign-in, the
    /// address pasted back; requests to Code Assist's `v1internal` API as the IDE).
    #[serde(rename = "antigravity")]
    Antigravity,
    /// Devin (Windsurf/Codeium) through `devin-cli`'s sign-in: a browser sign-in, its code pasted
    /// back; requests to Codeium's Connect-RPC API as `devin-cli`.
    #[serde(rename = "devin")]
    Devin,
}

impl SubscriptionProvider {
    pub const ALL: [SubscriptionProvider; 10] = [
        SubscriptionProvider::Claude,
        SubscriptionProvider::Codex,
        SubscriptionProvider::Copilot,
        SubscriptionProvider::Kimi,
        SubscriptionProvider::KimiAi,
        SubscriptionProvider::Xai,
        SubscriptionProvider::Meta,
        SubscriptionProvider::GeminiCli,
        SubscriptionProvider::Antigravity,
        SubscriptionProvider::Devin,
    ];

    /// Its id (`claude`, `kimi-ai`): what `gateway.signin.start` names.
    pub fn id(self) -> &'static str {
        match self {
            SubscriptionProvider::Claude => "claude",
            SubscriptionProvider::Codex => "codex",
            SubscriptionProvider::Copilot => "copilot",
            SubscriptionProvider::Kimi => "kimi",
            SubscriptionProvider::KimiAi => "kimi-ai",
            SubscriptionProvider::Xai => "xai",
            SubscriptionProvider::Meta => "meta",
            SubscriptionProvider::GeminiCli => "gemini-cli",
            SubscriptionProvider::Antigravity => "antigravity",
            SubscriptionProvider::Devin => "devin",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SubscriptionProvider::Claude => "Claude",
            SubscriptionProvider::Codex => "ChatGPT (Codex)",
            SubscriptionProvider::Copilot => "GitHub Copilot",
            SubscriptionProvider::Kimi => "Kimi (kimi.com)",
            SubscriptionProvider::KimiAi => "Kimi (kimi.ai)",
            SubscriptionProvider::Xai => "xAI Grok",
            SubscriptionProvider::Meta => "Meta Muse",
            SubscriptionProvider::GeminiCli => "Gemini (Google account)",
            SubscriptionProvider::Antigravity => "Antigravity",
            SubscriptionProvider::Devin => "Devin",
        }
    }

    /// The sign-in flows it has, the default first.
    pub fn flows(self) -> &'static [SigninFlow] {
        match self {
            SubscriptionProvider::Claude | SubscriptionProvider::GeminiCli | SubscriptionProvider::Antigravity | SubscriptionProvider::Devin => &[SigninFlow::Browser],
            SubscriptionProvider::Codex => &[SigninFlow::Device, SigninFlow::Browser],
            _ => &[SigninFlow::Device],
        }
    }

    /// The models an upstream of it serves when its settings name none.
    pub fn default_models(self) -> &'static [&'static str] {
        match self {
            SubscriptionProvider::Claude => &["claude-*"],
            SubscriptionProvider::Codex => &["gpt-*", "codex-*"],
            SubscriptionProvider::Copilot => &["gpt-*", "claude-*", "gemini-*", "grok-*"],
            SubscriptionProvider::Kimi | SubscriptionProvider::KimiAi => &["kimi-*"],
            SubscriptionProvider::Xai => &["grok-*"],
            SubscriptionProvider::Meta => &["muse-*"],
            SubscriptionProvider::GeminiCli => &["gemini-*"],
            SubscriptionProvider::Antigravity => &["gemini-*", "claude-*"],
            // Devin's own model ids (`swe-2-high`), or any of its ids behind `devin/`.
            SubscriptionProvider::Devin => &["swe-*", "devin/*"],
        }
    }

    /// The upstream id a first sign-in adds for it (`claude-subscription`).
    pub fn upstream_id(self) -> String {
        format!("{}-subscription", self.id())
    }

    pub fn parse(id: &str) -> Option<SubscriptionProvider> {
        SubscriptionProvider::ALL.into_iter().find(|p| p.id() == id)
    }
}

/// How a person signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigninFlow {
    /// They open `url`, enter `code` there, and the gateway polls until the provider says yes.
    Device,
    /// They open `url` and sign in; the provider sends their browser to a `localhost` address
    /// that doesn't load, and they paste that address (or the code the page shows) back
    /// (`gateway.signin.finish`).
    Browser,
}

/// The associated data the pasted address (or code) of a browser sign-in is sealed with
/// (`gateway.signin.finish`), so it opens only on the gateway's host, for that sign-in.
pub fn signin_context(signin: &str) -> String {
    format!("roll-gateway-signin:{signin}")
}

/// `gateway.signin.start`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySignin {
    /// `gws_…`: what `finish`, `status` and `cancel` name.
    pub id: String,
    pub provider: SubscriptionProvider,
    pub flow: SigninFlow,
    /// Where the person goes: the provider's sign-in page, or its device page.
    pub url: String,
    /// A device flow's code, to type in at `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// When the sign-in stops waiting.
    pub expires_at: Millis,
}

/// Where a sign-in is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigninState {
    Waiting,
    Done,
    Failed,
    Expired,
}

/// `gateway.signin.status`'s (and `finish`'s) answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySigninStatus {
    pub id: String,
    pub state: SigninState,
    /// The account it made (or signed in again), once `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Who started it (a roll user id, as `gateway.signin.start` said): the relay lets only them,
    /// or someone who manages the gateway, finish or cancel it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
}

/// An account's health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    /// In use.
    Ready,
    /// Its token is being renewed.
    Refreshing,
    /// The provider asked to wait (a 429), until `cooling_until`.
    Cooling,
    /// Its last requests failed; it's tried again shortly.
    Failed,
    /// The provider no longer takes its sign-in (its refresh was refused): sign in again.
    SignedOut,
    /// Whoever connected it (or someone who manages the gateway) paused it: no request goes to it
    /// until it's resumed (`gateway.account.pause`).
    Paused,
}

/// A subscription account signed in on the gateway (never a token).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayAccount {
    /// `gwa_…`.
    pub id: String,
    pub provider: SubscriptionProvider,
    /// What the provider calls it (a GitHub login, an organisation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub state: AccountState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooling_until: Option<Millis>,
    /// The provider has turned down every request since then, though its sign-in still renews (its
    /// plan ended, say). Unset: it hasn't, or not for long enough to mean it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_since: Option<Millis>,
    pub created_at: Millis,
    /// Who connected it (a roll user id): only they, or someone who manages the gateway, pause or
    /// remove it. Unset: connected before roll kept it, or on a standalone gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
}

impl UpstreamKind {
    pub fn label(self) -> &'static str {
        match self {
            UpstreamKind::Anthropic => "Anthropic",
            UpstreamKind::Openai => "OpenAI",
            UpstreamKind::AzureOpenai => "Azure OpenAI",
            UpstreamKind::Bedrock => "Amazon Bedrock",
            UpstreamKind::Vertex => "Google Vertex AI",
            UpstreamKind::Openrouter => "OpenRouter",
            UpstreamKind::AnthropicCompatible => "Anthropic-compatible",
            UpstreamKind::OpenaiCompatible => "OpenAI-compatible",
            UpstreamKind::Subscription => "Subscription",
        }
    }

    /// The base URL used when the spec has none (`None`: the kind needs one).
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            UpstreamKind::Anthropic => Some("https://api.anthropic.com"),
            UpstreamKind::Openai => Some("https://api.openai.com/v1"),
            UpstreamKind::Openrouter => Some("https://openrouter.ai/api/v1"),
            // Built from `region` (and `project`).
            UpstreamKind::Bedrock | UpstreamKind::Vertex => None,
            UpstreamKind::AzureOpenai | UpstreamKind::AnthropicCompatible | UpstreamKind::OpenaiCompatible => None,
            // Each provider's own hosts (`model-gateway/src/subscription`).
            UpstreamKind::Subscription => None,
        }
    }

    /// Whether the kind needs `base_url` set.
    pub fn needs_base_url(self) -> bool {
        matches!(self, UpstreamKind::AzureOpenai | UpstreamKind::AnthropicCompatible | UpstreamKind::OpenaiCompatible)
    }
}

/// How a request that isn't already from a provider's own client is presented upstream
/// (the "cloaking" CLIProxyAPI does): `auto` and `always` cloak non-native requests, `never` keeps
/// the caller's shape, `uncloak` strips Claude Code's identity from non-native Claude requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloakMode {
    #[default]
    Auto,
    Always,
    Never,
    Uncloak,
}

/// A literal or RE2-style regex replacement in a cloaked request's text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloakPatternReplace {
    pub pattern: String,
    #[serde(default)]
    pub replacement: String,
}

/// Per-upstream request cloaking (CLIProxyAPI's cloak controls): how non-native clients are
/// presented as the provider's own client, and what is rewritten in their bodies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloakSpec {
    #[serde(default)]
    pub mode: CloakMode,
    /// Drop the caller's system prompt; keep only the provider client's identity blocks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strict_mode: bool,
    /// Claude: `cli` (default) or `sdk-cli` (the non-interactive SDK's identity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    /// Extra system text inserted after the identity blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_prefix: Option<String>,
    /// Put the caller's system prompt in the first user message as a `<system-reminder>`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caller_system_as_reminder: bool,
    /// Claude: `5m`, `1h`, or unset (the CLI default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<String>,
    /// Claude: `claude-code-cli` gives an API key the Claude Code CLI fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sensitive_words: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sensitive_words_replace: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sensitive_patterns_replace: Vec<CloakPatternReplace>,
    /// The client identity presented upstream (unset: the provider's tested baseline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Codex's `originator` header when cloaked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originator: Option<String>,
    /// Claude: the timezone for the injected currentDate (`Asia/Singapore`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Claude: add the CLI's `diagnostics` body field and `cache-diagnosis` beta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject_diagnostics: Option<bool>,
}

impl Default for CloakSpec {
    fn default() -> Self {
        CloakSpec {
            mode: CloakMode::Auto,
            strict_mode: false,
            entrypoint: None,
            system_prompt_prefix: None,
            caller_system_as_reminder: false,
            cache_ttl: None,
            fingerprint_profile: None,
            sensitive_words: Vec::new(),
            sensitive_words_replace: Vec::new(),
            sensitive_patterns_replace: Vec::new(),
            user_agent: None,
            originator: None,
            timezone: None,
            inject_diagnostics: None,
        }
    }
}

impl CloakSpec {
    fn check(mut self) -> Result<CloakSpec, String> {
        let text = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let one_line = |v: &str, what: &str, max: usize| {
            if v.len() > max || v.chars().any(|c| c.is_control()) {
                Err(format!("{what} is one line of at most {max} bytes"))
            } else {
                Ok(())
            }
        };
        self.entrypoint = text(self.entrypoint);
        if let Some(e) = &self.entrypoint {
            one_line(e, "cloak entrypoint", 64)?;
            if e != "cli" && e != "sdk-cli" {
                return Err("cloak entrypoint is cli or sdk-cli".into());
            }
        }
        self.cache_ttl = text(self.cache_ttl);
        if let Some(t) = &self.cache_ttl
            && t != "5m"
            && t != "1h"
        {
            return Err("cloak cache_ttl is 5m or 1h".into());
        }
        self.fingerprint_profile = text(self.fingerprint_profile);
        if let Some(f) = &self.fingerprint_profile
            && f != "claude-code-cli"
            && f != "oauth-cli"
        {
            return Err("cloak fingerprint_profile is claude-code-cli".into());
        }
        if self.system_prompt_prefix.as_ref().is_some_and(|v| v.len() > 64 * 1024 || v.contains('\0')) {
            return Err("cloak system_prompt_prefix is at most 64 KiB of text".into());
        }
        self.system_prompt_prefix = self.system_prompt_prefix.take().filter(|v| !v.trim().is_empty());
        for (k, v) in [
            ("user_agent", self.user_agent.take()),
            ("originator", self.originator.take()),
            ("timezone", self.timezone.take()),
        ] {
            let v = text(v);
            if let Some(v) = &v {
                one_line(v, &format!("cloak {k}"), 256)?;
            }
            match k {
                "user_agent" => self.user_agent = v,
                "originator" => self.originator = v,
                _ => self.timezone = v,
            }
        }
        if self.sensitive_words.len() > 64 || self.sensitive_words_replace.len() > 64 || self.sensitive_patterns_replace.len() > 64 {
            return Err("cloak replacements are at most 64 each".into());
        }
        for w in self.sensitive_words.iter_mut().chain(self.sensitive_words_replace.iter_mut().flat_map(|(a, b)| [a, b])) {
            *w = w.trim().to_string();
            if w.len() > 256 || w.chars().any(|c| c.is_control()) {
                return Err("a cloak sensitive word is one line of at most 256 bytes".into());
            }
        }
        for r in &mut self.sensitive_patterns_replace {
            r.pattern = r.pattern.trim().to_string();
            if r.pattern.is_empty() || r.pattern.len() > 512 || r.pattern.chars().any(|c| c.is_control()) {
                return Err("a cloak replacement pattern is one line of 1 to 512 bytes".into());
            }
            if r.replacement.len() > 1024 || r.replacement.chars().any(|c| c.is_control()) {
                return Err("a cloak replacement is one line of at most 1024 bytes".into());
            }
        }
        Ok(self)
    }
}

/// How several eligible credentials are chosen for a request (CLIProxyAPI's routing strategies).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    /// In the owner's order (priority, then settings order): the first healthy one serves.
    #[default]
    Priority,
    /// Take turns among the eligible credentials.
    RoundRobin,
    /// Take turns in proportion to each upstream's weight (0 excludes it).
    WeightedRoundRobin,
}

/// An upstream as the owner sets it: everything but its key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamSpec {
    /// `[a-z0-9_-]`, at most 64; the sealed key is bound to it.
    pub id: String,
    pub name: String,
    pub kind: UpstreamKind,
    /// `http(s)://…` without credentials; see [`UpstreamKind::default_base_url`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Bedrock and Vertex (`us-east-1`, `us-east5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Vertex's project id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The models it serves, exact or a prefix ending in `*` (`claude-*`). Empty: whatever it
    /// lists at `/models` (kinds that can't list need patterns).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// `openai_compatible`: it also speaks Responses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub responses: bool,
    /// Headers sent with every request to it (an organisation id, a project header). Never
    /// `authorization`, `x-api-key` or `api-key`: keys go in the key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Its base URL may be a private, loopback or tailnet address (a model server on the
    /// owner's network). Off: such addresses are refused, literal or resolved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_private: bool,
    /// The key is read on the gateway's machine from 1Password (`op://…`), or comes from roll
    /// secrets (`roll://ENV[/folder]/KEY`: roll's relay sends it sealed to the daemon,
    /// `gateway.upstream_key`), instead of being sealed once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<String>,
    /// Kept but not used.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// `subscription`: whose sign-ins it uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<SubscriptionProvider>,
    /// How non-native clients are presented upstream (CLIProxyAPI's cloak settings). Unset:
    /// subscriptions cloak by default (Claude Code for Claude, Codex for Codex, the IDE for
    /// Antigravity, `devin-cli` for Devin); API keys stay caller-owned unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloak: Option<CloakSpec>,
    /// Higher priority credentials are preferred (`-1000` to `1000`; unset: 0). Ties keep the
    /// settings order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    /// Share in `weighted_round_robin` routing (`0` to `1_000_000`; unset: 1; 0 excludes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
    /// Don't cool this credential down after a 429 (per-upstream override of the gateway's
    /// setting; CLIProxyAPI's `disable-cooling`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_cooling: Option<bool>,
}

/// One step of a route: an upstream, and the model name to ask it for (unset: the client's).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTarget {
    pub upstream: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Where requests for a model go: its targets in order, the first healthy one serving and the
/// next taking over on failover. An alias is a route whose targets rename the model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteSpec {
    /// The model clients ask for: exact, or a prefix ending in `*`. The most specific route wins
    /// (exact, then the longest prefix).
    pub model: String,
    pub targets: Vec<RouteTarget>,
}

/// A model's price, overriding the gateway's built-in list. Micro-dollars per million tokens
/// (`3_000_000` is $3 per million).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPrice {
    /// Exact or a prefix ending in `*`, matched against the upstream's model name.
    pub model: String,
    pub input: u64,
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
}

fn default_port() -> u16 {
    8790
}

fn default_true() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

/// The gateway as the owner sets it on its machine (`gateway.configure` replaces it whole). No
/// secrets: keys come through `gateway.key` and `gateway.client.issue`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySettings {
    /// Off: the gateway stops (its keys, clients and history stay).
    #[serde(default)]
    pub enabled: bool,
    /// One port for every address.
    #[serde(default = "default_port")]
    pub port: u16,
    /// Addresses (IP literals) to listen on besides the loopback addresses: the machine's LAN or
    /// tailnet address, a Docker bridge's gateway. Never an unspecified address (all of IPv4 or
    /// IPv6): the owner names each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listen: Vec<String>,
    /// In priority order: with no route for a model, the first upstream serving it serves, the
    /// next takes over on failover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstreams: Vec<UpstreamSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<RouteSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prices: Vec<ModelPrice>,
    /// Keep request and response bodies in the request log (64 KiB each, a day). Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub log_bodies: bool,
    /// Keep a session (Claude Code's or Codex's session header, else `prompt_cache_key`) on the
    /// upstream it started on while that upstream is healthy, for prompt-cache hits.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub affinity: bool,
    /// Days of usage history kept (the request log keeps 7).
    #[serde(default = "default_retention", skip_serializing_if = "is_default_retention")]
    pub retention_days: u16,
    /// How eligible upstreams are chosen (unset: priority order, then settings order).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_strategy: Option<RoutingStrategy>,
    /// How long a session stays on its upstream (minutes; unset: 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_ttl_minutes: Option<u32>,
    /// Don't cool credentials down after a 429 (unset: cool them; per-upstream can override).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_cooling: bool,
}

fn default_retention() -> u16 {
    400
}

fn is_default_retention(d: &u16) -> bool {
    *d == default_retention()
}

impl Default for GatewaySettings {
    fn default() -> Self {
        GatewaySettings {
            enabled: false,
            port: default_port(),
            listen: Vec::new(),
            upstreams: Vec::new(),
            routes: Vec::new(),
            prices: Vec::new(),
            log_bodies: false,
            affinity: true,
            retention_days: default_retention(),
            routing_strategy: None,
            affinity_ttl_minutes: None,
            disable_cooling: false,
        }
    }
}

impl GatewaySettings {
    /// Trimmed, or why they can't be kept (an `invalid` reply, a 400 from the relay).
    pub fn check(mut self) -> Result<GatewaySettings, String> {
        use gateway_limits as l;
        if self.port < 1024 {
            return Err("the gateway's port is 1024 to 65535".into());
        }
        if self.listen.len() > l::LISTEN {
            return Err(format!("at most {} listen addresses", l::LISTEN));
        }
        for a in &mut self.listen {
            *a = a.trim().to_string();
            let ip: std::net::IpAddr = a.parse().map_err(|_| format!("{a:?} isn't an IP address (the gateway listens on addresses, not names)"))?;
            if ip.is_unspecified() {
                return Err("name each address the gateway listens on; 0.0.0.0 and :: would open it to every network".into());
            }
            if ip.is_multicast() {
                return Err(format!("{a} is a multicast address"));
            }
        }
        if self.upstreams.len() > l::UPSTREAMS {
            return Err(format!("at most {} upstreams", l::UPSTREAMS));
        }
        let mut ids = std::collections::HashSet::new();
        let mut upstreams = Vec::with_capacity(self.upstreams.len());
        for u in std::mem::take(&mut self.upstreams) {
            let u = u.check()?;
            if !ids.insert(u.id.clone()) {
                return Err(format!("two upstreams are called {}", u.id));
            }
            upstreams.push(u);
        }
        self.upstreams = upstreams;
        if self.routes.len() > l::ROUTES {
            return Err(format!("at most {} routes", l::ROUTES));
        }
        let mut models = std::collections::HashSet::new();
        for r in &mut self.routes {
            r.model = r.model.trim().to_string();
            check_pattern(&r.model)?;
            if !models.insert(r.model.clone()) {
                return Err(format!("two routes are for {}", r.model));
            }
            if r.targets.is_empty() || r.targets.len() > l::TARGETS {
                return Err(format!("a route has 1 to {} targets", l::TARGETS));
            }
            for t in &mut r.targets {
                if !ids.contains(&t.upstream) {
                    return Err(format!("the route for {} names {}, which isn't an upstream", r.model, t.upstream));
                }
                t.model = t.model.take().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
                if let Some(m) = &t.model {
                    check_model(m)?;
                }
            }
        }
        if self.prices.len() > l::MODELS {
            return Err(format!("at most {} prices", l::MODELS));
        }
        for p in &mut self.prices {
            p.model = p.model.trim().to_string();
            check_pattern(&p.model)?;
        }
        if self.retention_days == 0 || self.retention_days > 3650 {
            return Err("usage is kept 1 to 3650 days".into());
        }
        if let Some(t) = self.affinity_ttl_minutes
            && !(1..=10_080).contains(&t)
        {
            return Err("session affinity TTL is 1 to 10080 minutes".into());
        }
        Ok(self)
    }

    pub fn upstream(&self, id: &str) -> Option<&UpstreamSpec> {
        self.upstreams.iter().find(|u| u.id == id)
    }
}

impl UpstreamSpec {
    /// Trimmed, or why it can't be kept.
    pub fn check(mut self) -> Result<UpstreamSpec, String> {
        use gateway_limits as l;
        if !valid_id(&self.id) {
            return Err(format!("an upstream id is 1 to {} of a-z, 0-9, - and _", l::ID));
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() || self.name.len() > l::NAME || self.name.chars().any(|c| c.is_control() || c == '<' || c == '>') {
            return Err(format!("an upstream's name is one line of 1 to {} bytes, without < or >", l::NAME));
        }
        let text = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self.base_url = text(self.base_url.take()).map(|u| u.trim_end_matches('/').to_string());
        self.region = text(self.region.take());
        self.project = text(self.project.take());
        // roll secrets' own parser decides, on the value as sent (` roll://…` is an error, never
        // trimmed into a reference).
        let roll = match self.key_ref.as_deref().map(roll_secrets_ref::Reference::parse) {
            Some(Err(e)) => return Err(format!("key_ref: {e}")),
            Some(Ok(r)) => r.is_some(),
            None => false,
        };
        if !roll {
            self.key_ref = text(self.key_ref.take());
        }
        match &self.base_url {
            Some(u) => check_url(u)?,
            None if self.kind.needs_base_url() => return Err(format!("{} needs a base URL", self.kind.label())),
            None => {}
        }
        let plain = |s: &str| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.');
        match self.kind {
            UpstreamKind::Bedrock if !self.region.as_deref().is_some_and(plain) => return Err("Amazon Bedrock needs a region (us-east-1)".into()),
            UpstreamKind::Vertex if !self.region.as_deref().is_some_and(plain) || !self.project.as_deref().is_some_and(plain) => {
                return Err("Google Vertex AI needs a project and a region (us-east5)".into());
            }
            _ => {}
        }
        if self.region.as_deref().is_some_and(|r| !plain(r)) || self.project.as_deref().is_some_and(|p| !plain(p)) {
            return Err("a region or project is letters, digits, -, _ and .".into());
        }
        if self.responses && self.kind != UpstreamKind::OpenaiCompatible {
            return Err("only an OpenAI-compatible upstream says whether it speaks Responses".into());
        }
        match (self.kind, self.provider) {
            (UpstreamKind::Subscription, None) => return Err("a subscription upstream names its provider (claude, codex, …)".into()),
            (UpstreamKind::Subscription, Some(_)) => {
                // Its hosts are the provider's own, and its sign-ins are kept on the host.
                if self.base_url.is_some() || self.key_ref.is_some() || self.allow_private {
                    return Err("a subscription upstream has no base URL, key or private address: its provider's hosts are fixed".into());
                }
            }
            (_, Some(_)) => return Err("only a subscription upstream names a provider".into()),
            (_, None) => {}
        }
        if self.models.len() > l::MODELS {
            return Err(format!("at most {} models per upstream", l::MODELS));
        }
        for m in &mut self.models {
            *m = m.trim().to_string();
            check_pattern(m)?;
        }
        if matches!(self.kind, UpstreamKind::Bedrock) && self.models.is_empty() {
            return Err("name the models Amazon Bedrock serves (anthropic.claude-*)".into());
        }
        if self.headers.len() > l::HEADERS {
            return Err(format!("at most {} headers", l::HEADERS));
        }
        for (k, v) in &mut self.headers {
            *k = k.trim().to_ascii_lowercase();
            let token = !k.is_empty() && k.len() <= 128 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            if !token || v.len() > l::HEADER || v.chars().any(|c| c.is_control()) {
                return Err(format!("{k:?} isn't a header name and value on one line"));
            }
            if matches!(k.as_str(), "authorization" | "x-api-key" | "api-key" | "proxy-authorization" | "cookie" | "host" | "content-length" | "transfer-encoding") {
                return Err(format!("{k} is set by the gateway (put a key in the key field)"));
            }
        }
        if let Some(r) = &self.key_ref
            && (r.len() > 512 || (!roll && (!r.starts_with("op://") || r.chars().any(|c| c.is_control() || c.is_whitespace()))))
        {
            return Err("a key reference is a 1Password one (op://vault/item/field) or roll secrets' (roll://ENV/KEY)".into());
        }
        self.cloak = self.cloak.take().map(CloakSpec::check).transpose()?;
        if let Some(p) = self.priority
            && !(-1000..=1000).contains(&p)
        {
            return Err("a priority is -1000 to 1000".into());
        }
        if let Some(w) = self.weight
            && w > 1_000_000
        {
            return Err("a weight is 0 to 1,000,000".into());
        }
        Ok(self)
    }

    /// Its `key_ref` when that's a roll secrets reference (`roll_secrets::Reference::parse`, from
    /// `roll-secrets-ref`, says so): roll's relay sends its value; the daemon never reads it.
    pub fn roll_ref(&self) -> Option<&str> {
        self.key_ref.as_deref().filter(|r| matches!(roll_secrets_ref::Reference::parse(r), Ok(Some(_))))
    }

    /// Whether it serves `model` by its patterns (an empty list: decided by what it lists).
    pub fn serves(&self, model: &str) -> bool {
        self.models.iter().any(|p| pattern_matches(p, model))
    }
}

/// Exact, or a prefix ending in `*` (`claude-*`; `*` alone matches everything).
pub fn pattern_matches(pattern: &str, model: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => model.starts_with(prefix),
        None => pattern == model,
    }
}

fn check_model(m: &str) -> Result<(), String> {
    if m.is_empty() || m.len() > gateway_limits::MODEL || m.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("{m:?} isn't a model name (1 to {} bytes, no spaces)", gateway_limits::MODEL));
    }
    Ok(())
}

fn check_pattern(p: &str) -> Result<(), String> {
    check_model(p)?;
    if p.trim_end_matches('*').contains('*') {
        return Err(format!("{p:?}: a model pattern has at most one *, at its end"));
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= gateway_limits::ID && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn check_url(url: &str) -> Result<(), String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    let Some(rest) = rest else { return Err("an upstream's base URL starts with http:// or https://".into()) };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    if url.len() > gateway_limits::URL || authority.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) || url.contains('#') || url.contains('?') {
        return Err(format!("an upstream's base URL is http(s)://host[:port][/path], at most {} bytes", gateway_limits::URL));
    }
    if authority.contains('@') {
        return Err("put the key in the key field, not in the URL".into());
    }
    Ok(())
}

/// Where an upstream's key comes from (never any part of it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamKey {
    pub upstream: String,
    pub key: KeyState,
}

/// A client key (`rgk_…`): one per machine that uses the gateway, one per person or computer
/// on its public address, and any made by hand. The gateway keeps only its hash; nothing can show
/// it again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayClient {
    /// `gwc_…`.
    pub id: String,
    pub name: String,
    /// The machine it was issued for (usage is counted by it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineId>,
    pub created_at: Millis,
    /// A key for the gateway's public address (docs/code/gateway.md, "The public address"):
    /// made by a person on the relay, for a person or a computer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
    /// What it may do.
    #[serde(default, skip_serializing_if = "KeyLimits::is_none")]
    pub limits: KeyLimits,
    /// The key's last 4 characters, to tell keys apart (they're part of its checksum).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last4: Option<String>,
    /// Who made it (a roll user id), for usage by person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// The tools it was used from ("Claude Code", "Codex"), read from their user agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

/// What a client key may do. Unset parts don't limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyLimits {
    /// The models it may ask for, as patterns (`claude-*`; a route's name is a model); empty:
    /// every model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// When it stops working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Millis>,
    /// The tokens (input, output and cache) it may use in a UTC day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_tokens: Option<u64>,
    /// `daily_tokens` is its maker's (`created_by`), not its own: every key they made on the
    /// gateway counts against it together, revoked ones too, so a new key never starts a fresh
    /// day. Set on a member's keys ([`GatewayPlan::member_limits`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub per_person: bool,
    /// With `per_person`, whose day `daily_tokens` is when it isn't the key's maker's: a bot's key
    /// for the turns a member asks it (docs/code/bots.md §6.1) counts in that member's day,
    /// together with their own keys, while its usage stays the bot's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

impl KeyLimits {
    pub fn is_none(&self) -> bool {
        self.models.is_empty() && self.expires_at.is_none() && self.daily_tokens.is_none() && !self.per_person && self.person.is_none()
    }

    /// Whose day `daily_tokens` is counted in across keys, made by `maker`: `None` when it's the
    /// key's own.
    pub fn budget_person<'a>(&'a self, maker: Option<&'a str>) -> Option<&'a str> {
        self.per_person.then(|| self.person.as_deref().or(maker)).flatten()
    }

    /// A member's key's limits from the members' limits: a daily budget is the person's.
    pub fn for_member(&self) -> KeyLimits {
        KeyLimits { per_person: self.daily_tokens.is_some(), ..self.clone() }
    }

    pub fn check(mut self) -> Result<KeyLimits, String> {
        if self.models.len() > gateway_limits::KEY_MODELS {
            return Err(format!("a key names at most {} models", gateway_limits::KEY_MODELS));
        }
        for m in &mut self.models {
            *m = m.trim().to_string();
            if m.is_empty() || m.len() > gateway_limits::MODEL || m.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err("a key's model is a name or a pattern ending in *".into());
            }
        }
        self.models.sort();
        self.models.dedup();
        if self.daily_tokens == Some(0) {
            return Err("a daily token budget is at least 1".into());
        }
        if self.person.as_ref().is_some_and(|p| p.is_empty() || p.len() > gateway_limits::USER_ID || p.chars().any(|c| c.is_control() || c.is_whitespace())) {
            return Err("a key's person is a roll user id".into());
        }
        Ok(self)
    }

    /// Whether the key may ask for `model`.
    pub fn allows(&self, model: &str) -> bool {
        self.models.is_empty() || self.models.iter().any(|p| pattern_matches(p, model))
    }
}

/// What a public key is sealed with for the browser that asked for it (it opens it once, shows
/// it, and drops it).
pub const PUBLIC_KEY_CONTEXT: &str = "roll-gateway-public-key";

/// The gateway's public address (docs/code/gateway.md, "The public address"): one per gateway,
/// `https://<slug>.gateway.roll.sh`, the same wherever the gateway runs. Kept by the relay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayPublic {
    /// `<owner>-<4 random lowercase characters>`: readable, not a secret.
    pub slug: String,
    /// It takes requests (off: every request through it is refused, keys kept).
    pub on: bool,
    /// The address, as the relay serves it (filled in on reads).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

/// `PUT …/gateway/public`: turn the public address on or off (the first time makes its slug).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayPublicSet {
    pub on: bool,
}

/// `POST …/gateway/keys`: a key for the public address, sealed to the browser's one-time
/// `seal_key` with [`PUBLIC_KEY_CONTEXT`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayKeyNew {
    pub name: String,
    pub seal_key: String,
    #[serde(default, skip_serializing_if = "KeyLimits::is_none")]
    pub limits: KeyLimits,
}

/// `POST …/gateway/keys`' answer: the key's client, the key sealed to the asker, and the address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayKeyMade {
    pub client: GatewayClient,
    pub sealed: SealedSecret,
    pub url: String,
}

/// `GET /v1/connect` on the public domain: where a key's gateway is (`roll connect`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayConnect {
    pub url: String,
    /// The key's name ("Matthew's laptop").
    pub name: String,
}

/// Someone's place in the owner whose gateway it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayRole {
    /// The owner is this person (a personal gateway).
    Owner,
    /// One of the org's owners or admins: they manage the gateway.
    Admin,
    /// One of the org's members: they use it, and manage only what they connected and made.
    Member,
}

/// `GET …/gateway/me`: one person's page on the owner's gateway ("Your model access",
/// docs/code/gateway.md). What's theirs in full; of everyone else's, only totals and, per
/// account, a provider and a state. Never another person's email, key or usage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayMe {
    /// The owner whose gateway it is.
    pub owner: String,
    /// The person: a roll user id, and their name.
    pub person: String,
    pub name: String,
    pub role: GatewayRole,
    /// They manage the gateway: its settings, and everyone's accounts and keys.
    pub manages: bool,
    /// The computer it runs on, by name.
    pub host: String,
    /// The host's seal key, to seal a sign-in's pasted address to it in the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal_key: Option<String>,
    /// The providers the host signs in to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signins: Vec<SubscriptionProvider>,
    /// The host answered just now: account states and usage are live.
    pub live: bool,
    /// The public address, while it's on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The accounts this person connected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<GatewayAccount>,
    /// Everyone else's accounts, which this person's requests share: nothing that says whose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<SharedAccount>,
    /// This person's keys for the public address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<GatewayClient>,
    /// When each of those keys last sent a request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys_seen: Vec<ClientSeen>,
    /// This week's usage (unset: the host didn't answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<GatewayMeUsage>,
}

/// Another person's account on the gateway, as a person who doesn't manage it sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedAccount {
    pub provider: SubscriptionProvider,
    pub state: AccountState,
}

/// A person's week on the gateway: `[from, to)`, whole UTC days, and the week before it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayMeUsage {
    pub from: Millis,
    pub to: Millis,
    /// Theirs this week.
    pub tokens: u64,
    pub requests: u64,
    /// What it's worth at list prices (micro-dollars): an estimate, not a bill.
    pub cost_micros: u64,
    /// The part of it that went through API keys, not subscriptions.
    pub api_key_cost_micros: u64,
    /// Theirs the week before.
    pub last_week_requests: u64,
    /// Everyone's this week (a total: nobody's own).
    pub everyone_tokens: u64,
    /// The models they used this week, most first (at most [`gateway_limits::ME_ROWS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<UsageShare>,
    /// Each of their accounts' tokens this week (everyone's requests through it), and every
    /// account's together: how much of the week each one carried.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<UsageShare>,
    pub accounts_tokens: u64,
}

/// Tokens by a model or an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageShare {
    pub key: String,
    pub tokens: u64,
}

/// `POST …/gateway/signins`: start signing an account of `provider` in on the gateway's host, as
/// the person asking (it's theirs to pause and remove).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySigninNew {
    pub provider: SubscriptionProvider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<SigninFlow>,
}

/// `POST …/gateway/signins/{id}/finish`: the address the browser landed on (or the code its page
/// showed), sealed in the browser to the host with [`signin_context`]`(id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySigninPaste {
    pub sealed: SealedSecret,
}

/// `PATCH …/gateway/accounts/{account}`: pause an account or resume it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayAccountSet {
    pub paused: bool,
}

/// Whether the gateway is serving.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GatewayRun {
    /// Off (`enabled: false`), or never set up.
    #[default]
    Stopped,
    /// Listening on `addresses` (`ip:port`), since `since`.
    Running { addresses: Vec<String>, since: Millis },
    /// It couldn't start, or stopped on its own; the daemon tries again (with backoff) and says
    /// why here. Addresses it did bind are still served.
    Failed {
        error: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        addresses: Vec<String>,
    },
}

/// The gateway as its daemon reports it, in `MachineConfig::gateway` (unset: never set up here).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayInfo {
    pub settings: GatewaySettings,
    /// One per upstream.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<UpstreamKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clients: Vec<GatewayClient>,
    #[serde(default)]
    pub run: GatewayRun,
    /// The providers this host can sign into (unset: an older host, API keys only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signins: Vec<SubscriptionProvider>,
    /// The subscription accounts signed in here (never a token).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<GatewayAccount>,
}

/// An upstream's circuit (closed: in use).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    Closed,
    /// Skipped until `open_until` after failing; then one request tries it (half open).
    Open,
    HalfOpen,
}

/// An upstream's health, as `gateway.status` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamHealth {
    pub upstream: String,
    pub circuit: CircuitState,
    /// Failures in a row.
    #[serde(default)]
    pub failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_until: Option<Millis>,
    /// The provider asked to wait (a 429's `retry-after`): nothing is sent to it before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooling_until: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<Millis>,
    /// Requests in the last hour, and the median time to the first byte among them.
    #[serde(default)]
    pub requests_hour: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ms: Option<u32>,
}

/// `gateway.status`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayStatus {
    pub run: GatewayRun,
    pub upstreams: Vec<UpstreamHealth>,
    /// When each client last sent a request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clients_seen: Vec<ClientSeen>,
    /// The models the gateway offers (`GET /v1/models`): routes' models and what the upstreams
    /// list, at most 500.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Every subscription account and its health.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<GatewayAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSeen {
    pub client: String,
    pub at: Millis,
}

/// What `gateway.test` found for one upstream: its key opened, it answered its model list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamCheck {
    pub upstream: String,
    pub ok: bool,
    #[serde(default)]
    pub ms: u32,
    /// How many models it listed (kinds that can't list: its patterns).
    #[serde(default)]
    pub models: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What usage is grouped by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageBy {
    #[default]
    Model,
    Machine,
    Project,
    Thread,
    Upstream,
    /// The client key (`gwc_…`): a machine's, or a public key's.
    Client,
    /// The subscription account that answered (`gwa_…`; empty for an API key's upstream).
    Account,
}

/// The bucket usage is summed over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageBucket {
    Hour,
    #[default]
    Day,
}

/// One bucket of one group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRow {
    /// The bucket's start (UTC).
    pub at: Millis,
    /// The group's key (a model, a machine id, a project id, a thread id, an upstream id); empty
    /// when the request didn't say (a client that isn't roll's).
    pub key: String,
    pub requests: u64,
    #[serde(default)]
    pub errors: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Micro-dollars, from list prices (or the owner's): an estimate, not a bill.
    pub cost_micros: u64,
}

/// `gateway.usage`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageReport {
    pub by: UsageBy,
    pub bucket: UsageBucket,
    pub from: Millis,
    pub to: Millis,
    pub rows: Vec<UsageRow>,
    /// More rows matched than [`gateway_limits::USAGE_ROWS`]; the newest were kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// One upstream tried for a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub upstream: String,
    pub model: String,
    /// The upstream's HTTP status (0: no answer).
    pub status: u16,
    pub ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A subscription upstream's account (`gwa_…`) it went to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// A request in the log (the last 7 days; bodies only when `log_bodies` is on).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Increasing; `gateway.log {after}` pages by it.
    pub seq: u64,
    pub at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    pub format: WireFormat,
    /// What the client asked for.
    pub model: String,
    pub stream: bool,
    /// What the client got (the last attempt's status, or the gateway's own error).
    pub status: u16,
    pub ms: u32,
    /// Time to the first byte sent to the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_byte_ms: Option<u32>,
    /// Every upstream tried, in order: more than one is a failover.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub cost_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its bodies were kept (`gateway.log.body`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_body: bool,
}

/// A logged request's bodies (each at most 64 KiB, `truncated` when cut).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogBody {
    pub seq: u64,
    pub request: String,
    pub response: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// `gateway.client.issue`'s answer: the client, and its key sealed to the machine that asked
/// for it (the box opens as that machine's `roll-gateway` endpoint key, nowhere else).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedClient {
    pub client: GatewayClient,
    pub sealed: SealedSecret,
    /// The key's SHA-256 (hex): the relay keeps it to refuse unknown keys at the public address
    /// and to revoke a key found leaked. It opens nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hash: Option<String>,
}

/// `bot.start`'s model gateway (docs/code/bots.md §6.1, `gateway`): the turn's provider goes
/// through the owner's gateway as an endpoint of the `gateway` kind for this turn only, with the
/// bot's own client key on this home (`client`, sealed to it like a member's endpoint key,
/// `roll-endpoint:roll-gateway`). The relay sends `sealed` once, when it issues the key; the home
/// keeps it, and later turns name `client` alone. `Debug` never prints the box.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGateway {
    pub base_url: String,
    /// The bot's client on the gateway (`gwc_…`).
    pub client: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<SealedSecret>,
}

impl std::fmt::Debug for BotGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotGateway").field("base_url", &self.base_url).field("client", &self.client).finish_non_exhaustive()
    }
}

/// A way the owner's machines reach the gateway: a URL the host listens on (`http://<a listen
/// address or a name for it>:<port>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayUrl {
    /// "Tailscale", "Office LAN", "Docker sandboxes", "This computer".
    pub label: String,
    pub url: String,
}

/// A machine that uses the gateway.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayMember {
    pub machine: MachineId,
    /// The URL its providers use: one of the plan's, or (with `relay`) its forwarded port's.
    pub url: String,
    /// It reaches the gateway through a port roll's relay forwards to the host's loopback listener
    /// (docs/code/gateway.md, "Reachability"): a sandbox roll hosts, or any machine of a gateway
    /// that runs on a sandbox.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
    /// The providers that use it (empty: every provider that can).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderId>,
    /// Its client key (`gwc_…`) on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub joined_at: Millis,
    /// Why joining last failed (the machine was offline, the host didn't answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The owner's gateway, kept on the relay (`/v1/code/agents/{owner}/gateway`): no keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayPlan {
    /// The machine that runs it.
    pub host: MachineId,
    /// How members reach it, the first being the default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<GatewayUrl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<GatewayMember>,
    /// New sandboxes join as their daemon first says hello.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_sandboxes: bool,
    /// When the gateway doesn't answer, a member's providers start on their own login or keys
    /// instead of failing (`EndpointSpec::fallback`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
    /// The owner read the notice (every AI request from the members goes out from the host).
    #[serde(default)]
    pub acknowledged_at: Millis,
    /// Its public address, once it was turned on (the relay's: a `PUT` keeps what's there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<GatewayPublic>,
    /// What every key of someone who doesn't manage the gateway may do (docs/code/gateway.md,
    /// "Members' limits"): set by whoever manages it, applied to each member's keys, new and old,
    /// with a daily budget counted per person. Unset: their keys have no limits of their own. A
    /// `PUT` without it keeps what's there.
    #[serde(default, skip_serializing_if = "KeyLimits::is_none")]
    pub member_limits: KeyLimits,
    #[serde(default)]
    pub updated_at: Millis,
}

impl GatewayPlan {
    pub fn check(mut self) -> Result<GatewayPlan, String> {
        if self.urls.len() > gateway_limits::LISTEN + 2 {
            return Err("too many gateway URLs".into());
        }
        for u in &mut self.urls {
            u.label = u.label.trim().to_string();
            u.url = u.url.trim().trim_end_matches('/').to_string();
            if u.label.is_empty() || u.label.len() > gateway_limits::NAME || u.label.chars().any(char::is_control) {
                return Err("a gateway URL's label is one line of 1 to 64 bytes".into());
            }
            check_url(&u.url)?;
        }
        if self.members.len() > gateway_limits::CLIENTS {
            return Err(format!("at most {} machines use one gateway", gateway_limits::CLIENTS));
        }
        // Whose a daily budget is, is each member key's own (`KeyLimits::for_member`).
        self.member_limits = KeyLimits { per_person: false, person: None, ..self.member_limits }.check()?;
        Ok(self)
    }

    pub fn member(&self, machine: &MachineId) -> Option<&GatewayMember> {
        self.members.iter().find(|m| &m.machine == machine)
    }
}

/// `POST …/gateway/members`: join a machine (the relay asks the host for its key, sealed to the
/// machine, and sets it there).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayJoin {
    pub machine: MachineId,
    /// Unset: the plan's first URL, or through roll's relay when the machine can't reach any
    /// (a sandbox roll hosts, a gateway on a sandbox, a plan with no URLs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderId>,
}

/// Something a move couldn't carry, and why (docs/code/gateway.md, "Moving it"): a signed-out
/// account, a 1Password key the new machine can't read. Names and reasons only, never a key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveLeft {
    /// "Claude (ada@example.com)", "Amazon Bedrock's key".
    pub what: String,
    pub why: String,
}

/// `gateway.import`'s answer: how many accounts and upstream keys the new machine took, and what
/// it couldn't (the old machine's `left` too).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayImported {
    pub accounts: u32,
    pub keys: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<MoveLeft>,
}

/// `POST …/gateway/move`: run the gateway on another of the owner's machines, or hand a person's
/// to an organization they run (`org`, its name), on one of its machines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayMove {
    pub to: MachineId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
}

/// The move's answer: the plan on its new machine, what couldn't move, and whether the old
/// machine forgot its copy (`false`: it was away, and forgets it as it next connects).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayMoved {
    pub plan: GatewayPlan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<MoveLeft>,
    pub wiped: bool,
}

/// The gateway commands' key changes for upstreams reuse the endpoints' [`KeyChange`].
pub type UpstreamKeyChange = KeyChange;

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream(kind: UpstreamKind) -> UpstreamSpec {
        UpstreamSpec {
            id: "anthropic".into(),
            name: " Anthropic ".into(),
            kind,
            base_url: None,
            region: None,
            project: None,
            models: vec![],
            responses: false,
            headers: vec![],
            allow_private: false,
            key_ref: None,
            disabled: false,
            provider: None,
            cloak: None,
            priority: None,
            weight: None,
            disable_cooling: None,
        }
    }

    #[test]
    fn routing_settings_are_checked() {
        let mut u = upstream(UpstreamKind::Anthropic);
        u.priority = Some(-1000);
        u.weight = Some(1_000_000);
        u.disable_cooling = Some(true);
        assert!(u.clone().check().is_ok());
        assert!(UpstreamSpec { priority: Some(1001), ..upstream(UpstreamKind::Anthropic) }.check().unwrap_err().contains("priority"));
        assert!(UpstreamSpec { weight: Some(1_000_001), ..upstream(UpstreamKind::Anthropic) }.check().unwrap_err().contains("weight"));
        let s = GatewaySettings { routing_strategy: Some(RoutingStrategy::WeightedRoundRobin), affinity_ttl_minutes: Some(60), disable_cooling: true, ..Default::default() }.check().unwrap();
        assert_eq!(s.routing_strategy, Some(RoutingStrategy::WeightedRoundRobin));
        assert!(GatewaySettings { affinity_ttl_minutes: Some(0), ..Default::default() }.check().unwrap_err().contains("affinity"));
        assert!(GatewaySettings { affinity_ttl_minutes: Some(10_081), ..Default::default() }.check().unwrap_err().contains("affinity"));
        assert_eq!(serde_json::to_value(RoutingStrategy::WeightedRoundRobin).unwrap(), "weighted_round_robin");
    }

    #[test]
    fn cloak_settings_are_checked_and_keep_their_defaults() {
        let mut u = upstream(UpstreamKind::Anthropic);
        assert!(u.clone().check().unwrap().cloak.is_none(), "unset stays omitted");
        u.cloak = Some(CloakSpec {
            mode: CloakMode::Always,
            strict_mode: true,
            entrypoint: Some(" sdk-cli ".into()),
            system_prompt_prefix: Some(" extra ".into()),
            caller_system_as_reminder: true,
            cache_ttl: Some("1h".into()),
            fingerprint_profile: Some("claude-code-cli".into()),
            sensitive_words: vec![" secret ".into()],
            sensitive_words_replace: vec![("from".into(), "to".into())],
            sensitive_patterns_replace: vec![CloakPatternReplace { pattern: "x+".into(), replacement: "y".into() }],
            user_agent: Some(" claude-cli/2.1.354 (external, cli) ".into()),
            originator: Some(" codex-tui ".into()),
            timezone: Some(" Asia/Singapore ".into()),
            inject_diagnostics: Some(false),
        });
        let checked = u.check().unwrap();
        let c = checked.cloak.as_ref().unwrap();
        assert_eq!((c.entrypoint.as_deref(), c.cache_ttl.as_deref(), c.user_agent.as_deref()), (Some("sdk-cli"), Some("1h"), Some("claude-cli/2.1.354 (external, cli)")));
        let v = serde_json::to_value(&checked).unwrap();
        assert_eq!((v["cloak"]["mode"].as_str(), v["cloak"]["entrypoint"].as_str()), (Some("always"), Some("sdk-cli")));
        assert_eq!(serde_json::from_value::<UpstreamSpec>(v).unwrap(), checked);
        for (field, bad) in [
            ("entrypoint", CloakSpec { entrypoint: Some("wat".into()), ..Default::default() }),
            ("cache_ttl", CloakSpec { cache_ttl: Some("2h".into()), ..Default::default() }),
            ("fingerprint_profile", CloakSpec { fingerprint_profile: Some("other".into()), ..Default::default() }),
            ("pattern", CloakSpec { sensitive_patterns_replace: vec![CloakPatternReplace { pattern: "".into(), replacement: String::new() }], ..Default::default() }),
        ] {
            let bad = UpstreamSpec { cloak: Some(bad), ..upstream(UpstreamKind::Anthropic) }.check().unwrap_err();
            assert!(!bad.is_empty(), "{field}: {bad}");
        }
    }

    #[test]
    fn subscription_upstreams_name_a_provider_and_nothing_else() {
        let sub = UpstreamSpec { kind: UpstreamKind::Subscription, ..upstream(UpstreamKind::Subscription) };
        assert!(sub.clone().check().unwrap_err().contains("provider"));
        let claude = UpstreamSpec { provider: Some(SubscriptionProvider::Claude), ..sub.clone() };
        assert!(claude.clone().check().is_ok());
        assert!(UpstreamSpec { base_url: Some("https://x.example".into()), ..claude.clone() }.check().unwrap_err().contains("fixed"));
        assert!(UpstreamSpec { provider: Some(SubscriptionProvider::Codex), ..upstream(UpstreamKind::Anthropic) }.check().unwrap_err().contains("only a subscription"));
        for p in SubscriptionProvider::ALL {
            assert_eq!(SubscriptionProvider::parse(p.id()), Some(p));
            assert_eq!(serde_json::to_value(p).unwrap(), serde_json::Value::from(p.id()));
        }
    }

    #[test]
    fn upstreams_are_trimmed_and_checked() {
        let u = upstream(UpstreamKind::Anthropic).check().unwrap();
        assert_eq!(u.name, "Anthropic");
        let bad = |kind: UpstreamKind, f: fn(&mut UpstreamSpec)| {
            let mut u = upstream(kind);
            f(&mut u);
            u.check().unwrap_err()
        };
        assert!(bad(UpstreamKind::OpenaiCompatible, |_| {}).contains("base URL"));
        assert!(bad(UpstreamKind::Bedrock, |_| {}).contains("region"));
        assert!(bad(UpstreamKind::Bedrock, |u| u.region = Some("us-east-1".into())).contains("models"));
        assert!(bad(UpstreamKind::Vertex, |u| u.region = Some("us-east5".into())).contains("project"));
        assert!(bad(UpstreamKind::Anthropic, |u| u.base_url = Some("https://k:sk@x".into())).contains("key field"));
        assert!(bad(UpstreamKind::Anthropic, |u| u.headers = vec![("Authorization".into(), "Bearer x".into())]).contains("set by the gateway"));
        assert!(bad(UpstreamKind::Anthropic, |u| u.models = vec!["a*b".into()]).contains("one *"));
        assert!(bad(UpstreamKind::Anthropic, |u| u.responses = true).contains("Responses"));
        let ok = UpstreamSpec { region: Some("us-east-1".into()), models: vec!["anthropic.claude-*".into()], ..upstream(UpstreamKind::Bedrock) };
        assert!(ok.check().is_ok());
        // A key reference: 1Password's, or exactly a roll secrets one (never trimmed into one).
        assert!(bad(UpstreamKind::Anthropic, |u| u.key_ref = Some("vault/item".into())).contains("op://"));
        assert!(bad(UpstreamKind::Anthropic, |u| u.key_ref = Some(" roll://production/ANTHROPIC_KEY".into())).contains("roll://"));
        let roll = UpstreamSpec { key_ref: Some("roll://production/ANTHROPIC_KEY".into()), ..upstream(UpstreamKind::Anthropic) }.check().unwrap();
        assert_eq!(roll.roll_ref(), Some("roll://production/ANTHROPIC_KEY"));
        let op = UpstreamSpec { key_ref: Some(" op://vault/item/key ".into()), ..upstream(UpstreamKind::Anthropic) }.check().unwrap();
        assert_eq!((op.key_ref.as_deref(), op.roll_ref()), (Some("op://vault/item/key"), None));
    }

    #[test]
    fn settings_name_every_address_and_route_to_known_upstreams() {
        let s = GatewaySettings { upstreams: vec![upstream(UpstreamKind::Anthropic)], ..Default::default() };
        assert!(s.clone().check().is_ok());
        assert!(GatewaySettings { listen: vec!["0.0.0.0".into()], ..s.clone() }.check().unwrap_err().contains("every network"));
        assert!(GatewaySettings { listen: vec!["gw.local".into()], ..s.clone() }.check().unwrap_err().contains("IP"));
        assert!(GatewaySettings { listen: vec![format!(" {} ", std::net::Ipv4Addr::new(100, 64, 0, 10))], ..s.clone() }.check().is_ok());
        let route = |up: &str| RouteSpec { model: "fast".into(), targets: vec![RouteTarget { upstream: up.into(), model: Some("claude-haiku-4-5".into()) }] };
        assert!(GatewaySettings { routes: vec![route("anthropic")], ..s.clone() }.check().is_ok());
        assert!(GatewaySettings { routes: vec![route("nope")], ..s.clone() }.check().unwrap_err().contains("isn't an upstream"));
        assert!(GatewaySettings { upstreams: vec![upstream(UpstreamKind::Anthropic), upstream(UpstreamKind::Anthropic)], ..s }.check().unwrap_err().contains("two upstreams"));
    }

    #[test]
    fn patterns_are_exact_or_a_prefix() {
        assert!(pattern_matches("claude-*", "claude-opus-4-5"));
        assert!(pattern_matches("*", "anything"));
        assert!(pattern_matches("gpt-5", "gpt-5"));
        assert!(!pattern_matches("gpt-5", "gpt-5.5"));
    }
}
