//! An upstream's calls recorded (docs/mcp.md, "Recording an upstream's calls"), like Teleport's
//! recorded MCP requests: off until whoever manages the upstream turns it on, then every call of
//! its tools, prompts and resources is kept as one record: who called, what, the arguments and the
//! answer, how it went, how long it took, and its audit row's id. The store is roll-access's
//! (`roll_access::recordings`).
//!
//! - **A call that was stopped before it was sent** (over a limit, no sign-in at the upstream, a
//!   tool that's hidden or held, an upstream that can't be reached to check it) is kept too, as who
//!   called what and why it was stopped, never what it would have sent. The same stop again within
//!   the hour counts on the same record (`stopped.rs`).
//!
//! - **The credential guard first.** What's kept went through the same detector a hook's request
//!   does ([`hook::shown`]): each credential found is `[redacted: <kind>]`, an argument with a
//!   secret's name is redacted as the audit log keeps it, and a picture's or a blob's bytes are
//!   kept as their size. Roll's and the upstream's own credential are never in a call's arguments
//!   or answer, so never in a record.
//! - **Sealed.** The content is sealed with the gateway's [`super::Seal`] (`ROLL_SECRET_KEY`),
//!   bound to the upstream and the record. A server without the key records nothing.
//! - **Bounded.** Arguments are kept up to [`ARGUMENTS_MAX`] and the answer up to the rest of
//!   [`recordings::CONTENT_MAX`]; past it the rest is cut, leaving a marker of how much.
//! - **Read as outside text.** The answer is the route's own envelope, so what the upstream wrote
//!   is still marked `outside`; reading a record's content is `reveal` on the upstream, and audited.
//! - **A person's own sign-in is theirs.** A call made with a person's own upstream credential
//!   (an `oauth` upstream's lane: their mail, their GitHub) is kept as metadata only: who, what,
//!   how it went, how long, its audit row. Never its arguments or its answer, which anyone with
//!   `reveal` on the upstream could otherwise read.
//! - **What was sensitive, by kind.** What the call's sensitive-data detectors found in what it
//!   sent and what it answered is kept on the record's row as kinds and counts (as its audit rows
//!   carry them), so a list says which calls carried any without opening one. Never for a
//!   person's own call: that their mail held a card is theirs too.
//! - **It never decides a call.** A record that can't be kept is logged; the call was already sent.

use super::{Error, G, Gateway, blocking, by, grant_allows, hook, refuse, stopped};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use roll_access::recordings::{self, Caller, NewRecording, Whose};
use roll_access::upstreams::Upstream;
use roll_auth::scope::Action;
use roll_auth::sensitive::{Findings, Kind};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

/// What a record of a call made with a person's own sign-in holds in place of its content.
pub const WITHHELD: &str = "made with a person's own sign-in at the upstream: only that it happened is kept, never what was sent or answered";

/// A call's arguments kept, at most; its answer takes the rest of the record.
pub(super) const ARGUMENTS_MAX: usize = 64 << 10;

/// A call of something that's pinned, kept until it's answered to be recorded. `None` for an
/// upstream that doesn't record.
pub(super) struct Seen {
    upstream: String,
    kind: &'static str,
    name: String,
    method: String,
    arguments: Value,
    started: Instant,
    /// It got as far as being sent (its hook asked first, when it has one).
    sent: bool,
    /// Made with a person's own sign-in: kept as metadata only.
    person: bool,
    /// What the detectors found in what it sent and what it answered, so far.
    found: BTreeMap<Kind, usize>,
}

impl Seen {
    /// A call from its start: until it's [`Seen::of`] what is sent, it was stopped.
    pub(super) fn begun(up: &Upstream, kind: &'static str, name: &str, method: &str) -> Option<Seen> {
        up.recording.as_ref()?;
        Some(Seen { upstream: up.id.clone(), kind, name: name.to_string(), method: method.to_string(), arguments: Value::Null, started: Instant::now(), sent: false, person: false, found: BTreeMap::new() })
    }

