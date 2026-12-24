//! Request cloaking (CLIProxyAPI's "cloaking"): how a request from a client that isn't the
//! provider's own is presented so a subscription accepts it, and what may be rewritten in it.
//!
//! The defaults and constants are ported from CLIProxyAPI v8.1.20 (MIT):
//! - Claude OAuth: the Claude Code CLI fingerprint (`helps/claude_device_profile.go`,
//!   `internal/runtime/executor/claude_executor_request.go`, `claude_executor_cloaking.go`):
//!   the CLI's identity and billing blocks in `system`, a fake `metadata.user_id`, the CLI's
//!   headers and betas, and caller system prompts moved out of the top-level `system` slot.
//! - Claude API keys: caller-owned unless `cloak.mode` is set or `fingerprint-profile` is
//!   `claude-code-cli`.
//! - Codex OAuth: the Codex CLI's `User-Agent` and `Originator` (`codex_executor_request.go`).
//! - Antigravity and Devin keep their own client presentation in `subscription::disguise`.
//!
//! Per-upstream overrides are in agent-proto's [`CloakSpec`] (`mode`, `strict_mode`,
//! `entrypoint`, `system_prompt_prefix`, `caller_system_as_reminder`, `cache_ttl`,
//! `fingerprint_profile`, sensitive word replacements and the device header defaults).

use crate::upstream::Forward;
use agent_proto::{CloakMode, CloakSpec, SubscriptionProvider, UpstreamKind, UpstreamSpec};
use axum::http::HeaderMap;
use chrono::{Local, Utc};
use regex::Regex;
use roll_crypto::sha2::{Digest, Sha256};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

const CLAUDE_CLI_UA: &str = "claude-cli/2.1.354 (external, cli)";
const CLAUDE_CLI_IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const CLAUDE_SDK_CLI_IDENTITY: &str = "You are a Claude agent, built on Anthropic's Claude Agent SDK.";
const CLAUDE_OAUTH_BETA: &str = "oauth-2025-04-20";
const CLAUDE_CODE_BETA: &str = "claude-code-20250219";
const CLAUDE_CLI_BUILD_VERSION: &str = "2.1.354";
const CLAUDE_FINGERPRINT_SALT: &str = "59cf53e54c78";
const CODEX_UA: &str = "codex-tui/0.154.0 (Mac OS 26.5.2; arm64) iTerm.app/3.6.11 (codex-tui; 0.154.0)";
const CODEX_ORIGINATOR: &str = "codex-tui";
const CLAUDE_DATE_PREFIX: &str = "<system-reminder>\nAs you answer the user's questions, you can use the following context:\n# currentDate\nToday's date is ";

/// Whether the client's own headers identify Claude Code (the same signals the gateway used to
/// recognize it, plus the session header).
pub fn is_claude_code(headers: &HeaderMap) -> bool {
    let ua = headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    if ua.contains("claude-cli") || ua.contains("claude-code") {
        return true;
    }
    let x_app = headers.get("x-app").and_then(|v| v.to_str().ok()).map(str::trim);
    if x_app.is_some_and(|v| v.eq_ignore_ascii_case("cli") || v.eq_ignore_ascii_case("claude-code") || v.eq_ignore_ascii_case("claude-cli")) {
        return true;
    }
    headers.contains_key("x-claude-code-session-id")
}

/// Whether the client's own headers identify a Codex client (CLIProxyAPI's
/// `IsCodexClientUserAgent` and `isCodexResponsesClientRequest`).
pub fn is_codex_client(headers: &HeaderMap) -> bool {
    let ua = headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    if ["codex-desktop", "codex desktop", "codex-rs", "codex_cli_rs", "codex-tui", "codex_exec", "codex-acp", "codex_acp"].iter().any(|n| ua.contains(n)) {
        return true;
    }
    let originator = headers.get("originator").and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or_default().to_ascii_lowercase();
    let origin = |base: &str| originator == base || originator.starts_with(&format!("{base}/"));
    if origin("codex desktop") || origin("codex-tui") || origin("codex_cli_rs") {
        return true;
    }
    headers.contains_key("x-codex-window-id") || headers.contains_key("x-codex-turn-metadata")
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: String) {
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    headers.push((name.to_string(), value));
}

