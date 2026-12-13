//! HTTP requests of watches: the `http` input and the `webhook` action (`HttpRequestTemplate`,
//! `HttpClient`).
//!
//! A request template is stored the way Elasticsearch stores it (a `url` split into scheme,
//! host, port, path and params; methods in lower case), printed with its secrets redacted,
//! rendered with the execution's mustache model, and sent.
//!
//! Its secrets ([`Slot`]) are the basic auth password, every header but a few that never carry
//! one ([`plain_header`]), the URL's path and params (webhook URLs of Slack, Teams, Discord and
//! PagerDuty carry their token in the path, and API keys ride in query strings), and a body whose
//! JSON names a credential at its top level ([`credential_body`]: PagerDuty's `routing_key`, a
//! `token`, a `password`). They are sealed bound to the cluster ([`crate::seal`]), so a branch's
//! copy of its parent's watches doesn't open them, and printed as `::es_redacted::`,
//! Elasticsearch's mark for a secret, by `GET _watcher/watch`, `_execute` and the watch records
//! kept in `.watcher-history-*`. A redacted value given back on an update keeps the stored one
//! only while the request still goes to the same scheme, host and port. A node without a key
//! refuses a password or a header named like a credential ([`credential_header`]), as before, and
//! keeps the rest as given, as Elasticsearch does.
//!
//! The URL is chosen by the tenant, so roll's rule for such URLs applies (AGENTS.md), through the
//! node's egress check ([`crate::egress`]): a client that resolves names to public addresses
//! only, never to one the node denies, refuses private and denied IP literals and `localhost`,
//! follows no redirects, uses no
//! proxy and reads at most `xpack.http.max_response_size` (10 MiB). The node setting
//! [`ALLOW_PRIVATE`] lifts the address check, for test clusters whose watches call the node
//! itself; it is off unless set.

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;

/// Lets watches reach private addresses (loopback, private ranges, `localhost`).
pub const ALLOW_PRIVATE: &str = "roll.watcher.allow_private_hosts";

pub const REDACTED: &str = "::es_redacted::";

const MAX_RESPONSE: usize = 10 * 1024 * 1024;

/// The longest a request may take to connect, and to read its answer, whatever a watch sets
/// (`connection_timeout`, `read_timeout`): together they're the request's whole deadline.
pub const MAX_CONNECT_MS: i64 = 30_000;
pub const MAX_READ_MS: i64 = 60_000;

fn parse_err(msg: impl Into<String>) -> EsError {
    EsError::new(400, "parse_exception", msg)
}

