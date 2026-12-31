//! A preview's traces (Vercel's preview traces, roll apps' `traces`): with the project's
//! `traces: true`, its `roll.toml` services get the OpenTelemetry SDK's own variables
//! (`OTEL_EXPORTER_OTLP_ENDPOINT` to `…/v1/previews/{id}/otlp/{token}` on rolld), so an app with an
//! SDK sends its spans with no setup. They're kept on the preview's holder, in memory: the newest
//! [`MAX_SPANS`] a preview within [`MAX_BYTES`], for [`KEEP_MS`], and at most [`NODE_BYTES`] a node
//! (past it, the largest preview's oldest go first): a preview's traces are for looking at it now,
//! not for the record, and its code (a fork's once approved) holds the token. Read back masked as its logs are: a span's name and attributes are its code's words
//! and can carry what it was given.

use super::Engine;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

/// Spans kept a preview, the newest, and their bytes at most.
pub const MAX_SPANS: usize = 20_000;
pub const MAX_BYTES: usize = 16 << 20;
/// Every preview's spans on a node, at most.
pub const NODE_BYTES: usize = 256 << 20;
/// How long a span is kept.
pub const KEEP_MS: i64 = 6 * 3_600_000;

/// A span, as previews keep it (roll apps' `otlp::Span`, read by rolld).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Span {
    /// Hex, 32 characters.
    pub trace: String,
    /// Hex, 16 characters.
    pub span: String,
    /// Empty for a root span.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub service: String,
    /// Unix nanoseconds.
    pub start: u64,
    pub end: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<(String, String)>,
}

/// A trace as its list says it: its id, its root span's name and service, when (ms), how long,
/// how many spans, whether any failed.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TraceRow {
    pub trace: String,
    pub name: String,
    #[serde(default)]
    pub service: String,
    pub start_ms: u64,
    pub ms: u64,
    pub spans: usize,
    #[serde(default)]
    pub error: bool,
    /// One database statement its spans run many times (an N+1), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeated: Option<Repeated>,
}

/// A statement a trace runs many times, its literals taken out (`SELECT … WHERE id = ?`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Repeated {
    pub statement: String,
    pub count: usize,
}

/// How many times one statement must run in a trace to be said (Sentry's N+1 detection).
pub const REPEATED_MIN: usize = 10;

/// A statement's shape: quoted strings and numbers as `?`, a list of them as one, whitespace as
/// one space, at most 200 characters.
pub fn statement_shape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                for d in chars.by_ref() {
                    if d == c {
                        break;
                    }
                }
                out.push('?');
            }
            '0'..='9' if !out.ends_with(|p: char| p.is_ascii_alphanumeric() || p == '_') => {
                while chars.peek().is_some_and(|d| d.is_ascii_digit() || *d == '.') {
                    chars.next();
                }
                out.push('?');
            }
            c if c.is_whitespace() => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            c => out.push(c),
        }
    }
    // `IN (?, ?, ?)` is one shape whatever its length.
    while let Some(i) = out.find("?, ?") {
        out.replace_range(i..i + 4, "?");
    }
    out.trim().chars().take(200).collect()
}

/// The statement a trace's spans run most often (`db.statement`, `db.query.text`), when it's
/// [`REPEATED_MIN`] times or more.
pub fn repeated_query<'a>(spans: impl IntoIterator<Item = &'a Span>) -> Option<Repeated> {
    let mut by: HashMap<String, usize> = HashMap::new();
    for s in spans {
        if let Some((_, q)) = s.attrs.iter().find(|(k, _)| k == "db.statement" || k == "db.query.text") {
            *by.entry(statement_shape(q)).or_default() += 1;
        }
    }
    by.into_iter().filter(|(_, n)| *n >= REPEATED_MIN).max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(statement, count)| Repeated { statement, count })
}

/// A preview's spans, oldest first, each with its size, and their bytes.
#[derive(Default)]
pub(crate) struct PreviewSpans {
    list: VecDeque<(Span, usize)>,
    bytes: usize,
}

impl PreviewSpans {
    fn pop(&mut self) {
        if let Some((_, b)) = self.list.pop_front() {
            self.bytes -= b;
        }
    }
}

/// Every preview's spans on this node.
pub(crate) type Kept = HashMap<String, PreviewSpans>;

/// What a span holds, in bytes (its strings, and a little for the rest).
fn size(s: &Span) -> usize {
    64 + s.trace.len() + s.span.len() + s.parent.len() + s.name.len() + s.service.len() + s.attrs.iter().map(|(k, v)| 16 + k.len() + v.len()).sum::<usize>()
}

/// The trace ids a text names: each run of exactly 32 hex digits between characters that aren't
/// letters or digits (`trace_id=…`, `"traceId":"…"`, a `traceparent`'s `00-…-…-01`), lowercased.
pub fn trace_ids_in(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() == 32 && w.bytes().all(|b| b.is_ascii_hexdigit())).map(str::to_ascii_lowercase)
}

