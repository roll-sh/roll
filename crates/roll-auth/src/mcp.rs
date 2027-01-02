//! MCP 2026-07-28's edge, shared by roll's two MCP servers (`/v1/mcp`, roll-mcp; roll code's own
//! `/v1/code/mcp`, code-control): a request is *modern* when its `_meta` (or its
//! `MCP-Protocol-Version` header) names this revision, and is served on its own, with no
//! `initialize` and no session. This is what such a request must carry, and what every answer to
//! one carries, so the two servers can't disagree about the revision.
//!
//! Also the argument errors both servers answer ([`wrong_type`], [`check_types`]): a value of the
//! wrong type says so rather than "is required", and an argument a tool doesn't take is refused
//! ([`unknown_argument`], [`check_unknown`]) rather than dropped.

use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::sync::Arc;

/// In the extensions of a request the MCP server makes for a tool call: the tool, its redacted
/// arguments and the client's address (an in-process request has no peer of its own). Here so
/// products can read it without roll-access, which re-exports it (`roll_access::evaluate::McpCall`).
#[derive(Clone, Debug)]
pub struct McpCall {
    pub tool: Arc<str>,
    pub args: Arc<Value>,
    pub ip: Option<IpAddr>,
    /// The client shows the person the approval page itself (MCP URL elicitation): an `ask`
    /// answers at once instead of waiting for the decision.
    pub elicits: bool,
    /// The MCP client's name and version, as it said in `initialize`.
    pub client: Option<Arc<str>>,
    /// The MCP connection the call was made on (`conn_…`, docs/mcp.md "Sessions"): every audit row
    /// the call writes carries it. None for what no connection made (an MCP Events delivery).
    pub connection: Option<Arc<str>>,
    /// Made by roll on its own, never by the agent (the credential guard's scan, an argument's
    /// completions, `roll_find`'s lookups): what would ask a person is refused at once instead, so
    /// typing or a lookup never opens an approval.
    pub quiet: bool,
    /// Nobody can be asked for it now, and its answer goes on to someone (MCP Events' webhook
    /// deliveries and the read a subscribe makes to check them; completions and `roll_find`'s
    /// lookups): what would ask a person is refused (`would_ask`), and the policy's `agents_ask`
    /// holds it as it holds an agent's calls. Only a quiet probe whose answer reaches nobody (the
    /// guard's scan) skips the policy.
    pub unattended: bool,
    /// The tool sends data where people or systems outside the grant read it (MCP's
    /// `openWorldHint` on a tool that isn't read-only): the flow guard weighs it (roll-access's `flow`).
    pub egress: bool,
    /// The call's arguments as the agent sent them, as a digest ([`args_digest`]), when `args`
    /// holds them redacted: a flow guard's ask is bound to the call (its tool and this), so only
    /// the very call a person approved spends their yes. None: `args` are the call's as sent.
    pub sent: Option<Arc<str>>,
}

impl McpCall {
    /// What a flow guard's ask binds of the call besides its request: the tool, and a digest of
    /// the arguments it was called with ([`McpCall::sent`], or `args`).
    pub fn binding(&self) -> String {
        let sent = self.sent.clone().unwrap_or_else(|| args_digest(&self.args));
        format!("{} {sent}", self.tool)
    }
}

/// A call's arguments as a SHA-256 in hex, its `approval` left out (a retry carries one; it's the
/// same call), keys sorted as serde_json keeps them.
pub fn args_digest(args: &Value) -> Arc<str> {
    use roll_crypto::sha2::Digest;
    let mut args = args.clone();
    if let Some(o) = args.as_object_mut() {
        o.remove("approval");
    }
    let h = roll_crypto::sha2::Sha256::digest(serde_json::to_string(&args).unwrap_or_default().as_bytes());
    h.iter().map(|b| format!("{b:02x}")).collect::<String>().into()
}

/// Whether a request came through roll's MCP server: roll-mcp's [`McpCall`] (in process, on the
/// node that took the call), [`crate::AgentCall`], which the gate puts on a call it decided as an
/// agent's, or, on the node a fleet's forward reaches (where no `McpCall` is), what the forward
/// carried ([`from_hop`]: [`McpHop`], or `AgentCall` again). Roll secrets never lets such a call use
/// a person's approved reveal (docs/secrets.md, "Approved reveals"), so a product asking secrets on
/// the request's behalf says so (`roll_secrets::Caller::through_mcp`).
pub fn through_mcp_server(ext: &axum::http::Extensions) -> bool {
    ext.get::<McpCall>().is_some() || ext.get::<crate::AgentCall>().is_some() || ext.get::<McpHop>().is_some()
}