/// Parses a request template into its stored form (`HttpRequestTemplate.Parser`). `previous`:
/// the stored template this one replaces, whose password a redacted one keeps (only when the
/// caller allows it: an update with `if_seq_no`).
pub fn normalize(v: &Value, previous: Option<&Value>) -> EsResult<Map> {
    let Value::Obj(r) = v else { return Err(parse_err("could not parse http request template. expected an object")) };
    let mut scheme = None;
    let mut host = None;
    let mut port = None;
    let mut path = None;
    let mut params = Map::new();
    if let Some(u) = r.get("url") {
        let u = u.to_es_string();
        if u.is_empty() {
            return Err(parse_err("Configured URL is empty, please configure a valid URL"));
        }
        let url = reqwest::Url::parse(&u).ok().filter(|x| x.host_str().is_some_and(|h| !h.is_empty())).ok_or_else(|| parse_err(format!("Malformed URL [{u}]")))?;
        scheme = Some(url.scheme().to_string());
        host = url.host_str().map(str::to_string);
        port = url.port_or_known_default().map(i64::from);
        if !url.path().is_empty() {
            path = Some(Value::from(url.path()));
        }
        let keys: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        let mut m = Map::new();
        for (k, v) in keys {
            m.insert(k, Value::from(v));
        }
        params = crate::json::java_hash_map(m, 16);
    }
    let scheme = r.get("scheme").map(|s| s.to_es_string().to_ascii_lowercase()).or(scheme).unwrap_or_else(|| "http".into());
    if scheme != "http" && scheme != "https" {
        return Err(EsError::illegal_argument(format!("unsupported http scheme [{scheme}]")));
    }
    let host = r.get("host").map(Value::to_es_string).or(host).ok_or_else(|| parse_err("could not parse http request template. missing required [host] string field"))?;
    let port = r.get("port").and_then(Value::as_i64).or(port).ok_or_else(|| parse_err("could not parse http request template. missing required [port] numeric field"))?;
    let method = r.get("method").map(|m| m.to_es_string().to_ascii_lowercase()).unwrap_or_else(|| "get".into());
    if !matches!(method.as_str(), "get" | "post" | "put" | "delete" | "head") {
        return Err(EsError::illegal_argument(format!("unsupported http method [{}]", method.to_ascii_uppercase())));
    }
    let mut out = Map::new();
    out.insert("scheme".into(), scheme.into());
    out.insert("host".into(), host.into());
    out.insert("port".into(), port.into());
    out.insert("method".into(), method.into());
    if let Some(p) = r.get("path").cloned().or(path) {
        out.insert("path".into(), p);
    }
    if let Some(Value::Obj(p)) = r.get("params") {
        for (k, v) in p {
            params.insert(k.clone(), v.clone());
        }
    }
    out.insert("params".into(), Value::Obj(params));
    let headers = r.get("headers").cloned().unwrap_or_else(Value::object);
    // The host is the template's: a `Host` header would name another site on the same address,
    // where the template's secrets would go.
    if headers.as_object().is_some_and(|h| h.keys().any(|k| k.trim().eq_ignore_ascii_case("host"))) {
        return Err(parse_err("could not parse http request template. the [Host] header can't be set: [host] names the host"));
    }
    if let Some(bad) = headers.as_object().and_then(|h| h.keys().find(|k| reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err())) {
        return Err(parse_err(format!("could not parse http request template. [{bad}] isn't a valid HTTP header name")));
    }
    // A literal value with a line break can never be sent (a template renders at send time).
    if let Some((name, _)) = headers.as_object().and_then(|h| h.iter().find(|(_, v)| v.as_str().is_some_and(|t| t.contains(['\r', '\n', '\0'])))) {
        return Err(parse_err(format!("could not parse http request template. the value of header [{name}] isn't a valid HTTP header value")));
    }
    out.insert("headers".into(), headers);
    if let Some(a) = r.get("auth") {
        let user = a.pointer(&["basic", "username"]).map(Value::to_es_string);
        let pass = a.pointer(&["basic", "password"]).map(Value::to_es_string);
        let (Some(user), Some(pass)) = (user, pass) else { return Err(parse_err("could not parse http request template. unknown auth type")) };
        out.insert("auth".into(), obj! { "basic" => obj! { "username" => user, "password" => pass } });
    }
    for k in ["body", "proxy"] {
        if let Some(v) = r.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    for (k, out_k) in [("connection_timeout", "connection_timeout_in_millis"), ("read_timeout", "read_timeout_millis")] {
        match (r.get(out_k), r.get(k)) {
            (Some(v), _) => {
                out.insert(out_k.into(), v.clone());
            }
            (None, Some(v)) => {
                out.insert(out_k.into(), crate::units::TimeValue::parse(&v.to_es_string(), k)?.as_millis().into());
            }
            _ => {}
        }
    }
    // The stored secrets go only where they went: a template sent elsewhere needs them given
    // again, and so does one whose host is a template (it renders anywhere).
    let templated = out.get("host").is_some_and(|h| h.to_es_string().contains("{{"));
    let kept = previous.filter(|p| !templated && same_place(p, &out));
    let mut v = Value::Obj(out);
    each_secret(&mut v, &mut |slot, t| {
        // Only the cluster seals values: one given sealed would be opened when the watch runs.
        if crate::seal::is_sealed(t) {
            return Err(parse_err(format!("found a sealed value in {}", slot.field())));
        }
        if t == REDACTED {
            match kept.and_then(|p| secret_of(p, slot)) {
                Some(old) => *t = old.to_string(),
                None if slot == Slot::Password => return Err(parse_err("found redacted password in field [password]")),
                None => return Err(parse_err(format!("found a redacted value in {}", slot.field()))),
            }
        }
        Ok(())
    })?;
    let Value::Obj(out) = v else { unreachable!("an object stays one") };
    Ok(out)
}

/// Whether stored template `p` goes where `out` does: the same scheme, port and host (the host
/// compared as a URL would have it: lower case, punycode, no trailing dot, so the same place
/// spelled another way, `url` or `host`, is the same), the same method, the same path and params
/// (each given back redacted or unchanged), and exactly the stored header names. A kept secret never follows the request to
/// another endpoint of the same host.
fn same_place(p: &Value, out: &Map) -> bool {
    let host = |h: Option<&Value>| h.map(|h| canonical_host(&h.to_es_string()));
    let kept = |given: Option<&Value>, stored: Option<&Value>| given.is_some_and(|g| g.as_str() == Some(REDACTED)) || given == stored;
    let params = |v: Option<&Value>| v.and_then(Value::as_object).cloned().unwrap_or_default();
    let (given_params, stored_params) = (params(out.get("params")), params(p.get("params")));
    let params_kept = given_params.len() == stored_params.len() && given_params.iter().all(|(k, v)| stored_params.contains_key(k) && kept(Some(v), stored_params.get(k)));
    let names = |v: Option<&Value>| v.and_then(Value::as_object).map(|m| m.keys().cloned().collect::<std::collections::BTreeSet<_>>()).unwrap_or_default();
    let headers_kept = names(out.get("headers")) == names(p.get("headers"));
    p.get("scheme") == out.get("scheme")
        && p.get("port") == out.get("port")
        && host(p.get("host")) == host(out.get("host"))
        && p.get("method") == out.get("method")
        && kept(out.get("path"), p.get("path"))
        && params_kept
        && headers_kept
}

/// A host as a URL has it: lower case, international names in punycode, no trailing dot.
fn canonical_host(h: &str) -> String {
    let h = h.trim().trim_end_matches('.');
    match reqwest::Url::parse(&format!("http://{h}/")) {
        Ok(u) => u.host_str().unwrap_or(h).trim_end_matches('.').to_string(),
        Err(_) => h.to_ascii_lowercase(),
    }
}

/// A secret of a request template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot<'a> {
    /// `auth.basic.password`.
    Password,
    /// A header but a plain one ([`plain_header`]), by its name as given.
    Header(&'a str),
    /// The URL's path (`path`; none for an empty one or `/`).
    Path,
    /// A param's value (`params.<name>`).
    Param(&'a str),
    /// A body that names a credential ([`credential_body`]).
    Body,
}

impl Slot<'_> {
    /// Where the slot is, for messages.
    fn field(self) -> String {
        match self {
            Slot::Password => "field [password]".into(),
            Slot::Header(h) => format!("header [{h}]"),
            Slot::Path => "field [path]".into(),
            Slot::Param(p) => format!("field [params.{p}]"),
            Slot::Body => "field [body]".into(),
        }
    }

    /// What its value is sealed as (bound to the cluster by [`crate::seal::bind`]).
    fn kind(self) -> &'static str {
        match self {
            Slot::Password => PASSWORD,
            Slot::Header(_) => AUTH_HEADER,
            Slot::Path | Slot::Param(_) => URL,
            Slot::Body => BODY,
        }
    }

    /// Whether the slot is a declared credential: refused on a node without a key, as
    /// Elasticsearch's `encrypt_sensitive_data` would need one. The rest is kept as given there.
    fn credential(self) -> bool {
        match self {
            Slot::Password => true,
            Slot::Header(h) => credential_header(h),
            _ => false,
        }
    }
}