/// The parent span roll's proxy names in the `traceparent` it adds to a request that has none
/// (`rollprox` in hex), so the request's log line knows its trace: [`Engine::keep_spans`] takes
/// it off again, and the service's span stays the trace's root.
pub const PROXY_SPAN: &str = "726f6c6c70726f78";

/// The trace a `traceparent` names (`00-<32 hex>-<16 hex>-<flags>`, W3C Trace Context), lowercase.
pub fn traceparent_trace(header: &str) -> Option<String> {
    let mut parts = header.trim().split('-');
    let (version, trace, span) = (parts.next()?, parts.next()?, parts.next()?);
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) && s.bytes().any(|b| b != b'0');
    (version.len() == 2 && version != "ff" && hex(trace, 32) && hex(span, 16)).then(|| trace.to_string())
}

/// A route's times: how many traces, their p50 and p95 (ms).
#[derive(Clone, Debug, PartialEq)]
pub struct RouteStat {
    pub name: String,
    pub count: usize,
    pub p50: u64,
    pub p95: u64,
    /// The most a trace of it repeats one statement, if any does.
    pub repeated: Option<Repeated>,
}

/// Each route's (a trace's root span's name) count, p50 and p95, the busiest first.
pub fn route_stats(rows: &[TraceRow]) -> Vec<RouteStat> {
    let mut by: HashMap<&str, (Vec<u64>, Option<&Repeated>)> = HashMap::new();
    for r in rows {
        let e = by.entry(r.name.as_str()).or_default();
        e.0.push(r.ms);
        if r.repeated.as_ref().is_some_and(|x| e.1.is_none_or(|y| x.count > y.count)) {
            e.1 = r.repeated.as_ref();
        }
    }
    let pct = |v: &[u64], p: usize| v[((v.len() - 1) * p) / 100];
    let mut out: Vec<RouteStat> = by
        .into_iter()
        .map(|(name, (mut ms, repeated))| {
            ms.sort_unstable();
            RouteStat { name: name.to_string(), count: ms.len(), p50: pct(&ms, 50), p95: pct(&ms, 95), repeated: repeated.cloned() }
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    out
}

/// A route against main's same route.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteCompared {
    pub name: String,
    pub count: usize,
    pub p50: u64,
    pub p95: u64,
    pub main_p50: Option<u64>,
    pub main_count: usize,
    pub repeated: Option<Repeated>,
    /// Clearly slower than main's: at least [`MIN_SAMPLES`] traces on both sides, its p50 at least
    /// half again main's and [`SLOWER_MS`] more (the noise a few requests make otherwise).
    pub slower: bool,
}

pub const MIN_SAMPLES: usize = 5;
pub const SLOWER_MS: u64 = 100;

/// Each of the preview's routes with main's same one; the slower ones first.
/// Under one route (traces whose root span is named `route`), each span name's median time in ms:
/// a trace's spans of one name summed (an N+1's queries are one), the root itself left out.
pub fn span_medians<'a>(spans: impl IntoIterator<Item = &'a Span>, route: &str) -> HashMap<String, u64> {
    let spans: Vec<&Span> = spans.into_iter().collect();
    let roots: std::collections::HashSet<&str> = spans.iter().filter(|s| s.parent.is_empty() && s.name == route).map(|s| s.trace.as_str()).collect();
    let mut per_trace: HashMap<(&str, &str), u64> = HashMap::new();
    for s in spans.iter().filter(|s| !s.parent.is_empty() && roots.contains(s.trace.as_str())) {
        *per_trace.entry((s.trace.as_str(), s.name.as_str())).or_default() += s.end.saturating_sub(s.start) / 1_000_000;
    }
    let mut by: HashMap<&str, Vec<u64>> = HashMap::new();
    for ((_, name), ms) in per_trace {
        by.entry(name).or_default().push(ms);
    }
    by.into_iter()
        .map(|(name, mut ms)| {
            // A trace without the span counts as 0 for it: the median is over every trace of the route.
            ms.resize(roots.len().max(ms.len()), 0);
            ms.sort_unstable();
            (name.to_string(), ms[(ms.len() - 1) / 2])
        })
        .collect()
}

/// The span whose median grew most against main's, when it grew by [`GREW_MS`] or more.
pub fn grew(mine: &HashMap<String, u64>, main: &HashMap<String, u64>) -> Option<crate::GrewSpan> {
    mine.iter()
        .map(|(name, ms)| (name, *ms, main.get(name).copied().unwrap_or_default()))
        .filter(|(_, ms, main_ms)| *ms >= main_ms + GREW_MS)
        .max_by(|a, b| (a.1 - a.2).cmp(&(b.1 - b.2)).then_with(|| b.0.cmp(a.0)))
        .map(|(span, ms, main_ms)| crate::GrewSpan { span: span.clone(), ms, main_ms })
}

/// How much a span must grow to be the reason given (its noise).
pub const GREW_MS: u64 = 20;

