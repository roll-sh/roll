//! An upstream's hook (docs/mcp.md, "Hooks"), like Docker's MCP Gateway interceptors and
//! Cloudflare's portal DLP: an HTTPS endpoint of whoever manages the upstream, asked about every
//! call of its tools, prompts and resources, once before the call is sent and once after its
//! answer comes back, before the model reads it.
//!
//! - **It decides a live call, so it's asked in line.** Not through the webhook delivery queue
//!   (`review_deliveries`, MCP Events' subscriptions), which delivers what already happened, with
//!   retries: a call can't wait for a retry, and a decision that arrives late decides nothing.
//! - **It can only narrow.** `allow`, `deny`, or after the call `redact`: the answer's strings
//!   with the spans it names replaced by roll's own [`REDACTED`]. It never adds text, changes the
//!   arguments sent, or reaches anything the gate didn't decide.
//! - **It fails closed.** No answer in [`TIMEOUT`], a status that isn't 2xx, an answer that isn't
//!   one of those decisions, or a body over [`BODY_MAX`]: the call is refused, saying the hook
//!   failed, in roll's words. A hook's `reason` (at most [`REASON_MAX`] characters, escaped) is
//!   its only text that reaches anyone, marked as outside text so lockdown withholds it.
//! - **It sees no credential and no sensitive value.** Arguments and answers go through the
//!   credential detector first (`roll_auth::credentials`; arguments' secret-named fields too, as
//!   the audit log keeps them), then every sensitive value found is masked
//!   (`roll_auth::sensitive`), and roll's or the upstream's credential is never in what it's sent.
//! - **A person's own sign-in is theirs.** A call made with a person's own upstream credential
//!   (an `oauth` upstream: their mail, their GitHub) shows the hook its arguments and answer as
//!   their sizes only (`own_sign_in: true`): it may allow or deny the call, never redact it (it saw
//!   nothing to redact). Whoever owns the hook (a project's admin) never reads a person's mail.
//! - **Delivery** is roll_net's: https only, public addresses only (`PublicOnly`, and
//!   `literal_private_host` for addresses written out), no redirects, no proxy; signed as
//!   Standard Webhooks, as MCP Events' deliveries are (`roll_access::event_subs::sign`).

use super::{Gateway, URL_MAX, blocking, clip};
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use roll_access::upstreams::{self, HookAudit, Upstream};
use roll_auth::sensitive::At;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// How long a hook is waited for, each time.
pub(super) const TIMEOUT: Duration = Duration::from_secs(2);
/// What a hook is sent, and what's read of its answer, at most.
pub(super) const BODY_MAX: usize = 1 << 20;
/// A hook's reason passed on, at most (characters).
const REASON_MAX: usize = 300;
/// Spans a redact may name, and each one's length, at most.
const SPANS_MAX: usize = 256;
const SPAN_MAX: usize = 4096;
/// What a redacted span reads as: roll's words, never the hook's.
pub const REDACTED: &str = "[redacted]";

/// Which of a call's two looks this is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Before,
    After,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Before => "before",
            Phase::After => "after",
        }
    }
}

/// What a hook decided.
#[derive(Debug, PartialEq)]
enum Verdict {
    Allow,
    /// Its reason, cut and escaped (possibly empty).
    Deny(String),
    /// The spans of text to replace.
    Redact(Vec<String>),
}

/// One call, as a hook is told about it.
pub(super) struct Call<'a> {
    pub up: &'a Upstream,
    /// `tool`, `prompt` or `resource`.
    pub kind: &'static str,
    /// Its name at the upstream.
    pub name: &'a str,
    /// The MCP method (`tools/call`, `prompts/get`, `completion/complete`, `resources/read`).
    pub method: &'a str,
    /// What's sent: a tool's or a prompt's arguments, a resource's `{uri}`, a completion's
    /// `{argument, context}`.
    pub arguments: &'a Value,
    pub ext: &'a Extensions,
    /// Made with a person's own sign-in at the upstream (its `oauth` lane): its hook sees sizes
    /// only, and its record keeps only that it happened (`recording.rs`).
    pub person: bool,
}

/// What a hook or a record is shown of a person's own call's arguments or answer: its size.
pub(super) fn sized(v: &Value) -> Value {
    json!({ "bytes": v.to_string().len() })
}