/// Whether a header never carries a secret, so it's stored and printed as given: `Content-Type`,
/// `Content-Length`, `Content-Encoding`, `Accept` and `Accept-*`, `User-Agent`, `Cache-Control`
/// and `If-*`. Every other header is sealed and redacted.
pub fn plain_header(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    matches!(n.as_str(), "content-type" | "content-length" | "content-encoding" | "accept" | "user-agent" | "cache-control") || n.starts_with("accept-") || n.starts_with("if-")
}

/// Whether a body names a credential: JSON whose top level has a key saying token, secret,
/// password, routing key (PagerDuty's integration key) or API key, in any case. Its text, sealed
/// or a branch's [`crate::seal::INHERITED`], counts too (its slot was decided when it was stored).
pub fn credential_body(text: &str) -> bool {
    if crate::seal::is_sealed(text) || text == crate::seal::INHERITED {
        return true;
    }
    let Ok(Some(Value::Obj(m))) = crate::json::parse(text.as_bytes()) else { return false };
    m.keys().any(|k| {
        let k = k.to_ascii_lowercase().replace('-', "_");
        ["token", "secret", "password", "routing_key", "api_key", "apikey"].iter().any(|w| k.contains(w))
    })
}

/// Whether a header carries a credential: `Authorization`, `Proxy-Authorization`, a cookie, or a
/// name that says auth, token, key, secret or session (`X-Api-Key`, `X-Auth-Token`, …), in any
/// case.
pub fn credential_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["auth", "token", "key", "secret", "cookie", "session"].iter().any(|w| n.contains(w))
}