fn drop_header(headers: &mut Vec<(String, String)>, name: &str) {
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn uuid() -> String {
    crate::subscription::oauth::random_uuid()
}

fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

fn default_cloak_mode(spec: &UpstreamSpec) -> CloakMode {
    if spec.kind == UpstreamKind::Subscription && matches!(spec.provider, Some(SubscriptionProvider::Claude | SubscriptionProvider::Codex)) {
        CloakMode::Auto
    } else {
        CloakMode::Never
    }
}

fn base_ua_for_entrypoint(user_agent: &str, entrypoint: &str) -> String {
    if entrypoint == "cli" || !user_agent.contains("(external,") {
        return user_agent.to_string();
    }
    let Some(start) = user_agent.find("(external,") else { return user_agent.to_string() };
    let Some(rel_end) = user_agent[start..].find(')') else { return user_agent.to_string() };
    let end = start + rel_end;
    format!("{}(external, {}){}", &user_agent[..start], entrypoint, &user_agent[end + 1..])
}

fn is_identity_or_billing(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("x-anthropic-billing-header:") || t == CLAUDE_CLI_IDENTITY || t == CLAUDE_SDK_CLI_IDENTITY || t.starts_with("You are Claude Code, Anthropic's official CLI for Claude")
}

fn caller_system_blocks(system: Option<&Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut push = |text: &str, cc: Option<Value>| {
        if text.trim().is_empty() || is_identity_or_billing(text) {
            return;
        }
        let mut block = Map::new();
        block.insert("type".into(), Value::from("text"));
        block.insert("text".into(), Value::from(text));
        if let Some(cc) = cc {
            block.insert("cache_control".into(), cc);
        }
        out.push(Value::Object(block));
    };
    match system {
        Some(Value::String(s)) => push(s, None),
        Some(Value::Array(a)) => {
            for it in a {
                if it.get("type").and_then(Value::as_str) == Some("text") {
                    push(it.get("text").and_then(Value::as_str).unwrap_or_default(), it.get("cache_control").cloned());
                }
            }
        }
        _ => {}
    }
    out
}

fn text_block(text: &str, cache: bool) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), Value::from("text"));
    m.insert("text".into(), Value::from(text));
    if cache {
        m.insert("cache_control".into(), json!({ "type": "ephemeral" }));
    }
    Value::Object(m)
}