/// On a request a node of the fleet forwarded here (to a repo's, search cluster's, service's or
/// storage's owner) that came through roll's MCP server there with no [`crate::AgentCall`]: a
/// person's session's call, or one nobody decided as an agent's. Only `roll_cluster` puts it there,
/// from a verified hop's signed mark ([`from_hop`]); a client can't send one. It changes nothing
/// but [`through_mcp_server`]: the node that took the call decided it, as it does every hop.
#[derive(Clone, Copy, Debug)]
pub struct McpHop;

/// A forward's signed mark (`roll_cluster`'s `x-roll-code-mcp`) for a call the gate decided as an
/// agent's ([`crate::AgentCall`]).
pub const HOP_AGENT: &str = "agent";
/// A forward's signed mark for any other call through roll's MCP server ([`McpCall`], [`McpHop`]).
pub const HOP_MCP: &str = "mcp";

/// What a forward to a resource's owner carries, signed, for a request that came through roll's
/// MCP server here, a person's session's included: [`HOP_AGENT`], [`HOP_MCP`], or nothing.
pub fn hop_mark(ext: &axum::http::Extensions) -> Option<&'static str> {
    if ext.get::<crate::AgentCall>().is_some() {
        Some(HOP_AGENT)
    } else if ext.get::<McpCall>().is_some() || ext.get::<McpHop>().is_some() {
        Some(HOP_MCP)
    } else {
        None
    }
}

/// On the owner, before anything decides: a verified hop's mark ([`hop_mark`] on the node that sent
/// it) back on the request. [`HOP_AGENT`] is [`crate::AgentCall`] again; any other mark (a newer
/// node's too) is [`McpHop`], so a mark this node doesn't know never reads as unmarked.
pub fn from_hop(ext: &mut axum::http::Extensions, mark: &str) {
    if mark == HOP_AGENT {
        ext.insert(crate::AgentCall);
    } else {
        ext.insert(McpHop);
    }
}