/// The text of a value that is a text template: a string, or the `source` of a template object.
fn text_mut(v: &mut Value) -> Option<&mut String> {
    match v {
        Value::Str(s) => Some(s),
        Value::Obj(m) => match m.get_mut("source") {
            Some(Value::Str(s)) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

/// [`text_mut`] to read.
fn text(v: &Value) -> Option<&str> {
    match v {
        Value::Obj(m) => m.get("source").and_then(Value::as_str),
        other => other.as_str(),
    }
}

/// Calls `f` on each secret of a stored template ([`Slot`]) in place.
pub fn each_secret(v: &mut Value, f: &mut dyn FnMut(Slot<'_>, &mut String) -> EsResult<()>) -> EsResult<()> {
    let Value::Obj(m) = v else { return Ok(()) };
    if let Some(Value::Str(p)) = m.get_mut("auth").and_then(|a| a.as_object_mut()).and_then(|a| a.get_mut("basic")).and_then(|b| b.as_object_mut()).and_then(|b| b.get_mut("password")) {
        f(Slot::Password, p)?;
    }
    if let Some(Value::Obj(h)) = m.get_mut("headers") {
        for (k, val) in h.iter_mut() {
            if !plain_header(k)
                && let Some(t) = text_mut(val)
            {
                f(Slot::Header(k), t)?;
            }
        }
    }
    if let Some(t) = m.get_mut("body").and_then(text_mut).filter(|t| credential_body(t)) {
        f(Slot::Body, t)?;
    }
    if let Some(t) = m.get_mut("path").and_then(text_mut).filter(|t| !t.is_empty() && t.as_str() != "/") {
        f(Slot::Path, t)?;
    }
    if let Some(Value::Obj(p)) = m.get_mut("params") {
        for (k, val) in p.iter_mut() {
            if let Some(t) = text_mut(val) {
                f(Slot::Param(k), t)?;
            }
        }
    }
    Ok(())
}

/// The value of `slot` in a stored template.
fn secret_of<'a>(v: &'a Value, slot: Slot<'_>) -> Option<&'a str> {
    match slot {
        Slot::Password => v.pointer(&["auth", "basic", "password"]).and_then(Value::as_str),
        Slot::Header(name) => v.get("headers").and_then(Value::as_object)?.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).and_then(|(_, x)| text(x)),
        Slot::Path => v.get("path").and_then(text),
        Slot::Param(name) => v.get("params").and_then(|p| p.get(name)).and_then(text),
        Slot::Body => v.get("body").and_then(text),
    }
}

/// Kinds of sealed values ([`crate::seal`]), bound to the cluster ([`crate::seal::bind`]).
const PASSWORD: &str = "watch password";
#[cfg(test)]
pub(crate) const PASSWORD_KIND: &str = PASSWORD;
/// Every sealed header's (the name is `Authorization`'s, sealed first).
const AUTH_HEADER: &str = "watch authorization header";
const URL: &str = "watch url";
const BODY: &str = "watch body";

/// A stored template with its secrets settled ([`crate::seal::settle`]): sealed under this
/// node's key and bound to this cluster, those sealed before the binding sealed again; or, in a
/// watch the branch `inherited` from its parent, every one `copied` from it replaced with
/// [`crate::seal::INHERITED`] ([`crate::seal::seal_leftovers`]).
pub fn rebind(cluster: &Cluster, stored: &Value, sealer: &crate::seal::Sealer, inherited: bool, copied: &dyn Fn(&str) -> bool) -> Value {
    let mut v = stored.clone();
    let _ = each_secret(&mut v, &mut |slot, t| {
        *t = crate::seal::settle(sealer, inherited, copied, slot.kind(), &crate::seal::bind(cluster, slot.kind()), t);
        Ok(())
    });
    v
}

/// A stored template with each of its secrets as `f` leaves it, given what it's sealed as (a
/// reseal, [`crate::seal::reseal_cluster`]).
pub fn reseal(cluster: &Cluster, stored: &Value, f: &dyn Fn(&str, &mut String)) -> Value {
    let mut v = stored.clone();
    let _ = each_secret(&mut v, &mut |slot, t| {
        f(&crate::seal::bind(cluster, slot.kind()), t);
        Ok(())
    });
    v
}

/// A stored template with none of its secrets ([`crate::seal::INHERITED`] in their place): a
/// branch's copy of its parent's ([`crate::branch::mark_inherited`]).
pub fn inherited(stored: &Value) -> Value {
    let mut v = stored.clone();
    let _ = each_secret(&mut v, &mut |_, t| {
        *t = crate::seal::INHERITED.to_string();
        Ok(())
    });
    v
}

/// A normalized template as the cluster stores it: its secrets sealed ([`crate::seal`]; a
/// password or credential header refused in the clear on a node without a key, a URL kept as
/// given there). A value that looks sealed is kept only when `trusted` says it's the cluster's own
/// (the stored watch's, kept by an update); any other is sealed as given, so a client can't plant a
/// sealed value copied from elsewhere for the node to open and send to its URL.
pub fn seal(cluster: &Cluster, stored: &Value, trusted: &dyn Fn(&str) -> bool) -> EsResult<Value> {
    let mut v = stored.clone();
    each_secret(&mut v, &mut |slot, t| {
        if crate::seal::is_sealed(t) && trusted(t) {
            return Ok(());
        }
        if slot.credential() || cluster.config.sealer.is_some() {
            *t = crate::seal::seal_given(cluster, &crate::seal::bind(cluster, slot.kind()), t)?;
        }
        Ok(())
    })?;
    Ok(v)
}

/// A stored template as it is printed: every secret ([`Slot`]) redacted.
pub fn redact(stored: &Value) -> Value {
    let mut v = stored.clone();
    if let Some(Value::Obj(a)) = v.as_object_mut().and_then(|m| m.get_mut("auth")).and_then(|a| a.as_object_mut()).and_then(|a| a.get_mut("basic")) {
        a.insert("password".into(), REDACTED.into());
    }
    let _ = each_secret(&mut v, &mut |_, t| {
        *t = REDACTED.to_string();
        Ok(())
    });
    v
}

/// A request ready to send (its secrets in the clear: `Debug` prints them redacted).
#[derive(Clone)]
pub struct Request {
    pub scheme: String,
    pub host: String,
    pub port: i64,
    pub method: String,
    pub path: String,
    pub params: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub auth: Option<(String, String)>,
    pub body: Option<String>,
    pub connect_timeout_ms: i64,
    pub read_timeout_ms: i64,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_record().to_json())
    }
}

/// Renders a stored template with the execution model (`render`: one text template). Its
/// sealed secrets ([`Slot`]) are opened first: a value that only renders to sealed text (from the
/// payload) is sent as it is, never opened. A secret a branch didn't get from its parent is an
/// error ([`crate::seal::inherited`]), before anything is sent.
pub fn render(cluster: &Cluster, stored: &Map, render: &dyn Fn(&Value) -> EsResult<(String, bool)>) -> EsResult<Request> {
    let mut opened = Value::Obj(stored.clone());
    each_secret(&mut opened, &mut |slot, t| {
        *t = crate::seal::open(cluster, &crate::seal::bind(cluster, slot.kind()), t)?;
        Ok(())
    })?;
    let Value::Obj(stored) = &opened else { unreachable!("an object stays one") };
    let text = |k: &str| -> EsResult<Option<String>> { stored.get(k).map(|v| render(v).map(|r| r.0)).transpose() };
    let mut headers = Vec::new();
    for (k, v) in stored.get("headers").and_then(Value::as_object).into_iter().flatten() {
        headers.push((k.clone(), render(v)?.0));
    }
    let mut params = Vec::new();
    for (k, v) in stored.get("params").and_then(Value::as_object).into_iter().flatten() {
        params.push((k.clone(), render(v)?.0));
    }
    let body = match stored.get("body") {
        None => None,
        Some(b) => {
            let (s, json) = render(b)?;
            // A template whose source is JSON renders JSON, and says so.
            if json && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                headers.push(("Content-Type".into(), "application/json;charset=utf-8".into()));
            }
            Some(s)
        }
    };
    let auth = stored.get("auth").and_then(|a| a.get("basic")).map(|b| (b.get("username").map(Value::to_es_string).unwrap_or_default(), b.get("password").map(Value::to_es_string).unwrap_or_default()));
    Ok(Request {
        scheme: stored.get("scheme").map(Value::to_es_string).unwrap_or_else(|| "http".into()),
        host: text("host")?.unwrap_or_default(),
        port: stored.get("port").and_then(Value::as_i64).unwrap_or(80),
        method: stored.get("method").map(Value::to_es_string).unwrap_or_else(|| "get".into()),
        path: text("path")?.unwrap_or_default(),
        params,
        headers,
        auth,
        body,
        // A watch's own timeouts, held under roll's ceilings: Elasticsearch takes any.
        connect_timeout_ms: stored.get("connection_timeout_in_millis").and_then(Value::as_i64).unwrap_or(10_000).clamp(1, MAX_CONNECT_MS),
        read_timeout_ms: stored.get("read_timeout_millis").and_then(Value::as_i64).unwrap_or(10_000).clamp(1, MAX_READ_MS),
    })
}