pub fn compare_routes(mine: &[RouteStat], main: &[RouteStat]) -> Vec<RouteCompared> {
    let mut out: Vec<RouteCompared> = mine
        .iter()
        .map(|m| {
            let b = main.iter().find(|b| b.name == m.name);
            let slower = b.is_some_and(|b| m.count >= MIN_SAMPLES && b.count >= MIN_SAMPLES && m.p50 >= b.p50 + SLOWER_MS && m.p50 * 2 >= b.p50 * 3);
            RouteCompared { name: m.name.clone(), count: m.count, p50: m.p50, p95: m.p95, main_p50: b.map(|b| b.p50), main_count: b.map_or(0, |b| b.count), repeated: m.repeated.clone(), slower }
        })
        .collect();
    out.sort_by_key(|c| !c.slower);
    out
}

impl Engine {
    /// The OpenTelemetry SDK's variables a service of a preview with traces on gets: the intake
    /// on rolld (as containers reach it), its token in the path.
    pub(super) fn otlp_vars(&self, preview: &str, service: &str) -> Result<Option<Vec<(&'static str, String)>>> {
        let Some(addr) = &self.cfg.otlp else { return Ok(None) };
        let token = self.store.trace_token(preview)?;
        let url = format!("http://{addr}/v1/previews/{preview}/otlp/{token}");
        Ok(Some(vec![
            ("OTEL_EXPORTER_OTLP_ENDPOINT", url),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf".into()),
            ("OTEL_TRACES_EXPORTER", "otlp".into()),
            // Traces only: metrics and logs have no home here, and the logs are its output already.
            ("OTEL_METRICS_EXPORTER", "none".into()),
            ("OTEL_LOGS_EXPORTER", "none".into()),
            ("OTEL_SERVICE_NAME", service.to_string()),
        ]))
    }

    /// `ROLL_OIDC_URL` and `ROLL_OIDC_AUDIENCE` for `service` of a trusted preview whose project
    /// names audiences (`oidc_audiences`), when the issuer is here: its address is the service's
    /// own (a key-derived token, masked in what the preview shows).
    pub(super) fn oidc_vars(&self, r: &crate::store::Row, s: &crate::Settings, service: &str) -> Result<Option<Vec<(&'static str, String)>>> {
        let (Some(addr), Some(aud)) = (&self.cfg.otlp, s.oidc_audiences.first()) else { return Ok(None) };
        if !r.trusted || self.issuer.get().is_none() {
            return Ok(None);
        }
        let token = self.store.oidc_token(&r.id, service)?;
        self.add_masks(&r.id, vec![token.clone()]);
        Ok(Some(vec![("ROLL_OIDC_URL", format!("http://{addr}/v1/previews/{}/oidc/{token}", r.id)), ("ROLL_OIDC_AUDIENCE", aud.clone())]))
    }

    /// `GET …/{id}/oidc/{token}?aud=`: a token of roll's issuer for the service whose address this
    /// is, for `aud` (the first of the project's `oidc_audiences` when not given; one it doesn't
    /// name is a 403), an hour long, answered again for a minute. A fork's preview gets nothing
    /// (roll secrets refuses it). The token is masked in what the preview shows from then on.
    pub async fn oidc(&self, id: &str, token: &str, aud: Option<&str>) -> Result<crate::OidcToken> {
        let gone = || Error::NotFound("no such address".into());
        let r = self.store.row(id).map_err(|_| gone())?;
        if r.desired != crate::Desired::Active {
            return Err(gone());
        }
        let services = self.store.services(id)?;
        let mut found = None;
        for svc in &services {
            if crate::runtime::same(&self.store.oidc_token(id, &svc.name)?, token) {
                found = Some(svc.clone());
            }
        }
        let svc = found.ok_or_else(gone)?;
        let s = self.store.settings(&r.project_id)?;
        let aud = match aud {
            Some(a) => a.to_string(),
            None => s.oidc_audiences.first().cloned().ok_or_else(|| Error::Forbidden("the project names no audience for its previews (oidc_audiences)".into()))?,
        };
        if !s.oidc_audiences.contains(&aud) {
            return Err(Error::Forbidden(format!("{aud} isn't an audience the project's previews may have tokens for (oidc_audiences)")));
        }
        let key = (id.to_string(), svc.name.clone(), aud.clone());
        let now = self.store.now_ms()?;
        if let Some((at, t)) = self.oidc_issued.lock().get(&key)
            && now - at < 60_000
        {
            return Ok(t.clone());
        }
        let issuer = self.issuer.get().ok_or_else(|| Error::Conflict("roll's issuer isn't on this server".into()))?;
        let ttl = std::time::Duration::from_secs(3600);
        let token = match issuer.issue(&r.project_id, &svc.repo, id, &svc.name, &aud, ttl).await {
            Ok(Some(t)) => t,
            Ok(None) => return Err(Error::Conflict("roll's issuer isn't on this server (rolld needs its public URL)".into())),
            Err(e) => return Err(Error::Forbidden(format!("{e:#}"))),
        };
        self.add_masks(id, vec![token.clone()]);
        let t = crate::OidcToken { token, expires_at: now / 1000 + ttl.as_secs() as i64 };
        let mut issued = self.oidc_issued.lock();
        issued.retain(|_, (at, _)| now - *at < 60_000);
        issued.insert(key, (now, t.clone()));
        Ok(t)
    }