fn prefix_blocks(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else { return Vec::new() };
    if raw.starts_with('[')
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw)
    {
        let mut out = Vec::new();
        for it in items {
            match it {
                Value::String(s) => out.push(s),
                Value::Object(o) => {
                    if let Some(s) = o.get("text").and_then(Value::as_str) {
                        out.push(s.to_string());
                    }
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    vec![raw.to_string()]
}

fn fingerprint(message: &str, version: &str) -> String {
    let units: Vec<u16> = message.encode_utf16().collect();
    let mut sampled = ['0' as u16; 3];
    for (i, idx) in [4usize, 7, 20].into_iter().enumerate() {
        if idx < units.len() {
            sampled[i] = units[idx];
        }
    }
    let s = String::from_utf16_lossy(&sampled);
    let mut h = Sha256::new();
    h.update(CLAUDE_FINGERPRINT_SALT.as_bytes());
    h.update(s.as_bytes());
    h.update(version.as_bytes());
    let d = h.finalize();
    hex::encode(&d[..])[..3].to_string()
}

fn first_user_message_index(messages: &[Value]) -> Option<usize> {
    messages.iter().position(|m| m.get("role").and_then(Value::as_str) == Some("user"))
}

fn first_user_text(messages: &[Value]) -> String {
    let Some(i) = first_user_message_index(messages) else { return String::new() };
    match messages[i].get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|p| {
                let t = p.get("text").and_then(Value::as_str)?;
                (!t.starts_with("<system-reminder>")).then(|| t.to_string())
            })
            .next()
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn local_date(tz: Option<&str>) -> String {
    if let Some(tz) = tz.and_then(|t| t.parse::<chrono_tz::Tz>().ok()) {
        return Utc::now().with_timezone(&tz).format("%Y-%m-%d").to_string();
    }
    Local::now().format("%Y-%m-%d").to_string()
}

fn date_reminder(date: &str) -> String {
    format!(
        "{CLAUDE_DATE_PREFIX}{date}.\n\n      IMPORTANT: this context may or may not be relevant to your tasks. You should not respond to this context unless it is highly relevant to your task.\n</system-reminder>\n\n"
    )
}

fn prepend_to_first_user(o: &mut Map<String, Value>, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    let Some(messages) = o.get_mut("messages").and_then(Value::as_array_mut) else { return };
    let Some(i) = first_user_message_index(messages) else { return };
    let content = messages[i].get("content").cloned().unwrap_or(Value::Null);
    let mut out = blocks;
    match content {
        Value::String(s) => {
            if !s.is_empty() {
                out.push(text_block(&s, false));
            }
        }
        Value::Array(a) => out.extend(a),
        Value::Null => {}
        other => out.push(other),
    }
    messages[i]["content"] = Value::Array(out);
}

fn caller_reminder(block: &Value) -> Value {
    let text = block.get("text").and_then(Value::as_str).unwrap_or_default();
    text_block(&format!("<system-reminder>\n{text}\n</system-reminder>\n\n"), false)
}

fn inject_date(o: &mut Map<String, Value>, date: &str) {
    let Some(messages) = o.get("messages").and_then(Value::as_array) else { return };
    let Some(i) = first_user_message_index(messages) else { return };
    let already = match &messages[i]["content"] {
        Value::String(s) => s.starts_with(CLAUDE_DATE_PREFIX),
        Value::Array(a) => a.iter().any(|p| p.get("text").and_then(Value::as_str).is_some_and(|t| t.starts_with(CLAUDE_DATE_PREFIX))),
        _ => false,
    };
    if !already {
        prepend_to_first_user(o, vec![text_block(&date_reminder(date), false)]);
    }
}

fn insert_mid_system(o: &mut Map<String, Value>, blocks: &[Value]) {
    if blocks.is_empty() {
        return;
    }
    let Some(messages) = o.get_mut("messages").and_then(Value::as_array_mut) else { return };
    let Some(i) = first_user_message_index(messages) else {
        // No user message to anchor after: keep them in the top-level system slot.
        return;
    };
    messages.insert(i + 1, json!({ "role": "system", "content": blocks }));
}

fn is_valid_user_id(s: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(s) else { return false };
    let Some(o) = v.as_object() else { return false };
    let device = o.get("device_id").and_then(Value::as_str).unwrap_or_default();
    let session = o.get("session_id").and_then(Value::as_str).unwrap_or_default();
    device.len() == 64 && device.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) && !session.is_empty()
}

fn inject_user_id(o: &mut Map<String, Value>, session: &str) {
    let existing_valid = o
        .get("metadata")
        .and_then(|m| m.get("user_id"))
        .and_then(Value::as_str)
        .is_some_and(is_valid_user_id);
    if existing_valid {
        return;
    }
    let fake = json!({
        "device_id": random_hex(32),
        "account_uuid": uuid(),
        "session_id": session,
    })
    .to_string();
    let metadata = o.entry("metadata").or_insert_with(|| json!({}));
    if let Some(m) = metadata.as_object_mut() {
        m.insert("user_id".into(), Value::from(fake));
    } else {
        *metadata = json!({ "user_id": fake });
    }
}

fn legacy_system_reminder(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    let m = m.rsplit('/').next().unwrap_or(&m);
    [
        "claude-3-5-haiku-20241022",
        "claude-3-5-haiku-latest",
        "claude-3-7-sonnet-20250219",
        "claude-3-7-sonnet-latest",
        "claude-haiku-4-5",
        "claude-haiku-4-5-20251001",
        "claude-opus-4",
        "claude-opus-4-20250514",
        "claude-opus-4-1",
        "claude-opus-4-1-20250805",
        "claude-opus-4-5",
        "claude-opus-4-5-20251101",
        "claude-opus-4-6",
        "claude-opus-4-7",
        "claude-sonnet-4",
        "claude-sonnet-4-20250514",
        "claude-sonnet-4-5",
        "claude-sonnet-4-5-20250929",
        "claude-sonnet-4-6",
    ]
    .contains(&m)
}

fn managed_betas() -> HashSet<&'static str> {
    [
        "token-counting-2024-11-01",
        "fast-mode-2026-02-01",
        "oauth-2025-04-20",
        "claude-code-20250219",
        "context-1m-2025-08-07",
        "mid-conversation-system-2026-04-07",
        "per-turn-control-2026-07-01",
        "timing-2026-09-09",
        "mid-conversation-tool-changes-2026-07-01",
        "inline-tools-2026-09-15",
        "mid-conversation-system-clear-at-2026-08-21",
        "dangerous-tool-use-2026-09-03",
        "advisor-tool-2026-03-01",
        "advanced-tool-use-2025-11-20",
        "tool-provenance-2026-10-26",
        "effort-2025-11-24",
        "server-side-fallback-2026-06-01",
        "fallback-credit-2026-06-01",
        "structured-outputs-2025-12-15",
        "thinking-display-updates-2026-08-18",
        "thinking-binding-controls-2026-08-01",
        "thinking-resumption-2026-07-17",
        "extended-cache-ttl-2025-04-11",
        "prompt-caching-evict-2026-05-12",
        "cache-diagnosis-2026-04-07",
        "redact-thinking-2026-02-12",
        "afk-mode-2026-01-31",
        "thinking-token-count-2026-05-13",
        "message-threads-2026-08-12",
        "interleaved-thinking-2025-05-14",
        "context-management-2025-06-27",
        "prompt-caching-scope-2026-01-05",
    ]
    .into_iter()
    .collect()
}

#[allow(clippy::too_many_arguments)]
fn claude_betas(
    existing: &[String],
    body: &Value,
    entrypoint: &str,
    use_oauth_betas: bool,
    extended_cache: bool,
    mid_system: bool,
    diagnostics: bool,
) -> Vec<String> {
    let requested: HashSet<String> = existing.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let model = body.get("model").and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase();
    let legacy = legacy_system_reminder(&model);
    let mut out: Vec<String> = Vec::new();
    let mut push = |b: &str| {
        if !b.is_empty() && !out.iter().any(|x| x == b) {
            out.push(b.to_string());
        }
    };
    push(CLAUDE_CODE_BETA);
    if use_oauth_betas {
        push(CLAUDE_OAUTH_BETA);
    }
    if requested.contains("context-1m-2025-08-07") {
        push("context-1m-2025-08-07");
    }
    let display_set = body.get("thinking").and_then(|t| t.get("display")).is_some();
    push("interleaved-thinking-2025-05-14");
    if entrypoint != "sdk-cli" && !display_set {
        push("redact-thinking-2026-02-12");
    }
    push("context-management-2025-06-27");
    push("prompt-caching-scope-2026-01-05");
    if !legacy {
        if mid_system || requested.contains("mid-conversation-system-2026-04-07") {
            push("mid-conversation-system-2026-04-07");
        }
        if !model.contains("sonnet-5") {
            push("mid-conversation-tool-changes-2026-07-01");
        }
    }
    push("tool-provenance-2026-10-26");
    push("thinking-token-count-2026-05-13");
    if requested.contains("effort-2025-11-24") || body.get("output_config").and_then(|v| v.get("effort")).is_some() {
        push("effort-2025-11-24");
    }
    if body.get("thinking").and_then(|t| t.get("block_binding")).is_some() {
        push("thinking-binding-controls-2026-08-01");
    }
    for b in [
        "server-side-fallback-2026-06-01",
        "fallback-credit-2026-06-01",
        "structured-outputs-2025-12-15",
        "thinking-display-updates-2026-08-18",
        "thinking-resumption-2026-07-17",
        "afk-mode-2026-01-31",
        "fast-mode-2026-02-01",
        "message-threads-2026-08-12",
        "dangerous-tool-use-2026-09-03",
        "advisor-tool-2026-03-01",
        "advanced-tool-use-2025-11-20",
    ] {
        if requested.contains(b) {
            push(b);
        }
    }
    if extended_cache {
        push("extended-cache-ttl-2025-04-11");
    }
    if diagnostics || body.get("diagnostics").is_some() {
        push("cache-diagnosis-2026-04-07");
    }
    let managed = managed_betas();
    for b in existing {
        let b = b.trim();
        if !b.is_empty() && !managed.contains(b) {
            push(b);
        }
    }
    out
}

fn has_one_hour_cache(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            if let Some(t) = o.get("cache_control").and_then(|c| c.get("ttl")).and_then(Value::as_str)
                && t == "1h"
            {
                return true;
            }
            o.values().any(has_one_hour_cache)
        }
        Value::Array(a) => a.iter().any(has_one_hour_cache),
        _ => false,
    }
}


