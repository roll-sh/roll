//! OTLP/HTTP export's shared parts: roll-access's audit sinks of kind `otlp` and roll search's
//! per-cluster exports (search-control's `exports`) send with these, so a collector's URL, its
//! headers and its answers follow one set of rules wherever roll pushes OTLP. Both build OTLP's
//! JSON (`application/json`); a search export's target may ask for OTLP's protobuf instead
//! ([`Encoding`], [`proto`]), written from that same JSON.
//!
//! - [`check_url`]: https (plain http only where private addresses are allowed: local
//!   development), a host, at most [`URL_MAX`] bytes, and never a private address written as one.
//!   A name that resolves to one is refused when sent: the client handed to [`post`] resolves
//!   through `roll_net::PublicOnly` and follows no redirects.
//! - [`Headers`]: a collector's own headers (its key): names HTTP tokens (lowercased), values
//!   plain text, none roll sets itself, at most [`HEADERS_MAX`] and [`HEADER_BYTES_MAX`]. Errors
//!   name a header, never a value; `Debug` shows names only; [`Headers::redact`] takes their
//!   values out of anything a collector answered before roll shows it. Callers seal
//!   [`Headers::sealed_text`] with their own key, bound to the row it belongs to.
//! - [`post`]: the status, `Retry-After` as sent, and at most [`ANSWER_MAX`] of the body; an error
//!   names the host only (a URL's path or query may hold the collector's token).
//! - [`outcome`]: a batch taken whole, taken in part (OTLP's `partialSuccess`: never sent again,
//!   since that would duplicate what was taken and still not take the rest), or held, with how
//!   long a 429 or 503 asked roll to wait (at most [`RETRY_AFTER_MAX_MS`]) and the collector's
//!   own words (its `google.rpc.Status` message, short, plain text). [`outcome_as`] reads the
//!   answer to a protobuf batch, which a collector writes in protobuf too.

use serde_json::{Value, json};
use std::collections::BTreeMap;

pub mod proto;

/// The longest URL roll sends to.
pub const URL_MAX: usize = 2048;
/// A collector's headers: how many, and their bytes all told (names and values).
pub const HEADERS_MAX: usize = 8;
pub const HEADER_BYTES_MAX: usize = 8 << 10;
/// What [`post`] reads of an answer.
pub const ANSWER_MAX: usize = 64 << 10;
/// The longest a collector's `Retry-After` holds roll back.
pub const RETRY_AFTER_MAX_MS: i64 = 6 * 3_600_000;

/// Whether `url` may be sent to (see the module docs); `what` names it in errors ("a sink").
pub fn check_url(url: &str, allow_private: bool, what: &str) -> Result<url::Url, String> {
    if url.len() > URL_MAX {
        return Err(format!("{what}'s URL is over {URL_MAX} bytes"));
    }
    let u = url::Url::parse(url).map_err(|_| format!("{what} isn't a URL"))?;
    let ok_scheme = u.scheme() == "https" || (allow_private && u.scheme() == "http");
    if !ok_scheme || u.host_str().is_none_or(str::is_empty) {
        return Err(format!("{what} is an https URL"));
    }
    if !allow_private && roll_net::literal_private_host(&u) {
        return Err(format!("{what} is on a public address"));
    }
    Ok(u)
}

/// A URL's host, for logs and errors (never its path or query: they may hold a token).
pub fn host(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
}

/// A collector's headers, checked ([`Headers::check`]).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Headers(Vec<(String, String)>);

impl std::fmt::Debug for Headers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter().map(|(n, _)| n)).finish()
    }
}