    /// Whether `token` is a live preview's intake token (else a 404, as nothing is there): checked
    /// before a request's body is read.
    pub fn check_trace_token(&self, id: &str, token: &str) -> Result<()> {
        // (Why there's none isn't said, but that it couldn't be asked is.)
        let none = || Error::NotFound("no such trace address".into());
        crate::api::check_id(id).map_err(|_| none())?;
        let r = self.store.row(id).map_err(|e| match e {
            Error::NotFound(_) => none(),
            e => e,
        })?;
        if r.desired != crate::Desired::Active || !crate::runtime::same(&self.store.trace_token(id)?, token) {
            return Err(none());
        }
        Ok(())
    }

    /// `POST …/{id}/otlp/{token}/v1/traces`: spans a preview's service sent, kept when the token is
    /// the preview's. How many were kept.
    pub fn keep_spans(&self, id: &str, token: &str, spans: Vec<Span>) -> Result<usize> {
        self.check_trace_token(id, token)?;
        let now_ns = (self.store.now_ms()?.max(0) as u64) * 1_000_000;
        let n = spans.len();
        let cut = now_ns.saturating_sub(KEEP_MS as u64 * 1_000_000);
        let mut kept = self.traces.lock();
        let mine = kept.entry(id.to_string()).or_default();
        for mut s in spans {
            // Roll's proxy's hop is no span: the service's own span under it is the trace's root.
            if s.parent == PROXY_SPAN {
                s.parent.clear();
            }
            let b = size(&s);
            mine.bytes += b;
            mine.list.push_back((s, b));
        }
        while mine.list.front().is_some_and(|(s, _)| s.end < cut) || mine.list.len() > MAX_SPANS || mine.bytes > MAX_BYTES {
            mine.pop();
        }
        // The node's budget: the largest preview's oldest go first.
        while kept.values().map(|p| p.bytes).sum::<usize>() > NODE_BYTES {
            let Some(biggest) = kept.values_mut().max_by_key(|p| p.bytes) else { break };
            biggest.pop();
        }
        kept.retain(|_, p| !p.list.is_empty());
        Ok(n)
    }

    /// `GET …/{id}/traces?minutes=`: its recent traces, newest first (at most 100): each one's root
    /// span's name and service, when, how long, how many spans, whether any failed. Masked.
    pub async fn traces(&self, id: &str, minutes: i64) -> Result<Value> {
        let minutes = minutes.clamp(5, KEEP_MS / 60_000);
        let mut out = self.trace_rows(id, minutes).await?;
        out.truncate(100);
        // Names, services (its SDK's resource) and repeated statements are its code's words: masked
        // as its logs are.
        // Its id too: the code chose it (a hex secret sent as one shows as `***`, and opens nothing).
        let words: Vec<String> = out.iter().flat_map(|o| [o.name.clone(), o.service.clone(), o.trace.clone()]).chain(out.iter().filter_map(|o| o.repeated.as_ref().map(|r| r.statement.clone()))).collect();
        let mut masked = self.masked(id, words).await?.into_iter();
        for o in out.iter_mut() {
            o.name = masked.next().unwrap_or_default();
            o.service = masked.next().unwrap_or_default();
            o.trace = masked.next().unwrap_or_default();
        }
        for r in out.iter_mut().filter_map(|o| o.repeated.as_mut()) {
            r.statement = masked.next().unwrap_or_default();
        }
        Ok(json!({ "minutes": minutes, "traces": out }))
    }

    /// Every trace of the preview in the last `minutes`, newest first, unmasked: the runtime's kept
    /// spans summed, and its roll apps services' own while the project's traces are on.
    pub(super) async fn trace_rows(&self, id: &str, minutes: i64) -> Result<Vec<TraceRow>> {
        self.store.row(id)?;
        let since = (self.store.now_ms()? - minutes * 60_000).max(0) as u64 * 1_000_000;
        // Summed under the lock without copying the spans (only each trace's row leaves it).
        let mut out: Vec<TraceRow> = {
            let kept = self.traces.lock();
            let mut by: HashMap<&str, Vec<&Span>> = HashMap::new();
            for (s, _) in kept.get(id).map(|p| p.list.iter()).into_iter().flatten().filter(|(s, _)| s.end >= since) {
                by.entry(s.trace.as_str()).or_default().push(s);
            }
            by.into_iter()
                .filter_map(|(t, ss)| {
                    let start = ss.iter().map(|s| s.start).min()?;
                    let end = ss.iter().map(|s| s.end).max()?;
                    let root = ss.iter().find(|s| s.parent.is_empty()).or_else(|| ss.iter().min_by_key(|s| s.start))?;
                    Some(TraceRow { trace: t.to_string(), name: root.name.clone(), service: root.service.clone(), start_ms: start / 1_000_000, ms: end.saturating_sub(start) / 1_000_000, spans: ss.len(), error: ss.iter().any(|s| s.error), repeated: repeated_query(ss.iter().copied()) })
                })
                .collect()
        };
        // A service on roll apps keeps its own (its `pv-` environment's), each once; only while the
        // project's traces are on (turned off, what roll apps kept isn't the preview's to show).
        let on = self.store.settings(&self.store.row(id)?.project_id).map(|s| s.traces).unwrap_or(false);
        for svc in self.store.services(id)?.into_iter().filter(|_| on) {
            for row in self.apps.traces(id, &svc.name, minutes).await {
                if !out.iter().any(|o| o.trace == row.trace) {
                    out.push(row);
                }
            }
        }
        out.sort_by_key(|o| std::cmp::Reverse(o.start_ms));
        Ok(out)
    }