    pub(super) fn of(c: &hook::Call<'_>) -> Option<Seen> {
        c.up.recording.as_ref()?;
        // With masking on, what went out is kept masked as its answer is (docs/mcp.md,
        // "Sensitive data in the gateway").
        // A person's own call keeps none of what was sent.
        let mut arguments = if c.person { Value::Null } else { c.arguments.clone() };
        if !c.up.mask.is_empty() {
            roll_auth::sensitive::mask_at(&mut arguments, &c.up.mask, roll_auth::sensitive::At::Inside);
        }
        Some(Seen { upstream: c.up.id.clone(), kind: c.kind, name: c.name.to_string(), method: c.method.to_string(), arguments, started: Instant::now(), sent: true, person: c.person, found: BTreeMap::new() })
    }

    /// What the detectors found in what it sent or what it answered, counted toward its record.
    pub(super) fn found(seen: &mut Option<Seen>, found: &Findings) {
        if let Some(s) = seen {
            for (k, n) in &found.counts {
                *s.found.entry(*k).or_default() += n;
            }
        }
    }
}

/// Who a call was: its grant (a token's; a person's session is the person), the person, or the
/// operator's own token.
pub(super) fn caller(ext: &Extensions) -> Caller {
    let grant = roll_auth::Grant::on(ext);
    let person = ext.get::<roll_auth::SignedIn>().map(|p| p.user.clone()).or_else(|| grant.and_then(|g| g.user.as_deref().map(str::to_string)));
    let token = grant.filter(|g| g.kind != roll_auth::GrantKind::Session).map(|g| g.id.to_string());
    Caller { operator: grant.is_none() && person.is_none(), grant: token, person }
}

/// `v` kept within `budget` bytes of JSON: whole, or its JSON text cut at a character with a
/// marker of how much more there was (`{cut: {bytes, kept}, text}`). The bytes cut.
fn fit(v: Value, budget: usize) -> (Value, usize) {
    let text = v.to_string();
    if text.len() <= budget {
        return (v, 0);
    }
    let mut end = budget;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text.len() - end;
    (json!({ "cut": { "bytes": cut, "kept": end }, "text": format!("{}… [cut: {cut} more bytes]", &text[..end]) }), cut)
}

/// What a record keeps of a call: its arguments and the answer it got, credentials out, each cut
/// to fit; and how many bytes were cut.
fn content(arguments: &Value, answer: &Value) -> (Value, usize) {
    let (arguments, cut_args) = fit(hook::shown(arguments, true), ARGUMENTS_MAX);
    let left = recordings::CONTENT_MAX.saturating_sub(arguments.to_string().len());
    let (answer, cut_answer) = fit(hook::shown(answer, false), left);
    (json!({ "arguments": arguments, "answer": answer }), cut_args + cut_answer)
}

/// How a call went, from its answer: `answered`, `tool_error`, or the refusal's code.
fn outcome(status: StatusCode, answer: &Value) -> String {
    if status.is_success() {
        return if answer["is_error"] == true { "tool_error" } else { "answered" }.to_string();
    }
    answer["code"].as_str().filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).unwrap_or("refused").to_string()
}