/// A request an MCP call makes of roll's API (`api`, the gated router), run as a task of its own.
/// The call is itself a request inside that API, and one future inside the other would need both
/// their stacks on one thread; a task starts on a fresh one. It ends with its caller: dropping
/// this (the client went away) stops the request, and a panic in it is the caller's.
pub async fn through_api(api: axum::Router, req: axum::extract::Request) -> axum::response::Response {
    struct Stops(tokio::task::JoinHandle<Result<axum::response::Response, std::convert::Infallible>>);
    impl Drop for Stops {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let mut task = Stops(tokio::spawn(tower::ServiceExt::oneshot(api, req)));
    match (&mut task.0).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => match e {},
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        // Nothing else stops it but the runtime shutting down.
        Err(_) => axum::response::IntoResponse::into_response(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// The stateless revision.
pub const MODERN: &str = "2026-07-28";
/// The HTTP headers don't match the body, or one it needs is missing.
pub const HEADER_MISMATCH: i64 = -32020;
/// A protocol version this server doesn't speak.
pub const UNSUPPORTED_VERSION: i64 = -32022;
/// "Resource not found" before this revision; Invalid Params (-32602) in it.
const RESOURCE_NOT_FOUND_LEGACY: i64 = -32002;
const INVALID_PARAMS: i64 = -32602;
pub const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";

/// The `_meta` key roll code's fronted tools set on an answer of a repo's content when every repo
/// it read was public (code-control's flow guard's rule), so `/v1/mcp`'s flow guard doesn't mark
/// the grant `private` for it. Set by code-control in process, taken out by roll-mcp before the
/// answer leaves roll; anything that doesn't say so is private.
pub const PUBLIC_READ: &str = "roll/public_read";

/// A grant's flow guard marks that are live as its request runs (docs/mcp.md, "Flow guard"): when
/// each was set (unix ms) and by what. rolld's gate puts it on the request of a grant that has
/// one, and roll code hands it to a bot's turn or routine the request starts, so the turn's token
/// starts with them for the rest of their hour: a marked token can't hand its words to a fresh,
/// unmarked one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowMarks {
    pub untrusted: Option<(i64, String)>,
    pub private: Option<(i64, String)>,
}

/// Whether a request's JSON body makes a roll code repo or bot public, for both flow guards
/// (docs/mcp.md, "Flow guard"): a create (`create`) unless its `visibility` says otherwise (a repo
/// and an organisation's bot default to public, and an import follows a host roll can't see), a
/// change only when it says `public`. Only `visibility` is read, never the body's text.
pub fn makes_public(body: &Value, create: bool) -> bool {
    match body.get("visibility") {
        None | Some(Value::Null) => create,
        Some(v) => v == "public",
    }
}

/// Why a call that makes something public sends data out, in both flow guards' words.
pub fn makes_public_call(tool: &str, what: &str) -> String {
    format!("{tool}, which makes a {what} public: what it writes there is anyone's to read")
}

/// What anyone reads of a public roll code bot (`GET /v1/code/owners/{owner}/bots`): a request
/// that sets one of these on a public bot puts its text on a public page, for both flow guards.
pub const PUBLIC_BOT_FIELDS: &[&str] = &["handle", "display_name", "role", "avatar"];

/// Why a call whose text lands somewhere anyone reads sends data out (a bot session on a public
/// repo's issue, a public bot's profile, a status page), in both flow guards' words.
pub fn lands_public_call(tool: &str, place: &str) -> String {
    format!("{tool}, whose text lands on {place}, anyone's to read")
}

/// The automation step kinds that keep what they're given inside roll (docs/code/automations.md):
/// an agent's steps on the owner's own machines (their turns start untrusted and carry the
/// automation's marks), a dashboard notice and a wait. Every other kind sends data out of roll
/// (`webhook`, `agent.publish`, and every integration's: Slack, Discord, GitHub, Jira, Linear),
/// and so does a kind roll doesn't know yet.
pub const IN_ROLL_STEPS: &[&str] = &["agent.start", "agent.wait", "agent.message", "agent.respond", "agent.script", "agent.settle", "notify", "delay"];

/// Where an automation's spec (the body of a `POST` or `PUT` of `…/automations`) sends data out of
/// roll, for both flow guards (docs/mcp.md, "Flow guard"): its first step of a kind not in
/// [`IN_ROLL_STEPS`], in words. It runs on its own trigger, every later run included, so saving it
/// is sending. Only the steps' kinds are read, never their text.
pub fn automation_sends_out(spec: &Value) -> Option<String> {
    let mut kinds = spec.get("steps").and_then(Value::as_array)?.iter().map(|s| s.get("kind").and_then(Value::as_str).unwrap_or_default());
    kinds.find(|k| !IN_ROLL_STEPS.contains(k)).map(|k| format!("an automation's {k} step, which sends what it's given out of roll on every run"))
}
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
/// How long a client may keep a list (`ttlMs`): tools follow the caller's rights, which can
/// change, so a minute.
const LIST_TTL_MS: u64 = 60_000;

/// The longest string an argument error quotes back.
const ECHO_MAX: usize = 32;

/// Whether `v` is of JSON Schema type `ty` (an integer is a number with no fraction, `1.0` too).
/// A type roll doesn't check passes.
fn is_type(ty: &str, v: &Value) -> bool {
    match ty {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "null" => v.is_null(),
        _ => true,
    }
}

fn a_type(ty: &str) -> String {
    match ty {
        "integer" | "object" | "array" => format!("an {ty}"),
        _ => format!("a {ty}"),
    }
}

/// The error for argument `name` given `v` where the schema wants `want` (one type, or a list of
/// them: `["string", "null"]`), or `None` when it fits: "change must be a string (got a number:
/// 1)". The value is quoted only when it's a number, a boolean, or a short string that doesn't
/// look like a credential, and never for an argument named like a secret
/// ([`crate::credentials::secret_name`]): "got a number".
pub fn wrong_type(name: &str, want: &Value, v: &Value, product: &str) -> Option<String> {
    let wants: Vec<&str> = match want {
        Value::String(t) => vec![t.as_str()],
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    if wants.is_empty() || wants.iter().any(|t| is_type(t, v)) {
        return None;
    }
    let wanted: Vec<String> = wants.iter().filter(|t| **t != "null").map(|t| a_type(t)).collect();
    let got = match v {
        Value::String(_) => "a string",
        Value::Number(_) => "a number",
        Value::Bool(_) => "a boolean",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
        Value::Null => "null",
    };
    let echo = match v {
        _ if crate::credentials::secret_name(name, product) => None,
        Value::Number(_) | Value::Bool(_) => Some(v.to_string()),
        Value::String(s) if s.len() <= ECHO_MAX && !s.chars().any(char::is_control) && crate::credentials::kind_in(s).is_none() => Some(v.to_string()),
        _ => None,
    };
    let echo = echo.map(|e| format!(": {e}")).unwrap_or_default();
    Some(format!("{name} must be {} (got {got}{echo})", wanted.join(" or ")))
}

/// An argument `tool` doesn't take, as both servers refuse it: what it takes, and the nearest name
/// when it's a slip, so the model fixes it in one go.
pub fn unknown_argument(tool: &str, given: &str, takes: &[&str]) -> String {
    let near = nearest(given, takes.iter().copied()).map(|n| format!(" (did you mean {n:?}?)")).unwrap_or_default();
    format!("{tool}: unknown argument {given:?}{near}; it takes {}", takes.join(", "))
}

/// The first argument in `args` its tool's closed `inputSchema` doesn't have ([`unknown_argument`]).
pub fn check_unknown(tool: &str, schema: &Value, args: &Value) -> Option<String> {
    let props = schema["properties"].as_object()?;
    let given = args.as_object()?.keys().find(|k| !props.contains_key(*k))?;
    let takes: Vec<&str> = props.keys().map(String::as_str).collect();
    Some(unknown_argument(tool, given, &takes))
}

/// The candidate closest to `word` by edit distance, when it's close enough to be a slip (a third
/// of the word's length, at least 2): "stauts" finds "status", "lmit" finds "limit".
pub fn nearest<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let long = word.chars().count();
    let most = (long / 3).max(2);
    // One whose length differs by more is further away than that: only the others are compared, and
    // a word far longer than every name isn't even read.
    let mut close = candidates.into_iter().filter(|c| c.chars().count().abs_diff(long) <= most).peekable();
    close.peek()?;
    let w: Vec<char> = word.to_lowercase().chars().collect();
    let distance = |b: &str| {
        let b: Vec<char> = b.to_lowercase().chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, a) in w.iter().enumerate() {
            let mut prev = row[0];
            row[0] = i + 1;
            for (j, c) in b.iter().enumerate() {
                let next = (prev + usize::from(a != c)).min(row[j] + 1).min(row[j + 1] + 1);
                prev = row[j + 1];
                row[j + 1] = next;
            }
        }
        row[b.len()]
    };
    close.map(|c| (distance(c), c)).filter(|(d, _)| *d <= most).min_by_key(|(d, c)| (*d, c.len())).map(|(_, c)| c)
}

/// The first argument in `args` whose type its tool's `inputSchema` doesn't allow
/// ([`wrong_type`]). Absent and null arguments are left to the tool (null is how a client leaves
/// one out).
pub fn check_types(schema: &Value, args: &Value, product: &str) -> Option<String> {
    let props = schema["properties"].as_object()?;
    let args = args.as_object()?;
    args.iter().filter(|(_, v)| !v.is_null()).find_map(|(k, v)| wrong_type(k, props.get(k)?.get("type")?, v, product))
}

/// The version a modern request names in its `_meta`, if it's one.
pub fn version(msg: &Value) -> Option<&str> {
    msg["params"]["_meta"][VERSION].as_str()
}

/// Whether a POST is of the modern revision: a message names a version in its `_meta`, or the
/// header names this one. Such a request is served by [`check`]'s rules, never a session's.
pub fn is_modern(h: &HeaderMap, messages: &[Value]) -> bool {
    messages.iter().any(|m| version(m).is_some()) || h.get("mcp-protocol-version").and_then(|v| v.to_str().ok()) == Some(MODERN)
}

/// A header's value, decoded from the `=?base64?…?=` form when it's in it (non-ASCII names).
pub fn header_value(h: &HeaderMap, name: &str) -> Option<String> {
    use base64::Engine;
    let v = h.get(name)?.to_str().ok()?;
    match v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        Some(b64) => String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64).ok()?).ok(),
        None => Some(v.to_string()),
    }
}