fn apply_cache_ttl(value: &mut Value, ttl: &str) {
    match value {
        Value::Object(o) => {
            if let Some(cc) = o.get_mut("cache_control").and_then(Value::as_object_mut) {
                if ttl == "5m" {
                    cc.remove("ttl");
                } else {
                    cc.insert("ttl".into(), Value::from(ttl));
                }
            }
            for v in o.values_mut() {
                apply_cache_ttl(v, ttl);
            }
        }
        Value::Array(a) => {
            for v in a {
                apply_cache_ttl(v, ttl);
            }
        }
        _ => {}
    }
}

fn strip_claude_identity(body: &mut Value) {
    if let Some(o) = body.as_object_mut()
        && let Some(system) = o.get_mut("system")
    {
        match system {
            Value::Array(a) => a.retain(|b| !is_identity_or_billing(b.get("text").and_then(Value::as_str).unwrap_or_default())),
            Value::String(s) if is_identity_or_billing(s) => *system = Value::Null,
            _ => {}
        }
        if system.is_null() {
            o.remove("system");
        }
    }
}

fn apply_text_transforms(text: &str, cfg: &CloakSpec) -> String {
    let mut s = text.to_string();
    for (from, to) in &cfg.sensitive_words_replace {
        if !from.is_empty() {
            s = s.replace(from, to);
        }
    }
    for r in &cfg.sensitive_patterns_replace {
        if let Ok(re) = Regex::new(&r.pattern) {
            s = re.replace_all(&s, r.replacement.as_str()).into_owned();
        }
    }
    for w in &cfg.sensitive_words {
        if w.is_empty() {
            continue;
        }
        let obfuscated = w.chars().map(|c| c.to_string()).collect::<Vec<_>>().join("\u{034F}");
        s = s.replace(w, &obfuscated);
    }
    s
}