impl Request {
    /// The request as a watch record prints it (`HttpRequest.toXContent`): `_execute` answers and
    /// the records kept in `.watcher-history-*`, which a branch's copy holds as index data, so
    /// every secret ([`Slot`]) is redacted, the path and params too (a webhook's token).
    pub fn to_record(&self) -> Value {
        let mut m = Map::new();
        m.insert("host".into(), self.host.clone().into());
        m.insert("port".into(), self.port.into());
        m.insert("scheme".into(), self.scheme.clone().into());
        m.insert("method".into(), self.method.clone().into());
        if !self.path.is_empty() {
            m.insert("path".into(), if self.path == "/" { "/".into() } else { REDACTED.into() });
        }
        if !self.params.is_empty() {
            m.insert("params".into(), Value::Obj(self.params.iter().map(|(k, _)| (k.clone(), Value::from(REDACTED))).collect()));
        }
        if !self.headers.is_empty() {
            m.insert(
                "headers".into(),
                Value::Obj(self.headers.iter().map(|(k, v)| (k.clone(), Value::from(if plain_header(k) { v.clone() } else { REDACTED.to_string() }))).collect()),
            );
        }
        if let Some((u, _)) = &self.auth {
            m.insert("auth".into(), obj! { "basic" => obj! { "username" => u.clone(), "password" => REDACTED } });
        }
        if let Some(b) = &self.body {
            m.insert("body".into(), if credential_body(b) { REDACTED.to_string() } else { b.clone() }.into());
        }
        Value::Obj(m)
    }