fn error(status: StatusCode, id: &Value, code: i64, message: String, data: Option<Value>) -> (StatusCode, Value) {
    let mut e = json!({ "code": code, "message": message });
    if let Some(d) = data {
        e["data"] = d;
    }
    (status, json!({ "jsonrpc": "2.0", "id": id, "error": e }))
}

/// The versions a server speaks: this one, then its handshake revisions (newest first).
pub fn supported<'a>(legacy: &[&'a str]) -> Vec<&'a str> {
    std::iter::once(MODERN).chain(legacy.iter().copied()).collect()
}

/// A version the server doesn't speak, as this revision answers it (with the ones it does).
pub fn unsupported(id: &Value, asked: &str, legacy: &[&str]) -> (StatusCode, Value) {
    error(StatusCode::BAD_REQUEST, id, UNSUPPORTED_VERSION, "Unsupported protocol version".into(), Some(json!({ "supported": supported(legacy), "requested": asked })))
}

/// Whether a modern request may be served: a version this server speaks, and HTTP headers that
/// say what the body says (`MCP-Protocol-Version`, `Mcp-Method`, and `Mcp-Name` for a call, a
/// read or a prompt), so a proxy routing on the headers and roll running the body agree. Otherwise
/// the HTTP status and JSON-RPC error to answer (with the request's id).
pub fn check(h: &HeaderMap, msg: &Value, legacy: &[&str]) -> Result<(), (StatusCode, Value)> {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let mismatch = |what: String| Err(error(StatusCode::BAD_REQUEST, &id, HEADER_MISMATCH, format!("Header mismatch: {what}"), None));
    let invalid = |what: &str| Err(error(StatusCode::BAD_REQUEST, &id, INVALID_PARAMS, format!("Invalid params: {what}"), None));
    let header = header_value(h, "mcp-protocol-version");
    // The header and the body disagreeing is a mismatch, whatever either says (SEP-2575); a body
    // with no version, or no `_meta`, is a malformed request, not an unknown version.
    let Some(asked) = version(msg) else {
        return invalid(&format!("a 2026-07-28 request carries its version in params._meta[{VERSION:?}]"));
    };
    if let Some(v) = &header
        && v != asked
    {
        return mismatch(format!("MCP-Protocol-Version {v:?} isn't the body's {asked:?}"));
    }
    if asked != MODERN {
        return Err(unsupported(&id, asked, legacy));
    }
    if !msg["params"]["_meta"][CAPABILITIES].is_object() {
        return invalid(&format!("a 2026-07-28 request declares what it can in params._meta[{CAPABILITIES:?}] (an object, empty if nothing)"));
    }
    if header.is_none() {
        return mismatch("MCP-Protocol-Version is missing".into());
    }
    let method = msg["method"].as_str().unwrap_or_default();
    // A notification (no id) may come without it: the TypeScript SDK sends `notifications/cancelled`
    // so, and there's no answer for a proxy to route.
    match header_value(h, "mcp-method") {
        Some(v) if v == method => {}
        Some(v) => return mismatch(format!("Mcp-Method {v:?} isn't the body's {method:?}")),
        None if msg.get("id").is_none() => {}
        None => return mismatch("Mcp-Method is missing".into()),
    }
    let named = match method {
        "tools/call" | "prompts/get" | "events/poll" | "events/stream" | "events/subscribe" | "events/unsubscribe" => msg["params"]["name"].as_str(),
        "resources/read" => msg["params"]["uri"].as_str(),
        // The tasks extension's methods name their task (SEP-2663, over Streamable HTTP).
        "tasks/get" | "tasks/update" | "tasks/cancel" => msg["params"]["taskId"].as_str(),
        _ => None,
    };
    if let Some(name) = named {
        match header_value(h, "mcp-name") {
            Some(v) if v == name => {}
            Some(v) => return mismatch(format!("Mcp-Name {v:?} isn't the body's {name:?}")),
            None => return mismatch("Mcp-Name is missing".into()),
        }
    }
    Ok(())
}