impl Gateway {
    /// `resp`, after it's recorded when `seen` says the call is to be: the same answer, whatever
    /// happens to the record.
    pub(super) async fn recorded(&self, seen: Option<Seen>, resp: Response, ext: &Extensions) -> Response {
        let Some(seen) = seen else { return resp };
        let Some(seal) = self.settings.seal.clone() else { return resp };
        let took = seen.started.elapsed();
        let (parts, body) = resp.into_parts();
        // The route's own answer, already whole in memory.
        let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", "the call's answer couldn't be read");
        };
        let answer: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let audit = ext.get::<roll_auth::AuditRow>().map(|r| r.0.clone());
        if !seen.sent {
            let stop = stopped::Stop { upstream: seen.upstream, kind: seen.kind, name: seen.name, method: seen.method, outcome: outcome(parts.status, &answer), caller: caller(ext) };
            let time = stopped::Time { at: crate::code_sql_now(), status: parts.status.as_u16(), duration_ms: took.as_millis() as i64, audit };
            self.stopped.record(&self.access, &seal, stop, time).await;
            return Response::from_parts(parts, axum::body::Body::from(bytes));
        }
        // Kinds and counts, never a value; none for a person's own call.
        let sensitive: Option<BTreeMap<String, u64>> = (!seen.person).then(|| seen.found.iter().map(|(k, n)| (k.as_str().to_string(), *n as u64)).collect());
        let (kept, cut) = match seen.person {
            true => (json!({ "withheld": WITHHELD }), 0),
            false => content(&seen.arguments, &answer),
        };
        let id = recordings::new_record_id();
        match seal.seal(&recordings::bound(&seen.upstream, &id), &kept.to_string()) {
            Err(e) => tracing::warn!(upstream = %seen.upstream, "an upstream MCP call couldn't be recorded: {e}"),
            Ok(sealed) => {
                let (a, who, status) = (self.access.clone(), caller(ext), parts.status);
                let outcome = outcome(status, &answer);
                let at = crate::code_sql_now();
                let kept = blocking(move || {
                    a.keep_recording(&NewRecording {
                        id: &id,
                        upstream: &seen.upstream,
                        at,
                        kind: seen.kind,
                        name: &seen.name,
                        method: &seen.method,
                        caller: &who,
                        outcome: &outcome,
                        status: status.as_u16(),
                        duration_ms: took.as_millis() as i64,
                        audit: audit.as_deref(),
                        cut_bytes: cut as i64,
                        sensitive: sensitive.as_ref(),
                        stopped: None,
                        sealed: &sealed,
                    })
                })
                .await;
                if let Err(e) = kept {
                    tracing::warn!(error = %e, "an upstream MCP call couldn't be recorded");
                }
            }
        }
        Response::from_parts(parts, axum::body::Body::from(bytes))
    }

    /// The upstream `id` for a request about its records: the deployment's are the operator's
    /// (and its tokens'), a project's its members' as the gate decided.
    async fn recorded_upstream(&self, id: &str, ext: &Extensions) -> Result<Upstream, Error> {
        let (up, _) = self.read(id).await?;
        if !self.operator(ext) && up.project.is_none() {
            return Err(Error::Forbidden("an upstream of the whole deployment's records are the operator's".into()));
        }
        Ok(up)
    }

    /// Whether a request sees everyone's records of `up`, or only its own: whoever manages it or
    /// may reveal on it sees everyone's.
    fn sees_all(&self, ext: &Extensions, up: &Upstream) -> bool {
        match roll_auth::Grant::on(ext) {
            None => self.operator(ext),
            Some(_) => self.manages(ext, up) || grant_allows(ext, up, Action::Reveal),
        }
    }
}

/// `PUT /v1/mcp/upstreams/{id}/recording {retention_days?}`: record the upstream's calls, kept
/// `retention_days` (30 by default, at most 365) → the upstream. Like a hook, it's the operator's
/// to turn on, or in a project its admin's in their own session: never a token's.
pub(super) async fn set(State(g): G, Path(id): Path<String>, ext: Extensions, body: axum::body::Bytes) -> Result<Response, Error> {
    let up = g.must_manage(&id, &ext).await?;
    may_record(&g, &ext, &up)?;
    let fields = if body.iter().all(u8::is_ascii_whitespace) {
        serde_json::Map::new()
    } else {
        let v: Value = serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
        v.as_object().cloned().ok_or_else(|| Error::BadRequest("the body is {retention_days?}".into()))?
    };
    if let Some(k) = fields.keys().find(|k| k.as_str() != "retention_days") {
        return Err(Error::BadRequest(format!("unknown field {k:?}: recording takes retention_days")));
    }
    let days = match fields.get("retention_days") {
        None | Some(Value::Null) => recordings::RETENTION_DEFAULT,
        Some(d) => d.as_u64().and_then(|d| u32::try_from(d).ok()).filter(|d| recordings::retention_problem(*d).is_none()).ok_or_else(|| Error::BadRequest(recordings::retention_problem(0).unwrap_or_default()))?,
    };
    if g.settings.seal.is_none() {
        return Err(Error::BadRequest("recording isn't on this server (records are sealed with ROLL_SECRET_KEY)".into()));
    }
    let (a, uid, who) = (g.access.clone(), up.id.clone(), by(&ext));
    let up = blocking(move || a.set_recording(&uid, Some(days), &who)).await?;
    tracing::info!(upstream = %up.id, name = %up.name, retention_days = days, by = %by(&ext), "an upstream MCP server's calls are recorded");
    Ok(Json(json!(up)).into_response())
}