impl Headers {
    /// Checks `given` (see the module docs). Errors name a header, never a value.
    pub fn check(given: &BTreeMap<String, String>) -> Result<Headers, String> {
        if given.len() > HEADERS_MAX {
            return Err(format!("at most {HEADERS_MAX} headers"));
        }
        let mut out: Vec<(String, String)> = Vec::new();
        let mut bytes = 0;
        for (name, value) in given {
            let name = name.trim().to_ascii_lowercase();
            let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
            if name.is_empty() || name.len() > 64 || !name.bytes().all(token) {
                return Err("a header's name is an HTTP token of at most 64 characters".into());
            }
            if matches!(name.as_str(), "host" | "content-type" | "content-length" | "content-encoding" | "transfer-encoding" | "connection" | "keep-alive" | "te" | "trailer" | "upgrade" | "expect" | "proxy-authorization") {
                return Err(format!("roll sets {name} itself"));
            }
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|b| b == b'\t' || (0x20..0x7f).contains(&b)) {
                return Err(format!("header {name}'s value is empty or isn't plain text"));
            }
            if out.iter().any(|(n, _)| *n == name) {
                return Err(format!("header {name} is given twice"));
            }
            bytes += name.len() + value.len();
            out.push((name, value.to_string()));
        }
        if bytes > HEADER_BYTES_MAX {
            return Err(format!("the headers are over {} KiB", HEADER_BYTES_MAX >> 10));
        }
        Ok(Headers(out))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn names(&self) -> Vec<String> {
        self.0.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }

    /// What a caller seals (JSON `[[name, value], …]`).
    pub fn sealed_text(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_default()
    }

    /// Headers from what [`Headers::sealed_text`] gave, once opened.
    pub fn from_opened(plain: &str) -> Result<Headers, String> {
        serde_json::from_str::<Vec<(String, String)>>(plain).map(Headers).map_err(|_| "the collector's headers don't open".to_string())
    }

    /// `text` with every header value of at least 4 characters taken out, as sent and with its
    /// whitespace runs made single spaces, a credential echoed without its scheme (`Bearer …`'s
    /// token), and a `Basic` credential decoded (`user:secret`, and the secret alone): a collector
    /// may echo what it was sent. Run on a collector's whole text, before anything cuts it
    /// ([`outcome`] does), so no part of a value is left.
    pub fn redact(&self, text: &str) -> String {
        use base64::Engine as _;
        let mut out = text.to_string();
        for (_, v) in &self.0 {
            let single = v.split_whitespace().collect::<Vec<_>>().join(" ");
            let rest = v.split_once(' ').map(|(_, rest)| rest.trim());
            let decoded = v
                .split_once(' ')
                .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
                .and_then(|(_, b64)| base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok())
                .and_then(|d| String::from_utf8(d).ok())
                .unwrap_or_default();
            let mut forms = vec![v.as_str(), single.as_str(), decoded.as_str()];
            forms.extend(rest);
            forms.extend(decoded.split_once(':').map(|(_, secret)| secret));
            // Longest first, so a form inside another doesn't leave the rest of the longer one.
            forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
            for f in forms.into_iter().filter(|f| f.len() >= 4) {
                out = out.replace(f, "[redacted]");
            }
        }
        out
    }
}

/// A collector's answer ([`post`]).
pub struct Answered {
    pub status: u16,
    /// `Retry-After` as sent (at most 64 characters).
    pub retry_after: Option<String>,
    /// At most [`ANSWER_MAX`].
    pub body: Vec<u8>,
}

/// POSTs `body` to `url` with `headers` through `client` (which the caller built with
/// `roll_net::PublicOnly` and no redirects), answering whatever the status. `Err` only when
/// nothing answered, naming the host and never the URL.
pub async fn post(client: &reqwest::Client, url: &str, headers: &[(String, String)], body: Vec<u8>) -> Result<Answered, String> {
    let host = host(url);
    let mut req = client.post(url).body(body);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let mut resp = req.send().await.map_err(|e| format!("{host}: {}", why(&e.without_url())))?;
    let status = resp.status().as_u16();
    let retry_after = resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).map(|v| v.chars().take(64).collect());
    let mut body = Vec::new();
    while body.len() < ANSWER_MAX {
        match resp.chunk().await {
            Ok(Some(c)) => body.extend_from_slice(&c[..c.len().min(ANSWER_MAX - body.len())]),
            _ => break,
        }
    }
    Ok(Answered { status, retry_after, body })
}