/// The answers to one request's messages, which are all kept until the last is there: a batch goes on until they take so much
/// together. What comes after that doesn't run, and says so ([`Answers::not_run`]).
pub struct Answers {
    most: usize,
    has: usize,
}

impl Answers {
    pub fn new(most: usize) -> Answers {
        Answers { most, has: 0 }
    }

    /// So much is left for those that come.
    pub fn left(&self) -> usize {
        self.most.saturating_sub(self.has)
    }

    /// So much was read for one that was too long to be given.
    pub fn spent(&mut self, n: usize) {
        self.has = self.has.saturating_add(n);
    }

    /// One more. About how much memory it takes.
    pub fn add(&mut self, answer: &Value) -> usize {
        let takes = weighs(answer);
        self.has += takes;
        takes
    }

    /// The answer to `msg`, if there is no room for its own any more. (A notification gets none, and does nothing.)
    pub fn not_run(&self, msg: &Value) -> Option<Value> {
        if self.has < self.most || msg.get("method").is_none() {
            return None;
        }
        let why = format!(
            "this didn't run: the answers to what comes before it in the batch take {} MiB together, the most for one request. Everything before the first message with this error ran. Send this one again in another request, with whatever else has this error",
            self.most >> 20
        );
        Some(json!({ "jsonrpc": "2.0", "id": msg.get("id")?, "error": { "code": -32000, "message": why, "data": { "code": "batch_full", "ran": false } } }))
    }
}