    /// The URL without its secrets, for messages: scheme, host and port.
    fn shown_url(&self) -> String {
        format!("{}://{}:{}/{REDACTED}", self.scheme, self.host, self.port)
    }

    /// The URL: the path with characters a URL can't hold escaped (an already escaped `%xx`
    /// stays), params form-encoded.
    fn url(&self) -> String {
        let mut path = String::new();
        for c in self.path.chars() {
            if c.is_ascii_alphanumeric() || "/-._~!$&'()*+,;=:@%".contains(c) {
                path.push(c);
            } else {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    path.push_str(&format!("%{b:02X}"));
                }
            }
        }
        if !path.starts_with('/') {
            path.insert(0, '/');
        }
        let mut url = format!("{}://{}:{}{path}", self.scheme, self.host, self.port);
        if !self.params.is_empty() {
            url.push('?');
            let q: Vec<String> = self.params.iter().map(|(k, v)| format!("{}={}", form(k), form(v))).collect();
            url.push_str(&q.join("&"));
        }
        url
    }
}

fn form(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b' ' => out.push('+'),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A response.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    /// Header names in lower case, each with its values.
    pub headers: Vec<(String, Vec<String>)>,
    pub body: String,
}

impl Response {
    pub fn headers_value(&self) -> Value {
        let m: Map = self.headers.iter().map(|(k, v)| (k.clone(), Value::Arr(v.iter().map(|x| Value::from(x.clone())).collect()))).collect();
        Value::Obj(crate::json::java_hash_map(m, 16))
    }