/// A new hook's signing secret: `whsec_` and the base64 of 32 random bytes (Standard Webhooks).
pub(super) fn new_secret() -> Result<String, String> {
    use base64::Engine;
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| e.to_string())?;
    Ok(format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode(key)))
}

/// `text` with every credential the detector finds written as `[redacted: <kind>]`.
fn without_credentials(text: &str) -> String {
    let found = roll_auth::credentials::find_all(text);
    if found.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for m in found {
        if m.start < at {
            continue;
        }
        out.push_str(&text[at..m.start]);
        out.push_str(&format!("[redacted: {}]", m.kind));
        at = m.end;
    }
    out.push_str(&text[at..]);
    out
}

/// What a hook is shown of a call's arguments or answer: credentials taken out; for arguments,
/// secret-named fields too (as the audit log keeps them, `roll_access::redact::secret_name`);
/// for an answer, the bytes of a picture, a sound or a resource's blob, where a content block
/// carries them ([`At`]), as their size alone (a hook reads text, and so does a recording:
/// `recording.rs`). A field named `data` anywhere else is text, shown like any other.
pub(super) fn shown(v: &Value, arguments: bool) -> Value {
    shown_at(v, arguments, if arguments { At::Inside } else { At::Top })
}

fn shown_at(v: &Value, arguments: bool, at: At) -> Value {
    match v {
        Value::String(s) => Value::String(without_credentials(s)),
        Value::Array(a) => Value::Array(a.iter().map(|x| shown_at(x, arguments, at.item())).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let kept = match x {
                        Value::Null => Value::Null,
                        _ if arguments && roll_access::redact::secret_name(k, "mcp") => Value::String(roll_access::redact::REDACTED.into()),
                        Value::String(s) if at.bytes(o, k) => json!({ "bytes": s.len() }),
                        x => shown_at(x, arguments, at.child(k)),
                    };
                    (k.clone(), kept)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// What a hook is shown, with every sensitive value found masked whatever the upstream's own
/// mask (docs/mcp.md, "Sensitive data in the gateway"): a hook never sees a card, an IBAN, an
/// SSN, a national id or a bulk list of addresses. Walked from where `v` sits: a call's arguments
/// from [`At::Inside`], as [`shown`] walked them.
fn unseen(mut v: Value, at: At) -> Value {
    roll_auth::sensitive::mask_at(&mut v, &roll_auth::sensitive::Kind::ALL, at);
    v
}

/// Who a call is for: the grant the gate decided it for, and the person, when it's one's. The
/// operator's own token is neither.
fn caller(ext: &Extensions) -> Value {
    let grant = roll_auth::Grant::on(ext);
    let person = ext.get::<roll_auth::SignedIn>().map(|p| p.user.clone()).or_else(|| grant.and_then(|g| g.user.as_deref().map(str::to_string)));
    json!({ "grant": grant.map(|g| g.id.to_string()), "person": person, "operator": grant.is_none() && person.is_none() })
}

/// A hook's answer as a decision. Anything else is the hook failing, in roll's words.
fn verdict(answer: &Value, phase: Phase) -> Result<Verdict, String> {
    match answer["decision"].as_str() {
        Some("allow") => Ok(Verdict::Allow),
        Some("deny") => Ok(Verdict::Deny(answer["reason"].as_str().map(|r| clip(r, REASON_MAX)).unwrap_or_default())),
        Some("redact") if phase == Phase::Before => Err("it answered redact before the call, when there's no answer to redact".into()),
        Some("redact") => {
            let spans = answer["replace"].as_array().ok_or("its redact named no spans (replace: [{text}])")?;
            if spans.len() > SPANS_MAX {
                return Err(format!("its redact named more than {SPANS_MAX} spans"));
            }
            spans
                .iter()
                .map(|s| match s["text"].as_str() {
                    Some(t) if !t.is_empty() && t.len() <= SPAN_MAX => Ok(t.to_string()),
                    _ => Err(format!("its redact named a span that isn't {{text}} of 1 to {SPAN_MAX} bytes")),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Verdict::Redact)
        }
        _ => Err("it answered no decision roll knows (allow, deny, or after the call redact)".into()),
    }
}

/// Every span in `v`'s strings (never its keys, nor the bytes a content block carries: [`At`])
/// replaced with [`REDACTED`]: how many replacements, in how many strings.
fn redact(v: &mut Value, spans: &[String]) -> (usize, usize) {
    redact_at(v, spans, At::Top)
}

fn redact_at(v: &mut Value, spans: &[String], at: At) -> (usize, usize) {
    match v {
        Value::String(s) => {
            let mut n = 0;
            for span in spans {
                let found = s.matches(span.as_str()).count();
                if found > 0 {
                    n += found;
                    *s = s.replace(span.as_str(), REDACTED);
                }
            }
            (n, usize::from(n > 0))
        }
        Value::Array(a) => a.iter_mut().map(|x| redact_at(x, spans, at.item())).fold((0, 0), |(a, b), (c, d)| (a + c, b + d)),
        Value::Object(o) => {
            let bytes: Vec<String> = o.keys().filter(|k| at.bytes(o, k)).cloned().collect();
            o.iter_mut().filter(|(k, _)| !bytes.contains(k)).map(|(k, x)| redact_at(x, spans, at.child(k))).fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
        }
        _ => (0, 0),
    }
}

impl Gateway {
    /// Why `url` can't be a hook, if it can't: https, a host, no credentials in it, and not an
    /// address written out that's private (plain http and private addresses with
    /// `allow_private`, local development only, as for upstreams).
    pub(super) fn check_hook_url(&self, url: &str) -> Result<url::Url, String> {
        if url.len() > URL_MAX {
            return Err("the hook's URL is too long".into());
        }
        let u = url::Url::parse(url).map_err(|_| "a hook is an https URL".to_string())?;
        let ok_scheme = u.scheme() == "https" || (self.settings.allow_private && u.scheme() == "http");
        if !ok_scheme || u.host_str().is_none_or(str::is_empty) {
            return Err("a hook is an https URL".into());
        }
        if !u.username().is_empty() || u.password().is_some() {
            return Err("a hook's URL holds no credentials: roll signs what it sends with the hook's secret".into());
        }
        if !self.settings.allow_private && roll_net::literal_private_host(&u) {
            return Err("a hook is on a public address".into());
        }
        Ok(u)
    }

    /// What `c`'s upstream's hook says before the call is sent: `Ok` to send it, or the refusal.
    pub(super) async fn hook_before(&self, c: &Call<'_>) -> Result<(), Box<Response>> {
        self.hook(c, Phase::Before, None).await
    }

    /// What it says about the answer, before anyone reads it: `Ok` with `answer` as it may be read
    /// (redacted in place), or the refusal (the call was sent; its answer is withheld).
    pub(super) async fn hook_after(&self, c: &Call<'_>, answer: &mut Value) -> Result<(), Box<Response>> {
        self.hook(c, Phase::After, Some(answer)).await
    }

    async fn hook(&self, c: &Call<'_>, phase: Phase, answer: Option<&mut Value>) -> Result<(), Box<Response>> {
        if c.up.hook.is_none() {
            return Ok(());
        }
        let started = Instant::now();
        // Read again now: one taken off counts at once.
        let (a, id) = (self.access.clone(), c.up.id.clone());
        let stored = match blocking(move || a.upstream_hook(&id)).await {
            Ok(s) => s,
            Err(_) => return Err(Box::new(self.hook_refusal(c, phase, Err("its settings couldn't be read".into()), started))),
        };
        let Some((url, sealed)) = stored else { return Ok(()) };
        let secret = match self.settings.seal.as_ref().map(|s| s.open(&upstreams::hook_bound(&c.up.id), &sealed)) {
            Some(Ok(s)) => s,
            _ => return Err(Box::new(self.hook_refusal(c, phase, Err("its secret can't be opened with this server's ROLL_SECRET_KEY: set the hook again".into()), started))),
        };
        let body = json!({
            "type": "mcp.gateway.call",
            "phase": phase.as_str(),
            "upstream": { "id": c.up.id, "name": c.up.name, "project": c.up.project },
            "kind": c.kind,
            "name": c.name,
            "method": c.method,
            "arguments": if c.person { sized(c.arguments) } else { unseen(shown(c.arguments, true), At::Inside) },
            "caller": caller(c.ext),
            "answer": answer.as_deref().map(|a| if c.person { sized(a) } else { unseen(shown(a, false), At::Top) }),
            "own_sign_in": c.person,
        });
        let decided = match self.ask_hook(&url, &secret, &body).await.and_then(|v| verdict(&v, phase)) {
            Ok(Verdict::Redact(_)) if c.person => {
                let why = "it answered redact for a call made with a person's own sign-in, which it's shown as sizes only: it may allow or deny it";
                return Err(Box::new(self.hook_refusal(c, phase, Err(why.into()), started)));
            }
            Ok(v) => v,
            Err(why) => return Err(Box::new(self.hook_refusal(c, phase, Err(why), started))),
        };
        match decided {
            Verdict::Allow => Ok(()),
            Verdict::Deny(reason) => Err(Box::new(self.hook_refusal(c, phase, Ok(reason), started))),
            Verdict::Redact(spans) => {
                let Some(answer) = answer else { return Ok(()) };
                let (replaced, strings) = redact(answer, &spans);
                self.health.hook(&c.up.id, "redacted", None);
                self.hook_audit(c, phase, "redacted", Some((replaced, strings)), 200, started).await;
                Ok(())
            }
        }
    }

    /// POST a call's look to a hook, signed: its answer, or why there was none (roll's words).
    async fn ask_hook(&self, url: &str, secret: &str, body: &Value) -> Result<Value, String> {
        // Checked on every call, as it was when it was set.
        self.check_hook_url(url)?;
        let body = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        if body.len() > BODY_MAX {
            return Err(format!("the call is larger than the {} KiB a hook is sent", BODY_MAX >> 10));
        }
        let key = roll_access::event_subs::secret_key(secret).ok_or("its secret doesn't read")?;
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let id = roll_access::event_subs::msg_id("hook");
        let signature = roll_access::event_subs::sign(&key, &id, ts, &body);
        let category = |e: &reqwest::Error| if e.is_timeout() { format!("it didn't answer within {} s", TIMEOUT.as_secs()) } else if e.is_connect() { "it couldn't be connected to (a private address is never one)".to_string() } else { "the connection failed".to_string() };
        let req = self.hook_client.post(url).header("content-type", "application/json").header("webhook-id", &id).header("webhook-timestamp", ts.to_string()).header("webhook-signature", signature).body(body);
        let mut resp = req.send().await.map_err(|e| category(&e))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("it answered HTTP {}", status.as_u16()));
        }
        let mut buf: Vec<u8> = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    if buf.len() + c.len() > BODY_MAX {
                        return Err(format!("it answered more than the {} KiB roll reads", BODY_MAX >> 10));
                    }
                    buf.extend_from_slice(&c);
                }
                Ok(None) => break,
                Err(e) => return Err(category(&e)),
            }
        }
        serde_json::from_slice::<Value>(&buf).ok().filter(Value::is_object).ok_or_else(|| "its answer isn't a JSON object".to_string())
    }

    /// The refusal of a call a hook denied (`Ok(reason)`) or failed on (`Err(why)`, roll's words),
    /// counted and audited. The hook's reason is outside text, marked so lockdown withholds it.
    fn hook_refusal(&self, c: &Call<'_>, phase: Phase, said: Result<String, String>, started: Instant) -> Response {
        let what = match phase {
            Phase::Before => "so it wasn't sent",
            Phase::After => "after it was sent, so its answer is withheld",
        };
        let (status, r) = match &said {
            Ok(reason) => {
                let reason = (!reason.is_empty()).then(|| json!({ "upstream_text": reason, "outside": true }));
                let body = json!({ "error": format!("{}'s hook refused this call of its {} {}, {what}", c.up.name, c.kind, c.name), "code": "hook_denied", "refused": "hook", "phase": phase.as_str(), "reason": reason });
                (StatusCode::FORBIDDEN, (StatusCode::FORBIDDEN, Json(body)).into_response())
            }
            Err(why) => {
                tracing::warn!(upstream = %c.up.id, phase = phase.as_str(), "an upstream MCP server's hook failed: {why}");
                let body = json!({ "error": format!("{}'s hook failed on this call of its {} {} ({why}), {what}", c.up.name, c.kind, c.name), "code": "hook_failed", "refused": "hook", "phase": phase.as_str() });
                (StatusCode::BAD_GATEWAY, (StatusCode::BAD_GATEWAY, Json(body)).into_response())
            }
        };
        let (outcome, why) = match &said {
            Ok(_) => ("denied", None),
            Err(why) => ("failed", Some(why.as_str())),
        };
        self.health.hook(&c.up.id, outcome, why);
        let (access, row) = (self.access.clone(), self.hook_row(c, phase, outcome, None, status.as_u16(), started));
        tokio::task::spawn_blocking(move || access.hook_audit(row.as_audit()));
        r
    }

    async fn hook_audit(&self, c: &Call<'_>, phase: Phase, outcome: &'static str, replaced: Option<(usize, usize)>, status: u16, started: Instant) {
        let (access, row) = (self.access.clone(), self.hook_row(c, phase, outcome, replaced, status, started));
        let _ = tokio::task::spawn_blocking(move || access.hook_audit(row.as_audit())).await;
    }

    fn hook_row(&self, c: &Call<'_>, phase: Phase, outcome: &'static str, replaced: Option<(usize, usize)>, status: u16, started: Instant) -> HookRow {
        let grant = roll_auth::Grant::on(c.ext);
        HookRow {
            upstream: c.up.id.clone(),
            name: c.name.to_string(),
            method: c.method.to_string(),
            phase: phase.as_str(),
            outcome,
            replaced,
            status,
            grant_id: grant.map(|g| g.id.to_string()),
            grant_name: grant.map(|g| g.name.to_string()),
            user: c.ext.get::<roll_auth::SignedIn>().map(|p| p.user.clone()).or_else(|| grant.and_then(|g| g.user.as_deref().map(str::to_string))),
            duration_ms: started.elapsed().as_millis() as i64,
        }
    }
}

