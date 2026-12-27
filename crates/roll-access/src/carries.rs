//! What a request carries besides its path, its query and its body: the headers that change what it
//! does, told to whoever approves it and bound to their yes. roll has words for the ones it knows;
//! any other is told by its name and value, so one a product starts to read later is told too.
//! Only what can't change what a call does is left out ([`quiet`]), by name.

use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::Row;
use crate::redact;

/// One thing a request carries, as an approval tells it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Carried {
    /// The whole of it in words (`in the storage account media`), or `sent with <header>`.
    pub says: String,
    /// The header's value, when roll has no words for it: `[redacted]` for a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// What a request carries, and what a yes to it is bound to.
#[derive(Default)]
pub(crate) struct Carries {
    /// Those roll has words for first.
    pub told: Vec<Carried>,
    /// Every header told by its value, as it came; empty when there's none.
    pub bound: String,
}

/// Past a deploy freeze, and past the approvals an environment asks (docs/apps/README.md).
const OVERRIDE: &str = "x-roll-override";
const PROJECT: &str = "x-roll-project";

/// Headers whose start says they change nothing here: what the client takes back, what a browser, an
/// SDK, a proxy or roll's own nodes add on the way, MCP's own, and conditions, which can only stop a
/// call. Many are new at every try: told, they would have the same request asked about for ever.
const QUIET_STARTS: &[&str] = &[
    "accept", "access-control-", "amz-sdk-", "cf-", "if-", "mcp-", "proxy-", "sec-", "x-amzn-", "x-b3-", "x-datadog-", "x-envoy-", "x-forwarded-", "x-mcp-", "x-roll-code-", "x-roll-hop", "x-roll-region", "x-roll-storage-",
    "x-stainless-",
];

/// The rest of them: the connection's, tracing, who asks (the gate decides that: `x-roll-agent` and
/// `x-roll-user` are its own to set), roll's bookkeeping, and `idempotency-key`, which clients make anew at
/// every try ([`names_an_event`] is the one place where it names more than the call).
const QUIET: &[&str] = &[
    "authorization", "b3", "baggage", "cache-control", "cdn-loop", "connection", "content-length", "cookie", "date", "dnt", "dpop", "expect", "forwarded", "from", "git-protocol", "host", "idempotency-key", "keep-alive",
    "newrelic", "origin", "postman-token", "pragma", "priority", "range", "referer", "request-id", "save-data", "sentry-trace", "te", "traceparent", "tracestate", "trailer", "transfer-encoding", "true-client-ip", "uber-trace-id", "upgrade",
    "upgrade-insecure-requests", "user-agent", "via", "x-amz-cf-id", "x-amz-date", "x-client-request-id", "x-cloud-trace-context", "x-correlation-id", "x-elastic-client-meta", "x-opaque-id", "x-real-ip", "x-request-id", "x-requested-with", "x-roll-agent",
    "x-roll-approval", "x-roll-csrf", "x-roll-guard", "x-roll-min-seq", "x-roll-own-deploy", "x-roll-seq", "x-roll-tasks-uri", "x-roll-user", "x-span-id", "x-trace-id",
];

/// Whether a header can't change what a call does.
fn quiet(name: &str) -> bool {
    QUIET.contains(&name) || QUIET_STARTS.iter().any(|p| name.starts_with(p))
}

/// Whether `name` is the id an event sent to roll tasks gets, as `roll-event-id` is: one with an id
/// that was sent already is dropped.
fn names_an_event(row: &Row, name: &str) -> bool {
    name == "idempotency-key" && row.route.starts_with("/v1/tasks/e/")
}

/// Whether a body's own header says only what roll takes it for anyway: JSON, a push's pack, or
/// nothing sent.
fn usual(name: &HeaderName, values: &[&HeaderValue], empty: bool) -> bool {
    let all = |is: fn(&str) -> bool| empty || values.iter().all(|v| is(&v.to_str().unwrap_or("?").split(';').next().unwrap_or("").trim().to_ascii_lowercase()));
    if name == header::CONTENT_TYPE {
        return all(|t| t == "application/json" || t.starts_with("application/") && t.ends_with("+json") || t.starts_with("application/x-git-"));
    }
    name == header::CONTENT_ENCODING && all(|t| t == "identity")
}