    /// The response as a webhook result prints it.
    pub fn to_record(&self) -> Value {
        let mut m = Map::new();
        m.insert("status".into(), i64::from(self.status).into());
        if !self.headers.is_empty() {
            m.insert("headers".into(), self.headers_value());
        }
        if !self.body.is_empty() {
            m.insert("body".into(), self.body.clone().into());
        }
        Value::Obj(m)
    }

    /// Its content type is JSON.
    pub fn is_json(&self) -> bool {
        self.headers.iter().any(|(k, v)| k == "content-type" && v.iter().any(|x| x.contains("json")))
    }
}

fn connect_error(e: &reqwest::Error, host: &str, port: i64) -> EsError {
    if e.is_timeout() {
        return EsError::java(500, "socket_timeout_exception", "Read timed out");
    }
    let detail = {
        let mut s = e.to_string();
        let mut src = std::error::Error::source(e);
        while let Some(x) = src {
            s = x.to_string();
            src = x.source();
        }
        s
    };
    EsError::java(500, "http_host_connect_exception", format!("Connect to {host}:{port} failed: {detail}")).caused_by(EsError::java(500, "connect_exception", detail))
}

/// Sends a request.
pub async fn send(cluster: &Cluster, req: &Request) -> EsResult<Response> {
    send_with(cluster, req, ALLOW_PRIVATE, "watches").await
}

/// Sends a request of a feature whose node setting `allow_private` lifts the address check
/// (`who` names the feature in the refusal): watches, notification channels.
pub async fn send_with(cluster: &Cluster, req: &Request, allow_private: &str, who: &str) -> EsResult<Response> {
    let egress = crate::egress::Egress::of_cluster(cluster, allow_private);
    let url = req.url();
    let parsed = reqwest::Url::parse(&url).map_err(|_| EsError::illegal_argument(format!("Malformed URL [{}]", req.shown_url())))?;
    match egress.check_url_now(&parsed).await {
        Err(crate::egress::Refused::Private(_)) => return Err(EsError::illegal_argument(format!("host [{}] is a private address, which {who} may not connect to unless [{allow_private}] is set", req.host))),
        Err(e) => return Err(EsError::illegal_argument(format!("host [{}]: {e}", req.host))),
        Ok(()) => {}
    }
    let b = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_millis(req.connect_timeout_ms.max(1) as u64))
        .read_timeout(std::time::Duration::from_millis(req.read_timeout_ms.max(1) as u64))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(egress.resolver());
    let client = b.build().map_err(|e| EsError::illegal_state(e.to_string()))?;
    let method = reqwest::Method::from_bytes(req.method.to_ascii_uppercase().as_bytes()).map_err(|_| EsError::illegal_argument(format!("unsupported http method [{}]", req.method)))?;
    let mut rb = client.request(method, parsed).header("Accept-Charset", "UTF-8");
    for (k, v) in &req.headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    if let Some((u, p)) = &req.auth {
        rb = rb.basic_auth(u, Some(p));
    }
    if let Some(body) = &req.body {
        if !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            rb = rb.header("Content-Type", "application/json;charset=utf-8");
        }
        rb = rb.body(body.clone());
    }
    // The whole exchange is bounded too, not each read: a server answering a byte at a time
    // never trips a read timeout, and would hold the run (a watch's, a monitor's) for as long as
    // it liked. Its limit is the request's connect and read timeouts together.
    let ms = req.connect_timeout_ms.clamp(1, MAX_CONNECT_MS).saturating_add(req.read_timeout_ms.clamp(1, MAX_READ_MS));
    let total = std::time::Duration::from_millis(ms as u64);
    let timed_out = || EsError::java(500, "socket_timeout_exception", format!("the request to {}:{} took longer than {} ms", req.host, req.port, total.as_millis()));
    tokio::time::timeout(total, exchange(rb, req)).await.map_err(|_| timed_out())?
}