    /// `GET …/{id}/routes?minutes=`: each route's time from its traces (a root span's name, as an
    /// SDK names a request by its route), against the same route on main's preview (the repo's
    /// default branch's, else the project's baseline), the slower ones said (Vercel's
    /// Observability, Sentry's performance). Names masked.
    pub async fn routes(&self, id: &str, minutes: i64) -> Result<Value> {
        let minutes = minutes.clamp(5, KEEP_MS / 60_000);
        let r = self.store.row(id)?;
        let mine = route_stats(&self.trace_rows(id, minutes).await?);
        let base = self.compared_with(&r).await?;
        let main = match &base {
            Some(b) => route_stats(&self.trace_rows(&b.id, minutes).await?),
            None => Vec::new(),
        };
        let mut compared = compare_routes(&mine, &main);
        // Each one's budget (`checks.budget.routes`), read by its own name before names are masked.
        let budget = self.store.settings(&r.project_id)?.checks.budget.routes;
        let budgets: Vec<Option<u64>> = compared.iter().map(|c| budget.get(&c.name).map(|b| u64::from(*b))).collect();
        // A slower one says where its time went (its spans against main's, kept on this node).
        let mut grown: Vec<Option<crate::GrewSpan>> = compared.iter().map(|c| if c.slower { base.as_ref().and_then(|b| self.grew_in(id, &b.id, &c.name)) } else { None }).collect();
        if !compared.is_empty() {
            let words: Vec<String> = compared
                .iter()
                .map(|c| c.name.clone())
                .chain(compared.iter().filter_map(|c| c.repeated.as_ref().map(|r| r.statement.clone())))
                .chain(grown.iter().flatten().map(|g| g.span.clone()))
                .collect();
            let mut masked = self.masked(id, words).await?.into_iter();
            for c in compared.iter_mut() {
                c.name = masked.next().unwrap_or_default();
            }
            for r in compared.iter_mut().filter_map(|c| c.repeated.as_mut()) {
                r.statement = masked.next().unwrap_or_default();
            }
            for g in grown.iter_mut().flatten() {
                g.span = masked.next().unwrap_or_default();
            }
        }
        let routes: Vec<Value> = compared
            .into_iter()
            .zip(grown)
            .zip(budgets)
            .map(|((c, g), b)| {
                let over = b.is_some_and(|b| c.count >= MIN_SAMPLES && c.p50 > b);
                json!({ "name": c.name, "count": c.count, "p50_ms": c.p50, "p95_ms": c.p95, "main_p50_ms": c.main_p50, "main_count": c.main_count, "slower": c.slower, "repeated": c.repeated, "grew": g, "budget_ms": b, "over_budget": over })
            })
            .collect();
        Ok(json!({ "minutes": minutes, "main": base.map(|b| b.id), "routes": routes }))
    }

    /// The preview `r` is compared with (its pages, its routes, its errors): for a change into
    /// another branch than its repo's default one ([`crate::BASE_BRANCH`]: a stack's upper change,
    /// one into a release branch), the project's preview of that branch, a branch's own before the
    /// change's whose branch it is (a stack's lower change); with none there, and for every other
    /// preview, main's ([`Engine::main_preview`]). Each comparison keeps the branch it was made
    /// with, so the comment and the sheet say which.
    pub(super) async fn compared_with(&self, r: &crate::store::Row) -> Result<Option<crate::store::Row>> {
        if let Some(into) = self.base_branch(r)? {
            let rows = self.store.rows(Some(&r.project_id))?;
            let of = |change: bool| rows.iter().find(|x| x.desired == crate::Desired::Active && x.id != r.id && x.repo == r.repo && x.change_id.is_some() == change && x.branch.as_deref() == Some(into.as_str()));
            if let Some(b) = of(false).or_else(|| of(true)) {
                return Ok(Some(b.clone()));
            }
        }
        self.main_preview(r).await
    }