/// Why a send failed: reqwest's words, and a private address (the guard's refusal,
/// [`roll_net::PrivateAddress`]) said plainly.
fn why(e: &reqwest::Error) -> String {
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(e);
    while let Some(c) = src {
        if c.downcast_ref::<roll_net::PrivateAddress>().is_some() {
            return "a private address: not sent".into();
        }
        src = c.source();
    }
    if e.is_timeout() { "timed out".into() } else { e.to_string() }
}

/// What an OTLP batch carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Logs,
    Metrics,
}

impl Signal {
    /// The path OTLP/HTTP gives the signal under a collector's base URL.
    pub fn path(self) -> &'static str {
        match self {
            Signal::Logs => "/v1/logs",
            Signal::Metrics => "/v1/metrics",
        }
    }

    fn rejected_field(self) -> &'static str {
        match self {
            Signal::Logs => "rejectedLogRecords",
            Signal::Metrics => "rejectedDataPoints",
        }
    }

    fn records(self) -> &'static str {
        match self {
            Signal::Logs => "log records",
            Signal::Metrics => "data points",
        }
    }
}

/// How a batch is written for a collector: OTLP's JSON (what every collector roll sent to before
/// encodings takes), or OTLP's protobuf, for an intake that takes only that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    #[default]
    Json,
    Protobuf,
}

impl Encoding {
    pub const ALL: [Encoding; 2] = [Encoding::Json, Encoding::Protobuf];

    /// Its name in an API (`json`, `protobuf`).
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Json => "json",
            Encoding::Protobuf => "protobuf",
        }
    }

    pub fn parse(name: &str) -> Option<Encoding> {
        Encoding::ALL.into_iter().find(|e| e.name() == name)
    }

    /// The `Content-Type` a batch goes with.
    pub fn content_type(self) -> &'static str {
        match self {
            Encoding::Json => "application/json",
            Encoding::Protobuf => "application/x-protobuf",
        }
    }

    /// `body` (`signal`'s export request in OTLP's JSON) as the bytes to send: its JSON text, or
    /// its protobuf message ([`proto::encode`]: `Err` names a field with no protobuf row, never
    /// a value).
    pub fn encode(self, signal: Signal, body: &Value) -> Result<Vec<u8>, String> {
        match self {
            Encoding::Json => serde_json::to_vec(body).map_err(|e| e.to_string()),
            Encoding::Protobuf => proto::encode(signal, body),
        }
    }
}

/// A collector's base URL (`OTEL_EXPORTER_OTLP_ENDPOINT`'s sense) with the signal's path added
/// to its path (a query stays where it is).
pub fn endpoint(base: &str, signal: Signal) -> String {
    match url::Url::parse(base) {
        Ok(mut u) => {
            let path = format!("{}{}", u.path().trim_end_matches('/'), signal.path());
            u.set_path(&path);
            u.to_string()
        }
        Err(_) => format!("{}{}", base.trim_end_matches('/'), signal.path()),
    }
}

/// What became of a batch ([`outcome`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Taken; with how many records the collector rejected and why, when it took it in part.
    Taken(Option<(i64, String)>),
    /// Held: why, and how long the collector asked roll to wait (ms).
    Held(String, Option<i64>),
}

/// What `sent` means for a batch of `records` (`otlp`: the signal and how many records; `None`
/// for a receiver that isn't a collector, whose body roll doesn't read). Any status other than
/// 2xx holds the batch; a 429 or 503 waits as long as its `Retry-After` says. What it says is
/// the collector's words with `headers`' values taken out of the whole text before it's cut
/// ([`WORDS_MAX`]), so no part of a key the collector echoed is shown.
pub fn outcome(sent: Result<Answered, String>, otlp: Option<(Signal, usize)>, host: &str, now_ms: i64, headers: &Headers) -> Outcome {
    outcome_as(sent, otlp, host, now_ms, headers, Encoding::Json)
}