fn transform_texts(value: &mut Value, cfg: &CloakSpec) {
    match value {
        Value::Object(o) => {
            if o.get("type").and_then(Value::as_str) == Some("text")
                && let Some(Value::String(t)) = o.get_mut("text")
            {
                *t = apply_text_transforms(t, cfg);
            }
            for v in o.values_mut() {
                transform_texts(v, cfg);
            }
        }
        Value::Array(a) => {
            for v in a {
                transform_texts(v, cfg);
            }
        }
        _ => {}
    }
}

/// Cloaks a Claude Messages request for `spec` if its mode says so. Returns whether it cloaked.
/// `first_party`: the request goes to Anthropic's own API (diagnostics default).
#[allow(clippy::too_many_arguments)]
pub fn claude_request(
    spec: &UpstreamSpec,
    body: &mut Value,
    headers: &mut Vec<(String, String)>,
    fwd: &Forward,
    session: Option<&str>,
    first_party: bool,
    oauth: bool,
) -> bool {
    let cfg = spec.cloak.clone().unwrap_or_default();
    let mode = spec.cloak.as_ref().map(|c| c.mode).unwrap_or_else(|| default_cloak_mode(spec));
    let profile_cli = cfg.fingerprint_profile.as_deref().is_some_and(|p| p == "claude-code-cli" || p == "oauth-cli");
    let native = fwd.claude_code;
    let cloak = match mode {
        CloakMode::Auto | CloakMode::Always => !native,
        CloakMode::Never | CloakMode::Uncloak => false,
    };
    if !cloak {
        if native && oauth
            && let Some(ua) = fwd.client_user_agent.as_ref()
            && ua.to_ascii_lowercase().starts_with("claude-cli/")
        {
            // A native Claude Code client keeps its own user agent.
            set_header(headers, "user-agent", ua.clone());
        }
        if mode == CloakMode::Uncloak && !native {
            strip_claude_identity(body);
            for name in ["x-app", "x-claude-code-session-id", "x-claude-1p-request-class", "x-claude-code-request-class"] {
                drop_header(headers, name);
            }
        }
        return false;
    }

    let entrypoint = cfg.entrypoint.as_deref().unwrap_or("cli");
    let base_ua = cfg.user_agent.as_deref().unwrap_or(CLAUDE_CLI_UA);
    let ua = base_ua_for_entrypoint(base_ua, entrypoint);
    set_header(headers, "user-agent", ua);
    set_header(headers, "anthropic-version", fwd.anthropic_version.clone().unwrap_or_else(|| "2023-06-01".into()));
    set_header(headers, "anthropic-dangerous-direct-browser-access", "true".into());
    set_header(headers, "x-app", "cli".into());
    set_header(headers, "x-stainless-retry-count", "0".into());
    set_header(headers, "x-stainless-runtime", "node".into());
    set_header(headers, "x-stainless-lang", "js".into());
    set_header(headers, "x-stainless-timeout", "600".into());
    set_header(headers, "x-stainless-package-version", "0.128.0".into());
    set_header(headers, "x-stainless-runtime-version", "v26.12.1".into());
    set_header(headers, "x-stainless-os", "MacOS".into());
    set_header(headers, "x-stainless-arch", "arm64".into());
    let session_id = fwd
        .claude_session_id
        .clone()
        .or_else(|| session.map(|s| s.rsplit('/').next().unwrap_or(s).to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(uuid);
    set_header(headers, "x-claude-code-session-id", session_id.clone());
    set_header(headers, "x-client-request-id", uuid());
    set_header(headers, "connection", "keep-alive".into());
    if first_party && entrypoint != "sdk-cli" {
        set_header(headers, "x-claude-1p-request-class", "main".into());
        set_header(headers, "x-claude-code-request-class", "main".into());
    }
    set_header(headers, "x-claude-code-prompt-id", uuid());
    set_header(headers, "x-claude-code-sandy-plover", "[]".into());

    let model = body.get("model").and_then(Value::as_str).unwrap_or_default().to_string();
    let legacy = legacy_system_reminder(&model);
    let caller = caller_system_blocks(body.get("system"));
    let strict = cfg.strict_mode;
    let move_to_reminder = !strict && !caller.is_empty() && (legacy || cfg.caller_system_as_reminder);
    let move_to_mid = !strict && !caller.is_empty() && !move_to_reminder;
    let diagnostics_on = cfg.inject_diagnostics.unwrap_or(oauth || profile_cli);
    let msg_text = body.get("messages").and_then(Value::as_array).map(|m| first_user_text(m)).unwrap_or_default();
    let version = base_ua.strip_prefix("claude-cli/").and_then(|s| s.split_whitespace().next()).unwrap_or(CLAUDE_CLI_BUILD_VERSION);
    let fp = fingerprint(&msg_text, version);
    let billing = format!("x-anthropic-billing-header: cc_version={version}.{fp}; cc_entrypoint={entrypoint};");

    let existing_betas: Vec<String> = header_value(headers, "anthropic-beta")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let one_hour = has_one_hour_cache(body);
    let extended_cache = one_hour || ((oauth || profile_cli) && cfg.cache_ttl.as_deref() != Some("5m"));
    let betas = claude_betas(&existing_betas, body, entrypoint, oauth || profile_cli, extended_cache, move_to_mid, diagnostics_on);
    if betas.is_empty() {
        drop_header(headers, "anthropic-beta");
    } else {
        set_header(headers, "anthropic-beta", betas.join(","));
    }

    let date = local_date(cfg.timezone.as_deref());
    let identity = if entrypoint == "sdk-cli" { CLAUDE_SDK_CLI_IDENTITY } else { CLAUDE_CLI_IDENTITY };
    let mut top = vec![text_block(&billing, false), text_block(identity, true)];
    let prefixes = prefix_blocks(cfg.system_prompt_prefix.as_deref());
    for (i, text) in prefixes.iter().enumerate() {
        top.push(text_block(text, i + 1 == prefixes.len()));
    }

    if let Some(o) = body.as_object_mut() {
        if strict || caller.is_empty() {
            o.insert("system".into(), Value::Array(top));
            inject_date(o, &date);
        } else if move_to_reminder {
            o.insert("system".into(), Value::Array(top));
            let mut blocks = vec![text_block(&date_reminder(&date), false)];
            blocks.extend(caller.iter().map(caller_reminder));
            prepend_to_first_user(o, blocks);
        } else {
            o.insert("system".into(), Value::Array(top));
            // insert_mid_system anchors after the first user message; date goes at the start.
            prepend_to_first_user(o, vec![text_block(&date_reminder(&date), false)]);
            insert_mid_system(o, &caller);
        }
        if diagnostics_on {
            o.entry("diagnostics").or_insert_with(|| json!({ "previous_message_id": null }));
        }
        inject_user_id(o, &session_id);
        if !cfg.sensitive_words.is_empty() || !cfg.sensitive_words_replace.is_empty() || !cfg.sensitive_patterns_replace.is_empty() {
            if let Some(system) = o.get_mut("system") {
                transform_texts(system, &cfg);
            }
            if let Some(messages) = o.get_mut("messages") {
                transform_texts(messages, &cfg);
            }
        }
        if let Some(ttl) = cfg.cache_ttl.as_deref() {
            if let Some(system) = o.get_mut("system") {
                apply_cache_ttl(system, ttl);
            }
            if let Some(messages) = o.get_mut("messages") {
                apply_cache_ttl(messages, ttl);
            }
        }
        if entrypoint == "sdk-cli" && !o.contains_key("tools") {
            o.insert("tools".into(), Value::Array(Vec::new()));
        }
    }
    true
}

/// Cloaks a Codex Responses request's client headers for `spec` if its mode says so.
pub fn codex_request(spec: &UpstreamSpec, headers: &mut Vec<(String, String)>, fwd: &Forward) -> bool {
    let subscription = spec.kind == UpstreamKind::Subscription && spec.provider == Some(SubscriptionProvider::Codex);
    let cfg = spec.cloak.clone().unwrap_or_default();
    let mode = spec.cloak.as_ref().map(|c| c.mode).unwrap_or_else(|| default_cloak_mode(spec));
    let cloak = match mode {
        CloakMode::Auto | CloakMode::Always => subscription || spec.cloak.is_some(),
        CloakMode::Never | CloakMode::Uncloak => false,
    };
    if !cloak {
        let _ = fwd;
        return false;
    }
    set_header(headers, "user-agent", cfg.user_agent.clone().unwrap_or_else(|| CODEX_UA.to_string()));
    set_header(headers, "originator", cfg.originator.clone().unwrap_or_else(|| CODEX_ORIGINATOR.to_string()));
    true
}