/// A header's value as an approval shows it: whole, unless it holds a secret.
fn shown(name: &str, product: &str, values: &[&HeaderValue]) -> String {
    let one = |v: &&HeaderValue| {
        let text = std::str::from_utf8(v.as_bytes()).map_or_else(|_| v.as_bytes().escape_ascii().to_string(), str::to_string);
        // A URL loses its password, as one in a body does; the rest of it is looked at as any value is.
        if url::Url::parse(&text).is_ok_and(|u| u.password().is_some()) {
            return redact::hide(&Value::String(text)).as_str().unwrap_or(redact::REDACTED).to_string();
        }
        text
    };
    // Each by itself: a header can be sent more than once.
    let each: Vec<String> = values.iter().map(one).collect();
    let login = each.iter().map(|t| t.trim_start().to_ascii_lowercase()).any(|t| ["basic ", "bearer ", "digest ", "token "].iter().any(|p| t.starts_with(p)));
    let text = each.join(", ");
    // `roll-flow-key` names whose calls take turns (roll tasks), `idempotency-key` an event
    // ([`names_an_event`]): neither is a credential.
    let secret = !matches!(name, "roll-flow-key" | "idempotency-key") && roll_auth::credentials::secret_name(name, product);
    if login || secret || roll_auth::credentials::kind_in(&text).is_some() || !crate::find_secrets(&text).is_empty() {
        return redact::REDACTED.into();
    }
    text
}

/// What a request of `row` about `resource` carries. `empty`: it has no body.
pub(crate) fn of(row: &Row, headers: &HeaderMap, query: Option<&str>, empty: bool, resource: Option<&str>) -> Carries {
    let mut told = Vec::new();
    let mut known: Vec<&str> = Vec::new();
    let words = |says: String| Carried { says, value: None };
    let one = |name: &str| {
        let mut all = headers.get_all(name).iter();
        all.next().filter(|_| all.next().is_none()).and_then(|v| v.to_str().ok()).map(str::trim)
    };
    if row.admin_if == Some(OVERRIDE) && one(OVERRIDE) == Some("1") {
        known.push(OVERRIDE);
        told.push(words("goes past the deploy freeze and the environment's approvals".into()));
    }
    // One named by hand is told, the default one too, unless the resource names it already.
    if row.product == "storage" && let Ok(Some(account)) = roll_auth::account_named(headers, query) {
        known.push(roll_auth::ACCOUNT_HEADER);
        if !resource.and_then(|r| r.strip_prefix(&*account)).is_some_and(|rest| rest.starts_with('/')) {
            told.push(words(format!("in the storage account {account}")));
        }
    }
    if let Some(id) = one(PROJECT) {
        known.push(PROJECT);
        if !id.is_empty() && resource.and_then(|r| r.strip_prefix(crate::evaluate::NEW_IN)) != Some(id) {
            told.push(words(format!("for project {id}")));
        }
    }
    let mut bound = String::new();
    let mut others: Vec<&HeaderName> = headers.keys().filter(|n| (!quiet(n.as_str()) || names_an_event(row, n.as_str())) && !known.iter().any(|k| k.eq_ignore_ascii_case(n.as_str()))).collect();
    others.sort_by_key(|n| n.as_str());
    for name in others {
        let values: Vec<&HeaderValue> = headers.get_all(name).iter().collect();
        if usual(name, &values, empty) {
            continue;
        }
        told.push(Carried { says: format!("sent with {name}"), value: Some(shown(name.as_str(), row.product, &values)) });
        for v in values {
            bound.push_str(&format!("\n{name}={}", v.as_bytes().escape_ascii()));
        }
    }
    Carries { told, bound }
}

/// What it carries as the end of an approval's line: what roll has words for, and the others by name.
pub(crate) fn in_words(told: &[Carried]) -> String {
    const NAMED: usize = 3;
    let mut said: Vec<String> = told.iter().filter(|c| c.value.is_none()).map(|c| c.says.clone()).collect();
    let names: Vec<String> = told.iter().filter(|c| c.value.is_some()).map(|c| crate::shortened(c.says.trim_start_matches("sent with "), 64)).collect();
    if !names.is_empty() {
        let more = if names.len() > NAMED { format!(" and {} more", names.len() - NAMED) } else { String::new() };
        said.push(format!("sent with {}{more}", names.iter().take(NAMED).map(String::as_str).collect::<Vec<_>>().join(", ")));
    }
    said.iter().map(|s| format!("; {s}")).collect()
}