/// [`outcome`] for a batch sent as `encoding`. A collector answers a protobuf batch in protobuf
/// (`Export*ServiceResponse`, `google.rpc.Status`); an intake that answers one in JSON or plain
/// words all the same (a body that is a JSON object, or isn't a protobuf status) is read as a
/// JSON batch's answer is.
pub fn outcome_as(sent: Result<Answered, String>, otlp: Option<(Signal, usize)>, host: &str, now_ms: i64, headers: &Headers, encoding: Encoding) -> Outcome {
    let binary = |body: &[u8]| encoding == Encoding::Protobuf && !serde_json::from_slice::<Value>(body).is_ok_and(|v| v.is_object());
    let a = match sent {
        Ok(a) => a,
        Err(why) => return Outcome::Held(headers.redact(&why), None),
    };
    if (200..300).contains(&a.status) {
        let Some((signal, records)) = otlp else { return Outcome::Taken(None) };
        let (n, why) = if binary(&a.body) { proto::partial(&a.body) } else { rejected(&a.body, signal) };
        // A collector's count is its own word: never under none, never over what it was sent, so
        // nothing a caller adds it to can be driven past its range.
        let n = n.clamp(0, i64::try_from(records).unwrap_or(i64::MAX));
        return Outcome::Taken(match (n, why) {
            (0, _) => None,
            (n, why) => Some((n, format!("{host} rejected {n} of {records} {}{}", signal.records(), why.and_then(|w| words(&w, headers)).map(|w| format!(": {w}")).unwrap_or_default()))),
        });
    }
    let status = reqwest::StatusCode::from_u16(a.status).map_or_else(|_| a.status.to_string(), |s| s.to_string());
    // A protobuf status says what its `message` says, or nothing: its other fields (`details`)
    // aren't words. A body that isn't one is read as a JSON batch's answer is.
    let status_said = |body: &[u8]| Some(body).filter(|b| binary(b)).and_then(proto::status_message).unwrap_or_else(|| collector_message(body));
    let said = otlp.and_then(|_| status_said(&a.body)).and_then(|m| words(&m, headers)).map(|m| format!(": {m}")).unwrap_or_default();
    let wait = matches!(a.status, 429 | 503).then(|| a.retry_after.as_deref().and_then(|r| retry_after_ms(r, now_ms))).flatten();
    Outcome::Held(format!("{host} answered {status}{said}"), wait)
}

/// How much of a collector's words roll shows.
pub const WORDS_MAX: usize = 200;

/// A collector's words as roll shows them: `headers`' values taken out of the whole text, its
/// whitespace runs made single spaces (and the values taken out again in that form), no control
/// characters, then cut at [`WORDS_MAX`] characters.
fn words(text: &str, headers: &Headers) -> Option<String> {
    let single = headers.redact(text).split_whitespace().collect::<Vec<_>>().join(" ");
    let m: String = headers.redact(&single).chars().filter(|c| !c.is_control()).take(WORDS_MAX).collect();
    (!m.is_empty()).then_some(m)
}

/// How long `Retry-After` (seconds, or an HTTP date) says to wait from `now`, within
/// [`RETRY_AFTER_MAX_MS`]; `None` when it says neither.
pub fn retry_after_ms(value: &str, now: i64) -> Option<i64> {
    let v = value.trim();
    let ms = match v.parse::<i64>() {
        Ok(s) => s.checked_mul(1000)?,
        Err(_) => chrono::DateTime::parse_from_rfc2822(v).ok()?.timestamp_millis() - now,
    };
    Some(ms.clamp(0, RETRY_AFTER_MAX_MS))
}

/// A collector's words on a failed batch, whole: OTLP/HTTP's `google.rpc.Status` (`message`),
/// or a plain-text body; never markup. Shown only through [`outcome`], which redacts and cuts it.
fn collector_message(body: &[u8]) -> Option<String> {
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => Some(v["message"].as_str()?.to_string()),
        Err(_) => Some(std::str::from_utf8(body).ok().filter(|t| !t.trim_start().starts_with('<'))?.to_string()),
    }
}