    /// The branch `r`'s change is into, when that isn't its repo's default branch (as discovery
    /// last read it from roll code).
    pub(super) fn base_branch(&self, r: &crate::store::Row) -> Result<Option<String>> {
        if r.change_id.is_none() {
            return Ok(None);
        }
        self.store.runtime_fact::<String>(&r.id, crate::BASE_BRANCH)
    }

    /// Main's preview, as a change's screenshot finds it: the repo's default branch's, else the
    /// project's baseline.
    pub(super) async fn main_preview(&self, r: &crate::store::Row) -> Result<Option<crate::store::Row>> {
        Ok(self.main_of(&r.project_id, &r.repo).await?.filter(|b| b.id != r.id))
    }

    /// The page a visitor is on, on main's preview (the toolbar's Main; Vercel's deployment
    /// switcher): `path` (with its query) on the same service there, when main's preview runs it.
    /// Only a path on that host: one that isn't (`//other.example`, a control character) is none.
    pub async fn main_page_url(&self, id: &str, service: &str, path: &str) -> Result<Option<String>> {
        let ok = path.starts_with('/') && !path.starts_with("//") && !path.starts_with("/\\") && path.len() <= 2000 && !path.chars().any(|c| c.is_control() || c.is_whitespace());
        if !ok {
            return Ok(None);
        }
        let r = self.store.row(id)?;
        let Some(base) = self.main_preview(&r).await? else { return Ok(None) };
        let view = self.store.view(base)?;
        Ok(view.services.iter().find(|s| s.name == service).map(|s| format!("{}{path}", s.url.trim_end_matches('/'))))
    }

    /// [`Engine::compared_with`] across many previews: main's is read once per project and repo
    /// (`mains`), and only a change into another branch reads its own.
    pub(super) async fn compared_in(&self, r: &crate::store::Row, mains: &mut HashMap<(String, String), Option<crate::store::Row>>) -> Option<crate::store::Row> {
        if self.base_branch(r).ok().flatten().is_some() {
            return self.compared_with(r).await.ok().flatten();
        }
        let key = (r.project_id.clone(), r.repo.clone());
        if !mains.contains_key(&key) {
            let base = self.main_of(&r.project_id, &r.repo).await.ok().flatten();
            mains.insert(key.clone(), base);
        }
        mains[&key].clone().filter(|b| b.id != r.id)
    }

    /// A project's preview of a repo's default branch, else its baseline (main's preview itself
    /// included: who asks may be it).
    pub(super) async fn main_of(&self, project: &str, repo: &str) -> Result<Option<crate::store::Row>> {
        let rows: Vec<crate::store::Row> = self.store.rows(Some(project))?.into_iter().filter(|x| x.change_id.is_none() && x.desired == crate::Desired::Active).collect();
        let default = self.source.default_branch(repo).await.ok().flatten();
        Ok(rows.iter().find(|x| x.repo == repo && default.is_some() && x.branch == default).or_else(|| rows.iter().find(|x| x.is_baseline())).cloned())
    }

    /// Whether this node holds a preview (runs its services, keeps its spans): always on one node.
    pub(super) async fn holds(&self, id: &str) -> bool {
        match self.cluster.get() {
            Some(c) => matches!(c.route_async(&super::preview_key(id)).await, Ok(roll_cluster::Route::Local(_))),
            None => true,
        }
    }