/// How much memory `v` takes, about.
fn weighs(v: &Value) -> usize {
    const VALUE: usize = size_of::<Value>();
    /// An object keeps its fields in nodes that have room for eleven, and are half full or more.
    const NODE: usize = 600;
    match v {
        Value::String(s) => VALUE + s.len(),
        Value::Array(a) => VALUE + a.iter().map(weighs).sum::<usize>(),
        Value::Object(o) => VALUE + NODE * o.len().div_ceil(6) + o.iter().map(|(k, v)| k.len() + weighs(v)).sum::<usize>(),
        _ => VALUE,
    }
}

/// A modern answer: every result says it's complete (unless it already says otherwise) and names
/// the server (`server`: its `name`, `title`, `version`, and on discovery its icons); a list says
/// how long it may be kept, for this caller only (a caller's tools are its own).
pub fn finish(method: &str, mut resp: Value, server: Value) -> Value {
    // A resource that isn't there is Invalid Params since this revision (SEP-2164); the handshake
    // revisions keep their -32002.
    if method == "resources/read" && resp["error"]["code"] == RESOURCE_NOT_FOUND_LEGACY {
        resp["error"]["code"] = json!(INVALID_PARAMS);
    }
    let Some(result) = resp.get_mut("result").and_then(Value::as_object_mut) else { return resp };
    result.entry("resultType").or_insert_with(|| json!("complete"));
    let meta = result.entry("_meta").or_insert_with(|| json!({}));
    if let Some(m) = meta.as_object_mut() {
        m.insert(SERVER_INFO.into(), server);
    }
    if matches!(method, "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list" | "resources/read" | "server/discover") {
        result.insert("ttlMs".into(), json!(LIST_TTL_MS));
        result.insert("cacheScope".into(), json!("private"));
    }
    resp
}

/// `server/discover`: the versions spoken, what the server offers, and how to use it.
pub fn discover(legacy: &[&str], capabilities: Value, instructions: Value) -> Value {
    json!({ "supportedVersions": supported(legacy), "capabilities": capabilities, "instructions": instructions })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request made for an MCP call stops when the call does (its client went away), as it did
    /// when it ran inside the call.
    #[tokio::test]
    async fn a_calls_request_ends_with_the_call() {
        struct Dropped(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.take().map(|tx| tx.send(()));
            }
        }
        let (started, on_start) = tokio::sync::oneshot::channel();
        let (ended, on_end) = tokio::sync::oneshot::channel();
        let once = Arc::new(std::sync::Mutex::new(Some((started, Dropped(Some(ended))))));
        let api = axum::Router::new().route(
            "/waits",
            axum::routing::get(move || async move {
                let (started, _held) = once.lock().unwrap().take().unwrap();
                let _ = started.send(());
                std::future::pending::<StatusCode>().await
            }),
        );
        let req = axum::http::Request::get("/waits").body(axum::body::Body::empty()).unwrap();
        let call = tokio::spawn(through_api(api, req));
        on_start.await.unwrap();
        call.abort();
        tokio::time::timeout(std::time::Duration::from_secs(10), on_end).await.expect("the request went on without its call").unwrap();
    }
}