/// An audit row's fields, owned, for a blocking thread.
struct HookRow {
    upstream: String,
    name: String,
    method: String,
    phase: &'static str,
    outcome: &'static str,
    replaced: Option<(usize, usize)>,
    status: u16,
    grant_id: Option<String>,
    grant_name: Option<String>,
    user: Option<String>,
    duration_ms: i64,
}

impl HookRow {
    fn as_audit(&self) -> HookAudit<'_> {
        HookAudit {
            upstream: &self.upstream,
            name: &self.name,
            method: &self.method,
            phase: self.phase,
            outcome: self.outcome,
            replaced: self.replaced,
            status: self.status,
            grant_id: self.grant_id.as_deref(),
            grant_name: self.grant_name.as_deref(),
            user: self.user.as_deref(),
            duration_ms: self.duration_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hook's answer is one of three decisions or the hook failed; a redact names text spans
    /// only after the call; replacing them leaves keys and bytes alone and adds only roll's words.
    #[test]
    fn decisions_and_redaction() {
        let after = |v: Value| verdict(&v, Phase::After);
        assert_eq!(after(json!({ "decision": "allow" })), Ok(Verdict::Allow));
        assert_eq!(after(json!({ "decision": "deny", "reason": "no\u{1b}[2J PII\u{200b}" })), Ok(Verdict::Deny("no[2J PII\\u200b".into())));
        assert!(after(json!({ "decision": "maybe" })).is_err() && after(json!({})).is_err() && after(json!({ "decision": "redact", "replace": [{ "text": "" }] })).is_err());
        assert!(verdict(&json!({ "decision": "redact", "replace": [] }), Phase::Before).is_err());
        let mut answer = json!({ "content": [{ "type": "text", "text": "card 4111 and 4111 again" }, { "type": "image", "data": "4111" }], "structuredContent": { "4111": "4111" } });
        assert_eq!(redact(&mut answer, &["4111".into()]), (3, 2));
        assert_eq!(answer, json!({ "content": [{ "type": "text", "text": "card [redacted] and [redacted] again" }, { "type": "image", "data": "4111" }], "structuredContent": { "4111": "[redacted]" } }));
        // What a hook is shown: credentials out, a secret-named argument out, bytes as their size.
        let key = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        assert_eq!(shown(&json!({ "body": format!("token {key}"), "api_key": "x" }), true), json!({ "body": "token [redacted: a GitHub token]", "api_key": "[redacted]" }));
        assert_eq!(
            shown(&json!({ "content": [{ "type": "audio", "data": "AAAA" }], "contents": [{ "uri": "a:b", "blob": "AA" }], "structuredContent": { "data": "text" } }), false),
            json!({ "content": [{ "type": "audio", "data": { "bytes": 4 } }], "contents": [{ "uri": "a:b", "blob": { "bytes": 2 } }], "structuredContent": { "data": "text" } })
        );
    }
}