/// `DELETE /v1/mcp/upstreams/{id}/recording` → 204: record nothing more. What was kept stays
/// until its retention ends (removing the upstream removes it all).
pub(super) async fn off(State(g): G, Path(id): Path<String>, ext: Extensions) -> Result<StatusCode, Error> {
    let up = g.must_manage(&id, &ext).await?;
    may_record(&g, &ext, &up)?;
    let (a, uid, who) = (g.access.clone(), up.id.clone(), by(&ext));
    blocking(move || a.set_recording(&uid, None, &who)).await?;
    tracing::info!(upstream = %up.id, name = %up.name, by = %by(&ext), "an upstream MCP server's calls are no longer recorded");
    Ok(StatusCode::NO_CONTENT)
}

/// Who may turn recording on or off: whoever may set the upstream's hook.
fn may_record(g: &Gateway, ext: &Extensions, up: &Upstream) -> Result<(), Error> {
    if g.sets_secrets(ext, up.project.is_some()) {
        return Ok(());
    }
    Err(Error::Forbidden("recording an upstream's calls is the operator's to turn on or off, or a project admin's in their own session: a token never does".into()))
}

/// `GET /v1/mcp/upstreams/{id}/recordings?limit=&before=`: the records that haven't expired,
/// newest first, never their content: `{upstream, recording, whose, records}`. `whose` is `all`
/// for whoever manages the upstream or may reveal on it, else `own`: the caller's own calls.
pub(super) async fn list(State(g): G, Path(id): Path<String>, ext: Extensions, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>, Error> {
    let up = g.recorded_upstream(&id, &ext).await?;
    let limit = match q.get("limit") {
        None => 50,
        Some(l) => l.parse::<usize>().ok().filter(|l| (1..=recordings::LIST_MAX).contains(l)).ok_or_else(|| Error::BadRequest(format!("limit is a number from 1 to {}", recordings::LIST_MAX)))?,
    };
    let before = match q.get("before") {
        None => None,
        Some(b) => Some(b.parse::<i64>().map_err(|_| Error::BadRequest("before is a time in unix milliseconds".into()))?),
    };
    let all = g.sees_all(&ext, &up);
    let me = caller(&ext);
    let (a, uid) = (g.access.clone(), up.id.clone());
    let records = blocking(move || {
        let whose = if all { Whose::All } else { Whose::Own { grant: me.grant.as_deref(), person: me.person.as_deref() } };
        a.recordings(&uid, whose, before, limit)
    })
    .await?;
    Ok(Json(json!({ "upstream": up.id, "name": up.name, "recording": up.recording, "whose": if all { "all" } else { "own" }, "records": records })))
}

/// `GET /v1/mcp/upstreams/{id}/recordings/{rec}`: one record with its content, `{…record,
/// outside: true, content: {arguments, answer}}`. The gate decided `reveal` on the upstream (the
/// answer is whatever the upstream told anyone); every read is audited.
pub(super) async fn one(State(g): G, Path((id, rec)): Path<(String, String)>, ext: Extensions) -> Result<Response, Error> {
    let up = g.recorded_upstream(&id, &ext).await?;
    let (a, uid, rid) = (g.access.clone(), up.id.clone(), rec.clone());
    let Some((record, sealed)) = blocking(move || a.recording(&uid, &rid)).await? else {
        return Ok(refuse(StatusCode::NOT_FOUND, "not_found", format!("{} has no record {} (or it expired)", up.name, super::clip(&rec, 64))));
    };
    let opened = g.settings.seal.as_ref().map(|s| s.open(&recordings::bound(&up.id, &record.id), &sealed));
    let content: Value = match opened {
        Some(Ok(text)) => serde_json::from_str(&text).unwrap_or(Value::Null),
        _ => return Ok(refuse(StatusCode::CONFLICT, "unsealable", "this record can't be opened with this server's ROLL_SECRET_KEY")),
    };
    let (a, uid, rid, who) = (g.access.clone(), up.id.clone(), record.id.clone(), caller(&ext));
    let _ = blocking(move || {
        a.recording_read(&uid, &rid, &who);
        Ok(())
    })
    .await;
    let mut v = json!(record);
    v["outside"] = json!(true);
    v["content"] = content;
    Ok(Json(v).into_response())
}