/// Sends a built request and reads its response, at most [`MAX_RESPONSE`] bytes of body.
async fn exchange(rb: reqwest::RequestBuilder, req: &Request) -> EsResult<Response> {
    let mut resp = rb.send().await.map_err(|e| connect_error(&e, &req.host, req.port))?;
    let status = resp.status().as_u16();
    let mut headers: Vec<(String, Vec<String>)> = Vec::new();
    for (k, v) in resp.headers() {
        let k = k.as_str().to_ascii_lowercase();
        let v = String::from_utf8_lossy(v.as_bytes()).into_owned();
        match headers.iter_mut().find(|(n, _)| *n == k) {
            Some((_, vals)) => vals.push(v),
            None => headers.push((k, vec![v])),
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| connect_error(&e, &req.host, req.port))? {
        if body.len() + chunk.len() > MAX_RESPONSE {
            return Err(EsError::illegal_state(format!("Maximum limit of [{MAX_RESPONSE}] bytes reached")));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Response { status, headers, body: String::from_utf8_lossy(&body).into_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_redaction() {
        let t = normalize(&obj! { "url" => "http://h.example/p?a=b", "auth" => obj! { "basic" => obj! { "username" => "u", "password" => "s" } } }, None).unwrap();
        assert_eq!(t.get("port"), Some(&Value::from(80)));
        assert_eq!(t.get("path"), Some(&Value::from("/p")));
        assert_eq!(redact(&Value::Obj(t.clone())).pointer(&["auth", "basic", "password"]), Some(&Value::from(REDACTED)));
        let e = normalize(&obj! { "url" => "" }, None).unwrap_err();
        assert_eq!(e.reason(), "Configured URL is empty, please configure a valid URL");
        assert_eq!(normalize(&obj! { "url" => "https://" }, None).unwrap_err().reason(), "Malformed URL [https://]");
        let again = |url: &str| obj! { "url" => url, "auth" => obj! { "basic" => obj! { "username" => "u", "password" => REDACTED } } };
        assert_eq!(normalize(&again("http://h.example/q"), None).unwrap_err().reason(), "found redacted password in field [password]");
        let kept = normalize(&again("http://h.example/p?a=b"), Some(&Value::Obj(t.clone()))).unwrap();
        assert_eq!(kept.get("auth").and_then(|a| a.pointer(&["basic", "password"])), Some(&Value::from("s")));
        // A redacted password doesn't follow the request to another host, port or scheme, nor
        // to another path, params or method on the same host.
        // Nor with a header added beside it, and a template never sets `Host`.
        let mut added = again("http://h.example/p?a=b");
        if let Value::Obj(m) = &mut added {
            m.insert("headers".into(), obj! { "X-HTTP-Method-Override" => "DELETE" });
        }
        assert_eq!(normalize(&added, Some(&Value::Obj(t.clone()))).unwrap_err().reason(), "found redacted password in field [password]");
        assert!(normalize(&obj! { "url" => "http://h.example/p", "headers" => obj! { "host" => "attacker.example" } }, None).unwrap_err().reason().contains("[Host]"));
        for moved in ["http://attacker.example/p?a=b", "http://h.example:8080/p?a=b", "https://h.example/p?a=b", "http://h.example/q", "http://h.example/p?a=c"] {
            assert_eq!(normalize(&again(moved), Some(&Value::Obj(t.clone()))).unwrap_err().reason(), "found redacted password in field [password]", "{moved}");
        }
        // A templated host renders wherever the payload says, even unchanged.
        let tpl = |password: &str| obj! { "host" => "{{ctx.metadata.h}}.example", "port" => 80, "auth" => obj! { "basic" => obj! { "username" => "u", "password" => password } } };
        let stored = normalize(&tpl("s"), None).unwrap();
        let e = normalize(&tpl(REDACTED), Some(&Value::Obj(stored)));
        assert_eq!(e.unwrap_err().reason(), "found redacted password in field [password]");
        let r = Request {
            scheme: "http".into(),
            host: "h".into(),
            port: 9,
            method: "put".into(),
            path: "/a b/%3Cx%3E".into(),
            params: vec![("q".into(), "a b".into())],
            headers: vec![],
            auth: None,
            body: None,
            connect_timeout_ms: 1,
            read_timeout_ms: 1,
        };
        assert_eq!(r.url(), "http://h:9/a%20b/%3Cx%3E?q=a+b");
    }
}
