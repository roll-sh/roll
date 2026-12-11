//! Every value with which the gateway presents itself as another client, all in this file.
//!
//! Only two providers get this treatment, at the owner's request (docs/code/gateway.md,
//! "Subscriptions"; AGENTS.md, "The gateway"): Antigravity and Devin work only as their own
//! clients, the Antigravity IDE and `devin-cli`. Every other provider goes out as
//! `roll-gateway/<version>`. Nothing outside this file may present roll as another client, and
//! nothing here may be used for any other provider.
//!
//! The values come from CLIProxyAPI v8.1.20 (MIT), which names its sources, and age as those
//! clients release: when a provider starts refusing requests, the version below is the first thing
//! to update.
//!
//! What is not copied, even for these two:
//! - CLIProxyAPI's rewriting of a client's own prompts for Devin: the system prompt's Claude Code
//!   and Codex lines, and obfuscated tool descriptions (`helps/devin_wire.go`
//!   `SanitizeDevinSystemPrompt`, `translator/common/devin_tools.go`).
//! - Its replay of the Antigravity IDE's session state (cascade and trajectory bookkeeping across
//!   turns, `helps/antigravity_agent_envelope.go`) beyond the envelope's fields below.
//! - Its Antigravity version updater, which polls Google's manifest.

/// The Antigravity IDE (`internal/auth/antigravity/constants.go`, `internal/misc/antigravity_version.go`,
/// `internal/runtime/executor/antigravity_executor_request.go`).
pub mod antigravity {
    /// The IDE's installed-app OAuth client (`constants.go:8-9`; an installed app's secret isn't
    /// one).
    pub const CLIENT_ID: &str = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
    pub const CLIENT_SECRET: &str = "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";
    /// Where the IDE's sign-in sends the browser (`CallbackPort`, `/oauth-callback`).
    pub const REDIRECT: &str = "http://localhost:51121/oauth-callback";
    /// The scopes the IDE asks for (`Scopes`).
    pub const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/aicode https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs";
    /// The IDE release and its build changelist (`antigravityFallbackVersion` and its
    /// `antigravityHubChangelists` entry), and the platform it reports (`antigravityHubPlatform`).
    pub const VERSION: &str = "2.37.0";
    pub const CHANGELIST: &str = "1033035865";
    pub const PLATFORM: &str = "os_type=darwin; arch=arm64";
    /// `metadata.ideType` on `loadCodeAssist` and `onboardUser`.
    pub const IDE_TYPE: &str = "ANTIGRAVITY";
    /// The body's `userAgent` field on every generation (`antigravity_executor_request.go:2030`).
    pub const BODY_USER_AGENT: &str = "antigravity";
    /// The body's `requestType` for a turn of the IDE's agent.
    pub const REQUEST_TYPE: &str = "agent";

    /// The IDE's user agent on every call (`AntigravityUserAgentForPlatform`).
    pub fn user_agent() -> String {
        format!("antigravity/hub/{VERSION} (aidev_client; {PLATFORM}; cl={CHANGELIST})")
    }
}

/// `devin-cli` (`internal/runtime/executor/helps/devin_wire.go`,
/// `internal/runtime/executor/devin_executor.go`, `internal/auth/devin/devin_auth.go`).
pub mod devin {
    use rand::RngCore;

    /// `ClientMetadata`'s client name and version (`devin_wire.go:43-45`), sent twice each
    /// (fields 1 and 12, 2 and 7) as `devin-cli` does.
    pub const CLIENT_NAME: &str = "chisel";
    pub const CLIENT_VERSION: &str = "3000.10.21";
    /// `ClientMetadata`'s locale.
    pub const LOCALE: &str = "en";
    /// The operating system it reports (`runtime.GOOS` in CLIProxyAPI: the host's own).
    pub const OS: &str = std::env::consts::OS;
    /// The device fingerprint's length in hex characters (`devin_wire.go:46-47`).
    pub const FINGERPRINT_HEX: usize = 732;

    /// A device fingerprint shaped like `devin-cli`'s: random for every request, as the native
    /// client's is (`GenerateDevinDeviceFingerprint` with no seed, `devin_wire.go:132-151`).
    pub fn fingerprint() -> String {
        let mut b = [0u8; FINGERPRINT_HEX / 2];
        rand::thread_rng().fill_bytes(&mut b);
        hex::encode(b)
    }

    /// The `Sentry-Trace` header `devin-cli` puts on a chat stream (`GenerateDevinSentryTrace`,
    /// `devin_executor.go:110-113`): a random trace and span, sampled.
    pub fn sentry_trace() -> String {
        let mut b = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut b);
        format!("{}-{}-1", hex::encode(&b[..16]), hex::encode(&b[16..]))
    }

    /// `devin-cli` sends no `User-Agent` at all (`devin_executor.go:115-117`): the request
    /// carries none.
    pub const SENDS_USER_AGENT: bool = false;

    /// The fixed values of `devin-cli`'s `GetChatMessageRequest` (`BuildDevinGetChatMessageRequest`):
    /// field 7, the completion config's fields 1, 3, 7 and 8 (with its defaults for fields 2 and
    /// 5), the thread metadata's field 3 and the field 4 it adds at a user turn, and field 20.
    pub const REQUEST_FIELD_7: u64 = 5;
    pub const CONFIG_FIELD_1: u64 = 1;
    pub const CONFIG_FIELD_3: u64 = 400;
    pub const CONFIG_FIELD_7: u64 = 40;
    pub const CONFIG_FIELD_8: f32 = 0.95;
    pub const DEFAULT_MAX_TOKENS: u64 = 128_000;
    pub const DEFAULT_TEMPERATURE: f64 = 1.0;
    pub const THREAD_FIELD_3: u64 = 4;
    pub const THREAD_FIELD_4_AT_USER_TURN: u64 = 14;
    pub const REQUEST_FIELD_20: u64 = 1;
}