/// How many records a collector's answer says it rejected (`partialSuccess`, a number or its
/// string), and its words; 0 for an empty or other answer.
fn rejected(answer: &[u8], signal: Signal) -> (i64, Option<String>) {
    let Ok(v) = serde_json::from_slice::<Value>(answer) else { return (0, None) };
    let p = &v["partialSuccess"];
    let field = &p[signal.rejected_field()];
    let n = field.as_i64().or_else(|| field.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
    (n, p["errorMessage"].as_str().map(str::to_string))
}

/// A JSON value as an OTLP `AnyValue` (JSON encoding: 64-bit integers are strings); objects and
/// lists go as their JSON text, and so does an integer past int64 (as its digits): `intValue` is
/// an int64, and a strict receiver refuses the whole batch over one that isn't. `None` for a null.
pub fn any_value(v: &Value) -> Option<Value> {
    Some(match v {
        Value::Null => return None,
        Value::Bool(b) => json!({ "boolValue": b }),
        Value::Number(n) if n.is_i64() => json!({ "intValue": n.to_string() }),
        Value::Number(n) if n.is_u64() => json!({ "stringValue": n.to_string() }),
        Value::Number(n) => json!({ "doubleValue": n.as_f64() }),
        Value::String(s) => json!({ "stringValue": s }),
        other => json!({ "stringValue": other.to_string() }),
    })
}

/// An OTLP `KeyValue`; `None` for a null value.
pub fn attribute(key: &str, value: &Value) -> Option<Value> {
    Some(json!({ "key": key, "value": any_value(value)? }))
}

/// Unix milliseconds as OTLP's `fixed64` nanoseconds (a string in JSON).
pub fn nanos(ms: i64) -> String {
    (i128::from(ms) * 1_000_000).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn headers_are_checked_and_never_shown() {
        let h = Headers::check(&given(&[("Authorization", "Bearer s3cret-token"), ("X-Scope-OrgID", "7")])).unwrap();
        assert_eq!(h.names(), ["authorization", "x-scope-orgid"]);
        assert!(!format!("{h:?}").contains("s3cret"));
        assert_eq!(Headers::from_opened(&h.sealed_text()).unwrap(), h);
        assert_eq!(h.redact("bad token s3cret-token (Bearer s3cret-token)"), "bad token [redacted] ([redacted])");
        for (bad, why) in [(given(&[("host", "x")]), "roll sets host itself"), (given(&[("a b", "x")]), "HTTP token"), (given(&[("k", "line\nbreak")]), "isn't plain text")] {
            let e = Headers::check(&bad).unwrap_err();
            assert!(e.contains(why) && !e.contains("break"), "{e}");
        }
        assert!(Headers::check(&(0..9).map(|i| (format!("h{i}"), "v".to_string())).collect()).is_err());
    }

    #[test]
    fn answers_take_hold_or_take_in_part() {
        let a = |status: u16, retry: Option<&str>, body: &str| Ok(Answered { status, retry_after: retry.map(str::to_string), body: body.as_bytes().to_vec() });
        let none = Headers::default();
        assert_eq!(outcome(a(200, None, "{}"), Some((Signal::Logs, 3)), "c.example", 0, &none), Outcome::Taken(None));
        assert_eq!(
            outcome(a(200, None, r#"{"partialSuccess":{"rejectedDataPoints":"2","errorMessage":"too old"}}"#), Some((Signal::Metrics, 5)), "c.example", 0, &none),
            Outcome::Taken(Some((2, "c.example rejected 2 of 5 data points: too old".into())))
        );
        assert_eq!(outcome(a(429, Some("120"), r#"{"message":"slow down"}"#), Some((Signal::Logs, 1)), "c.example", 0, &none), Outcome::Held("c.example answered 429 Too Many Requests: slow down".into(), Some(120_000)));
        assert_eq!(outcome(a(400, Some("120"), "<html>"), Some((Signal::Logs, 1)), "c.example", 0, &none), Outcome::Held("c.example answered 400 Bad Request".into(), None));
        assert_eq!(outcome(Err("c.example: timed out".into()), None, "c.example", 0, &none), Outcome::Held("c.example: timed out".into(), None));
        assert_eq!(retry_after_ms("99999999", 0), Some(RETRY_AFTER_MAX_MS));
    }

    /// A key the collector echoes across the cut of its words is taken out whole, as are its
    /// token without the scheme and a value whose whitespace the collector collapsed (review of
    /// #1972).
    #[test]
    fn a_key_cut_by_the_answers_limit_is_still_redacted() {
        let key = format!("Bearer eyJ{}", "A".repeat(400));
        let h = Headers::check(&given(&[("authorization", key.as_str()), ("x-key", "two\twords-secret")])).unwrap();
        for body in [format!("invalid credentials: {key}"), format!("{{\"message\":\"bad token eyJ{}\"}}", "A".repeat(400)), "bad two words-secret".to_string()] {
            let Outcome::Held(why, _) = outcome(Ok(Answered { status: 401, retry_after: None, body: body.into_bytes() }), Some((Signal::Logs, 1)), "c.example", 0, &h) else { panic!("held") };
            assert!(!why.contains("eyJA") && !why.contains("words-secret") && why.contains("[redacted]"), "a key's part is shown: {why}");
        }
        // A `Basic` key echoed decoded.
        let basic = Headers::check(&given(&[("authorization", "Basic aW5zdGFuY2UtNDI6Z2xjX3NlY3JldC10b2tlbg==")])).unwrap();
        let Outcome::Held(why, _) = outcome(Ok(Answered { status: 401, retry_after: None, body: b"bad user instance-42:glc_secret-token or glc_secret-token".to_vec() }), Some((Signal::Logs, 1)), "c.example", 0, &basic) else { panic!("held") };
        assert!(!why.contains("glc_secret") && !why.contains("instance-42:"), "{why}");
        let partial = format!(r#"{{"partialSuccess":{{"rejectedLogRecords":1,"errorMessage":"{}{key}"}}}}"#, "x".repeat(190));
        let Outcome::Taken(Some((1, why))) = outcome(Ok(Answered { status: 200, retry_after: None, body: partial.into_bytes() }), Some((Signal::Logs, 2)), "c.example", 0, &h) else { panic!("taken in part") };
        assert!(!why.contains("eyJ") && !why.contains("Bearer"), "{why}");
    }

    /// A JSON target's bytes are `serde_json::to_vec`'s, as before encodings; a protobuf batch's
    /// answer is read as protobuf, or as JSON or plain words when that's what the intake wrote,
    /// and a key it echoes is taken out all the same.
    #[test]
    fn an_encoding_writes_the_batch_and_reads_its_answer() {
        let body = json!({ "resourceLogs": [{ "scopeLogs": [{ "scope": { "name": "s" }, "logRecords": [{ "timeUnixNano": nanos(1), "body": { "stringValue": "b" }, "attributes": [attribute("k", &json!(7))] }] }] }] });
        assert_eq!(Encoding::Json.encode(Signal::Logs, &body).unwrap(), serde_json::to_vec(&body).unwrap());
        assert_eq!(Encoding::default(), Encoding::Json);
        assert_ne!(Encoding::Protobuf.encode(Signal::Logs, &body).unwrap(), serde_json::to_vec(&body).unwrap());
        assert_eq!((Encoding::parse("protobuf"), Encoding::parse("json"), Encoding::parse("PROTOBUF")), (Some(Encoding::Protobuf), Some(Encoding::Json), None));
        assert_eq!((Encoding::Json.content_type(), Encoding::Protobuf.content_type()), ("application/json", "application/x-protobuf"));
        // An integer OTLP's int64 holds is an `intValue`; one past it goes as its digits, which
        // both encodings and a strict receiver take.
        assert_eq!(any_value(&json!(i64::MAX)), Some(json!({ "intValue": i64::MAX.to_string() })));
        assert_eq!(any_value(&json!(u64::MAX)), Some(json!({ "stringValue": u64::MAX.to_string() })));

        let h = Headers::check(&given(&[("dd-api-key", "0123456789abcdef-key")])).unwrap();
        let a = |status: u16, body: &[u8]| Ok(Answered { status, retry_after: None, body: body.to_vec() });
        let read = |sent| outcome_as(sent, Some((Signal::Logs, 5)), "c.example", 0, &h, Encoding::Protobuf);
        // ExportLogsServiceResponse{partial_success{rejected_log_records: 2, error_message: "too old"}}.
        assert_eq!(read(a(200, b"\x0a\x0b\x08\x02\x12\x07too old")), Outcome::Taken(Some((2, "c.example rejected 2 of 5 log records: too old".into()))));
        assert_eq!(read(a(200, b"")), Outcome::Taken(None));
        // A count is never under none or over the batch (review of #2664): int64's -1 (the
        // varint of u64::MAX) is none rejected, and its top is all 5, in either encoding.
        assert_eq!(read(a(200, b"\x0a\x0b\x08\xff\xff\xff\xff\xff\xff\xff\xff\xff\x01")), Outcome::Taken(None));
        assert_eq!(read(a(200, b"\x0a\x0a\x08\xff\xff\xff\xff\xff\xff\xff\xff\x7f")), Outcome::Taken(Some((5, "c.example rejected 5 of 5 log records".into()))));
        assert_eq!(outcome(a(200, br#"{"partialSuccess":{"rejectedLogRecords":"9223372036854775807"}}"#), Some((Signal::Logs, 5)), "c.example", 0, &h), Outcome::Taken(Some((5, "c.example rejected 5 of 5 log records".into()))));
        assert_eq!(outcome(a(200, br#"{"partialSuccess":{"rejectedLogRecords":-3}}"#), Some((Signal::Logs, 5)), "c.example", 0, &h), Outcome::Taken(None));
        assert_eq!(read(a(200, b"{}")), Outcome::Taken(None));
        assert_eq!(read(a(200, br#" {"partialSuccess":{"rejectedLogRecords":1}}"#)), Outcome::Taken(Some((1, "c.example rejected 1 of 5 log records".into()))));
        // google.rpc.Status{code: 16, message}, echoing the key.
        let mut status = vec![0x08, 0x10, 0x12, 30];
        status.extend_from_slice(b"bad key 0123456789abcdef-key !");
        assert_eq!(read(a(401, &status)), Outcome::Held("c.example answered 401 Unauthorized: bad key [redacted] !".into(), None));
        assert_eq!(read(a(403, b"Forbidden")), Outcome::Held("c.example answered 403 Forbidden: Forbidden".into(), None));
        // A status with no message (code 16 and a `details` entry) says nothing more: its
        // framing isn't shown as words.
        assert_eq!(read(a(401, b"\x08\x10\x1a\x13\x0a\x11type.example/Info")), Outcome::Held("c.example answered 401 Unauthorized".into(), None));
        assert_eq!(read(a(400, br#"{"message":"bad attribute"}"#)), Outcome::Held("c.example answered 400 Bad Request: bad attribute".into(), None));
        // The same status to a JSON batch reads as it did: plain words, whatever they are.
        assert_eq!(outcome(a(403, b"Forbidden"), Some((Signal::Logs, 5)), "c.example", 0, &h), Outcome::Held("c.example answered 403 Forbidden: Forbidden".into(), None));
    }

    #[test]
    fn urls_are_https_and_public() {
        assert!(check_url("https://otlp.example.com/otlp", false, "a collector").is_ok());
        for bad in ["http://otlp.example.com", "https://10.0.0.1/v1/logs", "https://[::1]:4318", "not a url"] {
            assert!(check_url(bad, false, "a collector").is_err(), "{bad}");
        }
        assert!(check_url("http://127.0.0.1:4318", true, "a collector").is_ok());
        assert_eq!(endpoint("https://c.example/otlp/", Signal::Metrics), "https://c.example/otlp/v1/metrics");
        assert_eq!(endpoint("https://c.example?k=1", Signal::Logs), "https://c.example/v1/logs?k=1");
    }
}