    /// The previews this node holds, while their project keeps traces: their routes slower than
    /// main's kept on the record (the verdict strip, the pull request's comment), read at most
    /// once a `Config::routes_every`; a change reports the preview again.
    pub(super) fn tend_routes(self: &std::sync::Arc<Self>) {
        {
            let mut last = self.routes_read.lock();
            if last.is_some_and(|at| at.elapsed() < self.cfg.routes_every) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        // Off the pass (a round reads every held preview's traces): one round at a time.
        if self.routes_running.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            me.read_slower_routes().await;
            // Errors against main's every few minutes (each a read of their logs).
            let due = {
                let mut last = me.new_errors_read.lock();
                let due = last.is_none_or(|at| at.elapsed() >= me.cfg.new_errors_every);
                if due {
                    *last = Some(std::time::Instant::now());
                }
                due
            };
            if due {
                me.read_new_errors().await;
            }
            me.routes_running.store(false, std::sync::atomic::Ordering::Release);
        });
    }

    /// What `tend_routes` does each `Config::routes_every`, now: main's routes read once for every
    /// preview compared with it, and only where its spans are (its holder: elsewhere nothing is
    /// said rather than everything); then the previews', a few at a time.
    pub async fn read_slower_routes(&self) {
        use futures::StreamExt;
        let Ok(rows) = self.store.rows(None) else { return };
        let mut bases: HashMap<(String, String), Option<crate::store::Row>> = HashMap::new();
        let mut mains: HashMap<String, Option<Vec<RouteStat>>> = HashMap::new();
        let mut work = Vec::new();
        for r in rows.into_iter().filter(|r| r.desired == crate::Desired::Active && (r.change_id.is_some() || r.branch.is_some())) {
            if !self.store.settings(&r.project_id).is_ok_and(|s| s.traces) || !self.holds(&r.id).await {
                continue;
            }
            let main = match self.compared_in(&r, &mut bases).await {
                Some(b) => {
                    if !mains.contains_key(&b.id) {
                        let stats = if self.holds(&b.id).await { self.trace_rows(&b.id, 60).await.ok().map(|rows| route_stats(&rows)) } else { None };
                        mains.insert(b.id.clone(), stats);
                    }
                    mains[&b.id].clone().map(|stats| (b, stats))
                }
                None => None,
            };
            work.push((r, main));
        }
        let kept: std::collections::HashSet<String> = work.iter().map(|(r, _)| r.id.clone()).collect();
        futures::stream::iter(work).for_each_concurrent(4, |(r, main)| self.read_routes_of(r, main)).await;
        self.routes_masked.lock().retain(|id, _| kept.contains(id));
    }

    /// One preview's slower routes against main's (`None`: nothing of main's to compare with).
    /// Only the slower few are masked, and only names not masked before (an audited read of its
    /// values); it's reported again only when which routes are slower moves, not their times.
    async fn read_routes_of(&self, r: crate::store::Row, main: Option<(crate::store::Row, Vec<RouteStat>)>) {
        // The routes the project holds to a time of their own (`checks.budget.routes`): over it is a
        // regression whatever main's does, and needs no main to tell. Rules that can't be read say
        // nothing about them: what was found last stays.
        let Ok(budget) = self.store.settings(&r.project_id).map(|s| s.checks.budget.routes) else { return };
        let kept = if main.is_none() && budget.is_empty() {
            None
        } else {
            let Ok(rows) = self.trace_rows(&r.id, 60).await else { return };
            let mine = route_stats(&rows);
            let (branch, base, compared) = match &main {
                Some((base, main)) => {
                    if self.store.set_runtime_fact(&r.id, "compared_routes", Some(&r.head)).unwrap_or(false) {
                        self.report(r.clone()).await;
                    }
                    (base.branch.clone().unwrap_or_else(|| "main".into()), Some(base.id.clone()), compare_routes(&mine, main))
                }
                None => ("main".to_string(), None, compare_routes(&mine, &[])),
            };
            // Over a budget at this head stays over until clearly under it (90%): a route at its line
            // doesn't flip the status (and the blocker) every round.
            let before: Option<crate::SlowerRoutes> = self.store.runtime_fact::<crate::SlowerRoutes>(&r.id, "slower_routes").ok().flatten().filter(|f| f.head == r.head);
            let masked_now = self.routes_masked.lock().get(&r.id).cloned().unwrap_or_default();
            let was_over: std::collections::HashSet<String> = before
                .iter()
                .flat_map(|f| f.routes.iter().filter(|x| x.budget_ms.is_some()).map(|x| x.name.clone()))
                .flat_map(|shown| masked_now.iter().filter(move |(_, m)| **m == shown).map(|(raw, _)| raw.clone()))
                .collect();
            let over = |c: &RouteCompared| {
                budget.get(&c.name).map(|b| u64::from(*b)).filter(|b| c.count >= MIN_SAMPLES && (c.p50 > *b || (was_over.contains(&c.name) && c.p50 * 10 > b * 9)))
            };
            let mut slower: Vec<(RouteCompared, Option<u64>)> = compared
                .into_iter()
                .filter_map(|c| {
                    let b = over(&c);
                    (c.slower || b.is_some()).then_some((c, b))
                })
                .collect();
            // The most over (main's time or its budget) first.
            slower.sort_by_key(|(c, b)| std::cmp::Reverse(c.p50.saturating_sub(b.or(c.main_p50).unwrap_or_default())));
            slower.truncate(crate::SlowerRoutes::MAX);
            if slower.is_empty() {
                None
            } else {
                // Where each one slower than main's time went: its spans against main's (both kept here).
                let grown: Vec<Option<crate::GrewSpan>> = slower.iter().map(|(c, _)| base.as_deref().filter(|_| c.slower).and_then(|b| self.grew_in(&r.id, b, &c.name))).collect();
                let known = self.routes_masked.lock().get(&r.id).cloned().unwrap_or_default();
                let mut fresh: Vec<String> = slower.iter().map(|(c, _)| c.name.clone()).chain(grown.iter().flatten().map(|g| g.span.clone())).filter(|n| !known.contains_key(n)).collect();
                fresh.sort();
                fresh.dedup();
                let mut names = known;
                if !fresh.is_empty() {
                    let Ok(masked) = self.masked(&r.id, fresh.clone()).await else { return };
                    names.extend(fresh.into_iter().zip(masked));
                }
                let routes = slower
                    .iter()
                    .zip(grown)
                    .map(|((c, b), g)| crate::SlowerRoute {
                        name: names.get(&c.name).cloned().unwrap_or_default(),
                        count: c.count,
                        p50_ms: c.p50,
                        main_p50_ms: c.main_p50.unwrap_or_default(),
                        grew: g.map(|g| crate::GrewSpan { span: names.get(&g.span).cloned().unwrap_or_default(), ..g }),
                        budget_ms: *b,
                    })
                    .collect();
                self.routes_masked.lock().insert(r.id.clone(), names);
                Some(crate::SlowerRoutes { branch, routes, head: r.head.clone() })
            }
        };
        let names = |f: &Option<crate::SlowerRoutes>| {
            let mut n: Vec<String> = f.iter().flat_map(|s| s.routes.iter().map(|x| format!("{}\0{:?}", x.name, x.budget_ms))).collect();
            n.sort();
            n
        };
        let before: Option<crate::SlowerRoutes> = self.store.runtime_fact(&r.id, "slower_routes").ok().flatten();
        let moved = names(&before) != names(&kept);
        if self.store.set_runtime_fact(&r.id, "slower_routes", kept.as_ref()).unwrap_or(false) && moved {
            self.report(r).await;
        }
    }

    /// The span of `route` whose time grew most in preview `id` against `main`'s (spans this node
    /// keeps; names unmasked).
    pub(super) fn grew_in(&self, id: &str, main: &str, route: &str) -> Option<crate::GrewSpan> {
        let kept = self.traces.lock();
        let of = |p: &str| kept.get(p).map(|k| span_medians(k.list.iter().map(|(s, _)| s), route)).unwrap_or_default();
        let (mine, theirs) = (of(id), of(main));
        if theirs.is_empty() && kept.get(main).is_none_or(|k| k.list.is_empty()) {
            return None;
        }
        grew(&mine, &theirs)
    }

    /// `GET …/{id}/traces/{trace}`: one trace's spans, oldest first, names and attributes masked.
    pub async fn trace(&self, id: &str, trace: &str) -> Result<Value> {
        self.store.row(id)?;
        let trace = trace.to_ascii_lowercase();
        if trace.len() != 32 || !trace.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::BadRequest("a trace id is 32 hex characters".into()));
        }
        let mut spans: Vec<Span> = self.traces.lock().get(id).map(|p| p.list.iter().filter(|(s, _)| s.trace == trace).map(|(s, _)| s.clone()).collect()).unwrap_or_default();
        // Not the runtime's: one of its roll apps services' own.
        let on = self.store.settings(&self.store.row(id)?.project_id).map(|s| s.traces).unwrap_or(false);
        if spans.is_empty() && on {
            for svc in self.store.services(id)? {
                if let Some(found) = self.apps.trace(id, &svc.name, &trace).await.filter(|f| !f.is_empty()) {
                    spans = found;
                    break;
                }
            }
        }
        if spans.is_empty() {
            return Err(Error::NotFound(format!("no trace {trace} in this preview")));
        }
        spans.sort_by_key(|s| s.start);
        let values = self.masks(id).await?;
        for s in &mut spans {
            // Its code chose all of it: the name, the service (its SDK's resource) and each attribute.
            s.name = code_control::ci::mask(&s.name, &values);
            s.service = code_control::ci::mask(&s.service, &values);
            // Its ids are the code's choice too.
            for x in [&mut s.span, &mut s.parent] {
                *x = code_control::ci::mask(x, &values);
            }
            for (k, v) in &mut s.attrs {
                *k = code_control::ci::mask(k, &values);
                *v = code_control::ci::mask(v, &values);
            }
        }
        // Its N+1, read from the masked statements.
        let repeated = repeated_query(&spans);
        Ok(json!({ "trace": trace, "spans": spans, "repeated": repeated }))
    }

    /// A preview that goes takes its traces with it.
    pub(crate) fn forget_traces(&self, id: &str) {
        self.traces.lock().remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, ms: u64) -> TraceRow {
        TraceRow { trace: String::new(), name: name.into(), service: String::new(), start_ms: 0, ms, spans: 1, error: false, repeated: None }
    }

    #[test]
    fn a_route_is_slower_than_mains_only_past_the_noise() {
        let mine: Vec<TraceRow> = (0..10).map(|_| row("GET /checkout", 400)).chain((0..10).map(|_| row("GET /", 30))).chain((0..3).map(|_| row("GET /new", 900))).collect();
        let main: Vec<TraceRow> = (0..10).map(|_| row("GET /checkout", 200)).chain((0..10).map(|_| row("GET /", 15))).collect();
        let c = compare_routes(&route_stats(&mine), &route_stats(&main));
        let by = |n: &str| c.iter().find(|r| r.name == n).unwrap().clone();
        assert!(by("GET /checkout").slower, "400 ms against 200: slower");
        assert!(!by("GET /").slower, "30 ms against 15: twice, but 15 ms isn't past the noise");
        assert_eq!((by("GET /new").slower, by("GET /new").main_p50), (false, None), "main hasn't seen it");
        assert_eq!(c[0].name, "GET /checkout", "the slower ones first");
        assert_eq!((by("GET /checkout").p50, by("GET /checkout").p95), (400, 400));
    }
}
