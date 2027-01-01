//! `/v1/previews`: JSON in and out, errors as `{"error": "..."}` (docs/previews.md, "HTTP
//! contract"). The routes only change desired state and ask the engine to converge; branching,
//! deploying and deleting happen in the engine.

use crate::cost::Cost;
use crate::engine::CodeWrite;
use crate::{Engine, Error, Preview, State};
use axum::extract::{Path, Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use roll_auth::stay::Stay;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use serde_json::{Value, json};
use std::sync::Arc;

type S = AxState<Arc<Engine>>;

pub fn router(engine: Arc<Engine>) -> Router {
    Router::new()
        .route("/v1/previews", get(list).post(create))
        .route("/v1/previews/events", get(events))
        .route("/v1/previews/{id}", get(one).delete(delete))
        .route("/v1/previews/{id}/refresh", post(refresh))
        .route("/v1/previews/{id}/keep", post(keep))
        .route("/v1/previews/{id}/visual/accept", post(accept_visual))
        .route("/v1/previews/{id}/visual/refuse", post(refuse_visual))
        .route("/v1/previews/{id}/regressions/accept", post(accept_regressions))
        .route("/v1/previews/{id}/sign-off", post(sign_off))
        .route("/v1/previews/{id}/approve", post(approve))
        .route("/v1/previews/{id}/visit", post(visit))
        .route("/v1/previews/{id}/env", get(vars).put(put_vars))
        .route("/v1/previews/{id}/shares", get(shares).post(share))
        .route("/v1/previews/{id}/shares/{share}", axum::routing::delete(unshare))
        .route("/v1/previews/{id}/webhooks", get(webhooks).post(webhook))
        .route("/v1/previews/{id}/webhooks/{webhook}", axum::routing::delete(unwebhook))
        .route("/v1/previews/{id}/screenshot", get(screenshot))
        .route("/v1/previews/{id}/qr.png", get(qr))
        .route("/v1/previews/{id}/connect", get(connect))
        .route("/v1/previews/{id}/notes", get(notes).post(post_note))
        .route("/v1/previews/{id}/notes/{note}/resolve", post(resolve_note))
        .route("/v1/previews/{id}/notes/{note}/assignment", axum::routing::put(assign_note))
        .route("/v1/previews/{id}/notes/{note}/work", post(note_work))
        .route("/v1/previews/{id}/ask", get(askable).post(ask))
        .route("/v1/previews/{id}/notes/{note}/crop", get(note_crop))
        .route("/v1/previews/{id}/notes/{note}/screen", post(attach_screen))
        .route("/v1/previews/{id}/notes/{note}/requests", post(attach_requests))
        .route("/v1/previews/{id}/notes/{note}/recording", get(note_recording).post(attach_recording))
        .route("/v1/previews/{id}/notes/{note}/draft", post(attach_draft))
        .route("/v1/previews/{id}/drafts/{draft}", get(note_draft))
        .route("/v1/previews/{id}/sessions", get(sessions))
        .route("/v1/previews/{id}/sessions/{session}", get(session_recording))
        .route("/v1/previews/{id}/mail", get(mails))
        .route("/v1/previews/{id}/mail/{mail}", get(mail_raw))
        .route("/v1/previews/{id}/screenshot.png", get(screenshot_link))
        .route("/v1/previews/{id}/reset", post(reset))
        .route("/v1/previews/{id}/restore-points", get(restore_points).post(save_point))
        .route("/v1/previews/{id}/restore-points/{point}", axum::routing::delete(delete_point))
        .route("/v1/previews/{id}/restore-points/{point}/restore", post(restore_point))
        .route("/v1/previews/{id}/rehearse", post(rehearse))
        .route("/v1/previews/{id}/data/{resource}", get(browse_data))
        .route("/v1/previews/{id}/data/{resource}/query", post(query_data))
        // roll's word for a preview's own service: the address is its credential (rolld's gate
        // lets it through, as the trace intake).
        .route("/v1/previews/{id}/oidc/{token}", get(oidc_token))
        // These act on running services, which live on the preview's holder in a cluster.
        .merge(
            Router::new()
                .route("/v1/previews/{id}/sleep", post(sleep))
                .route("/v1/previews/{id}/wake", post(wake))
                // Starting an earlier push again stops the oldest kept one's container.
                .route("/v1/previews/{id}/pushes/{revision}/start", post(start_push))
                .route("/v1/previews/{id}/logs", get(logs))
                .route("/v1/previews/{id}/requests", get(requests))
                // Its request log is kept on its holder too, and the replay asks through it.
                .route("/v1/previews/{id}/replay", post(replay))
                .route("/v1/previews/{id}/metrics", get(metrics))
                .route("/v1/previews/{id}/errors", get(errors))
                .route("/v1/previews/{id}/errors/count", get(error_count))
                // A shell in a running service: its session lives on the holder too.
                .route("/v1/previews/{id}/shell/sessions", post(open_shell))
                .route("/v1/previews/{id}/shell/sessions/{sh}", axum::routing::delete(close_shell))
                .route("/v1/previews/{id}/shell/sessions/{sh}/screen", get(shell_screen))
                .route("/v1/previews/{id}/shell/sessions/{sh}/keys", post(shell_keys))
                .route("/v1/previews/{id}/shell/sessions/{sh}/resize", post(shell_resize))
                .route("/v1/previews/{id}/forward", get(forward))
                .route("/v1/previews/{id}/swap", get(swap))
                // An agent's run on a page (roll MCP's `previews_try`): the browser runs here.
                .route("/v1/previews/{id}/try", post(try_page))
                .route("/v1/previews/{id}/try/{run}/screenshot", get(try_screenshot))
                // A page read through roll (roll MCP's `previews_fetch`): its services are here.
                .route("/v1/previews/{id}/fetch", get(fetch_page))
                // A session replay's pictures and fonts, as roll kept them (or read through roll as
                // a page is).
                .route("/v1/previews/{id}/notes/{note}/recording/pictures/{n}", get(note_picture))
                .route("/v1/previews/{id}/notes/{note}/recording/fonts/{n}", get(note_font))
                .route("/v1/previews/{id}/sessions/{session}/pictures/{n}", get(session_picture))
                .route("/v1/previews/{id}/sessions/{session}/fonts/{n}", get(session_font))
                // A preview's spans, kept on its holder: the intake (its token the credential) and the reads.
                .route("/v1/previews/{id}/otlp/{token}/v1/traces", post(otlp_traces).layer(axum::extract::DefaultBodyLimit::max(8 << 20)))
                .route("/v1/previews/{id}/traces", get(traces))
                .route("/v1/previews/{id}/traces/{trace}", get(trace))
                .route("/v1/previews/{id}/routes", get(routes))
                .route("/v1/previews/{id}/files", get(read_files).put(write_files))
                .route_layer(axum::middleware::from_fn_with_state(engine.clone(), on_leader))
                .with_state(engine.clone()),
        )
        .route("/v1/previews/{id}/activity", get(activity))
        .route("/v1/previews/{id}/visitors", get(visitors))
        .route("/v1/previews/projects/{project}/settings", get(settings).put(put_settings))
        .route("/v1/previews/projects/{project}/usage", get(usage))
        .route("/v1/previews/projects/{project}/notes", get(project_notes))
        .route("/v1/previews/projects/{project}/sessions", get(project_sessions))
        .route("/v1/previews/projects/{project}/session-filters", get(session_filters).post(save_session_filter))
        .route("/v1/previews/projects/{project}/session-filters/{filter}", axum::routing::delete(delete_session_filter))
        .route("/v1/previews/projects/{project}/mask-suggestions", get(mask_suggestions))
        .route("/v1/previews/projects/{project}/suggest", get(suggest))
        .route("/v1/previews/projects/{project}/subset-estimate", post(subset_estimate))
        .route("/v1/previews/projects/{project}/seed-base", get(seed_base))
        .route("/v1/previews/projects/{project}/bypass", get(bypass).post(rotate_bypass).delete(delete_bypass))
        .route("/v1/previews/projects/{project}/hooks", get(hooks).post(create_hook))
        .route("/v1/previews/projects/{project}/hooks/{hook}", axum::routing::delete(delete_hook))
        .route("/v1/previews/projects/{project}/flows", get(flows).post(make_flow))
        .route("/v1/previews/projects/{project}/flows/{flow}", get(flow).put(update_flow).delete(delete_flow))
        .route("/v1/previews/projects/{project}/flows/{flow}/recording", get(flow_recording))
        .route_layer(axum::middleware::from_fn_with_state(engine.clone(), scoped))
        // A deploy hook: the secret in its path is the credential (rolld's gate lets it through).
        .route("/v1/previews/hooks/{secret}", axum::routing::post(run_hook))
        // The whole deployment's reseal after a deployment-key rotation: the operator's (rolld's gate).
        .route("/v1/previews/health", get(health))
        // A person's own mail about notes (their session; rolld's gate lets no token here).
        .route("/v1/previews/mail/me", get(my_mail).put(put_my_mail))
        // A mail's one-click unsubscribe link: public (rolld's gate lets it through), its signed
        // token the credential.
        .route("/v1/previews/unsubscribe", get(unsubscribe_page).post(unsubscribe))
        .with_state(engine)
}

/// The projects a signed-in person who isn't an admin may see previews of: the ones they're a
/// member of, as the workspace API scopes them (what their role lets them do there, roll-access
/// decides). `None`: every project (tokens, the operator, admins).
#[derive(Clone)]
struct Visible(Option<std::collections::HashSet<String>>);

impl Visible {
    fn sees(&self, project: &str) -> bool {
        self.0.as_ref().is_none_or(|p| p.contains(project))
    }
}

/// Another owner's preview or project is a 404 to a signed-in person (as the workspace's own
/// projects are), so they can't learn it exists. The screenshot's signed link stays public.
async fn scoped(AxState(e): S, mut req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let who = req.extensions().get::<roll_auth::SignedIn>().filter(|u| !u.admin).map(|u| u.user.clone());
    // roll-access decided a person's request by their role (their session's grant, or their token's,
    // is beside it). Without one it came another way (in process, past the gate): only the
    // projects they own, so reaching this router directly never widens a member's role.
    let decided = req.extensions().get::<roll_auth::Grant>().is_some();
    // The path's segments as the handlers read them (percent-decoded): a client may encode an id
    // (`pv%5Fabc`), and a check on the raw one would look up nothing.
    let segs = segments(req.uri().path().trim_start_matches("/v1/previews"));
    let rest: Vec<&str> = segs.iter().map(String::as_str).collect();
    // `POST …/{id}/visit` is a person's browser session by design (roll-access's catalogue has no
    // row for it, so it never decides a role there): their memberships bound which previews they
    // can find, and `visit_ticket` asks whether their role opens the project's (`may_open`).
    let visit = req.method() == axum::http::Method::POST && matches!(rest.as_slice(), [_, "visit"]);
    let visible = match who {
        None => Visible(None),
        Some(user) => {
            let e2 = e.clone();
            match blocking(e2, move |e| if decided || visit { e.projects_of(&user) } else { e.projects_owned(&user) }).await {
                Ok(ids) => Visible(Some(ids)),
                Err(err) => return err.into_response(),
            }
        }
    };
    let project = match rest.as_slice() {
        ["projects", project, ..] => Some(project.to_string()),
        [_, "screenshot.png"] => None,
        [id, ..] => match e.store.row(id) {
            Ok(r) => Some(r.project_id),
            Err(_) => None,
        },
        [] => None,
    };
    if let Some(p) = project
        && !visible.sees(&p)
    {
        return Error::NotFound("no such preview or project".into()).into_response();
    }
    req.extensions_mut().insert(visible);
    // A person's session on a member route (docs/members.md): roll-access decided it by their role
    // in the project, and its grant is them, not a token. Without it the handlers see the person,
    // as they did before members (their name, a person's accept).
    if req.extensions().get::<roll_auth::Grant>().is_some_and(|g| g.kind == roll_auth::GrantKind::Session) {
        req.extensions_mut().remove::<roll_auth::Grant>();
    }
    next.run(req).await
}

/// A path's non-empty segments, each percent-decoded as axum's `Path` decodes it (`+` is itself:
/// it's a query's space, not a path's).
fn segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(|seg| {
            let b = seg.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                if b[i] == b'%'
                    && let (Some(h), Some(l)) = (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex))
                {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        })
        .collect()
}

/// Run on the preview's holder (`preview:<id>`), which runs its services, forwarding if need be.
async fn on_leader(AxState(e): S, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let Some(cluster) = e.cluster.get().cloned() else { return next.run(req).await };
    // Decoded as the handler's `Path` is, so the lease named is the preview the handler serves.
    let mut segs = segments(req.uri().path()).into_iter().skip(2);
    let id = segs.next().unwrap_or_default();
    // Only a preview has a holder. (The node that sent this one on has looked already.)
    if req.extensions().get::<roll_cluster::Forwarded>().is_none() {
        let token = (segs.next().as_deref() == Some("otlp")).then(|| segs.next().unwrap_or_default());
        let of = id.clone();
        let known = blocking(e, move |e| match token {
            Some(token) => e.check_trace_token(&of, &token),
            None => check_id(&of).and_then(|()| e.store.row(&of).map(drop)),
        });
        if let Err(e) = known.await {
            return e.into_response();
        }
    }
    cluster
        .dispatch_waiting_with(&crate::engine::preview_key(&id), req, move |req, guard| async move {
            let resp = roll_cluster::ran(next.run(req).await);
            // (A node that stops stays in the cluster until the answer is sent: another may be passing it on. Not for an event stream,
            // which has no end to wait for.)
            match code_preview::leaving::is_event_stream(&resp) {
                true => resp,
                false => guard.let_go().until_sent(resp),
            }
        })
        .await
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match &self {
            Error::BadRequest(_) => StatusCode::BAD_REQUEST,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Conflict(_) | Error::RulesUnread { .. } => StatusCode::CONFLICT,
            Error::Forbidden(_) | Error::ApprovalRequired(_) => StatusCode::FORBIDDEN,
            Error::SignedOut(_) => StatusCode::UNAUTHORIZED,
            Error::TooMany(_) => StatusCode::TOO_MANY_REQUESTS,
            Error::Unavailable(_) | Error::Full(..) => StatusCode::SERVICE_UNAVAILABLE,
            Error::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Error::Db(e) if e.is_unavailable() => StatusCode::SERVICE_UNAVAILABLE,
            Error::Db(code_sql::Error::Unfit(why)) => return Error::BadRequest((*why).into()).into_response(),
            Error::Db(_) | Error::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut answer = json!({ "error": self.to_string() });
        if let Error::SignedOut(_) = &self {
            answer["code"] = json!("unauthorized");
        }
        if let Error::ApprovalRequired(a) = &self {
            answer["code"] = json!(a.code);
            for (k, v) in &a.fields {
                answer[k] = v.clone();
            }
        }
        let mut answer = (status, Json(answer)).into_response();
        if let Error::Full(secs, _) = &self {
            answer.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from(*secs));
        }
        answer
    }
}

impl From<roll_auth::stay::Refused> for Error {
    fn from(why: roll_auth::stay::Refused) -> Error {
        use roll_auth::stay::Refused;
        match why {
            Refused::Gone => Error::SignedOut(why.to_string()),
            Refused::NotThis => Error::Forbidden(why.to_string()),
            Refused::Unsure => Error::Unavailable(why.to_string()),
        }
    }
}

/// Every name a signed-in person goes by (their handle, their linked GitHub logins), as a change's
/// author may be written with either. Read for sure: an error refuses.
async fn aliases_of(e: &Arc<Engine>, who: Option<&roll_auth::SignedIn>) -> crate::Result<Vec<String>> {
    let Some(u) = who else { return Ok(Vec::new()) };
    Ok(names_of(e, u.user.clone(), Some(u.handle.clone())).await?.all())
}

/// Every name person `user` (`usr_…`) goes by: `handle` when known, and what roll's accounts say
/// (their handle, their linked GitHub logins). Read for sure: an error refuses.
async fn names_of(e: &Arc<Engine>, user: String, handle: Option<String>) -> crate::Result<crate::ports::Names> {
    let mut names = match e.visitors.get().cloned() {
        Some(v) => tokio::task::spawn_blocking(move || v.names_of(&user)).await.map_err(|err| Error::Internal(err.to_string()))?.map_err(|err| Error::Internal(format!("reading who you are on GitHub: {err}")))?,
        None => crate::ports::Names::default(),
    };
    if let Some(h) = handle {
        names.handle = h;
    }
    Ok(names)
}

/// Run `f` off the async runtime: the store blocks on its database.
async fn blocking<T: Send + 'static>(e: Arc<Engine>, f: impl FnOnce(&Engine) -> crate::Result<T> + Send + 'static) -> crate::Result<T> {
    tokio::task::spawn_blocking(move || f(&e)).await.map_err(|e| Error::Internal(e.to_string()))?
}

fn body<T: DeserializeOwned>(b: &Bytes) -> crate::Result<T> {
    let b: &[u8] = if b.is_empty() { b"{}" } else { b };
    serde_json::from_slice(b).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))
}

pub(crate) fn check_id(id: &str) -> crate::Result<()> {
    match id.strip_prefix("pv_") {
        Some(rest) if !rest.is_empty() && rest.len() <= 32 && rest.bytes().all(|b| b.is_ascii_alphanumeric()) => Ok(()),
        _ => Err(Error::NotFound(format!("no preview {id}"))),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    project: Option<String>,
    state: Option<String>,
    /// Only previews with open notes (`open`), or with open notes nobody has answered
    /// (`unanswered`).
    notes: Option<String>,
    /// `me`: only the previews of the caller's own changes (their author, or who made one by hand).
    by: Option<String>,
    /// `me`: only the previews with something waiting on the caller (a review their change asks
    /// of them, notes assigned to them or that mention them), each saying what (`waiting`).
    #[serde(rename = "for")]
    waiting_on: Option<String>,
}

/// Whose previews a list's `by=` and `for=` take: the caller's own.
const WHOSE: [&str; 1] = ["me"];

/// The person a list is asked `by=me` or `for=me` of: their account, every name they go by, and
/// the projects they're on when they're behind a token (a person's token sees only those, as
/// their session does; a session's are the gate's).
struct Me {
    user: String,
    names: crate::ports::Names,
    projects: Option<Visible>,
}

/// The caller as a person (signed in, or behind their token): the operator isn't one.
async fn me(e: &Arc<Engine>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, what: &str) -> crate::Result<Me> {
    match (who, grant.and_then(|axum::Extension(g)| g.user)) {
        (Some(axum::Extension(u)), _) => Ok(Me { names: names_of(e, u.user.clone(), Some(u.handle)).await?, user: u.user, projects: None }),
        (None, Some(user)) => {
            let user = user.to_string();
            let names = names_of(e, user.clone(), None).await?;
            let of = user.clone();
            Ok(Me { names, projects: Some(Visible(Some(blocking(e.clone(), move |e| e.projects_of(&of)).await?))), user })
        }
        (None, None) => Err(Error::BadRequest(format!("{what}: the operator has none"))),
    }
}

/// Which notes a `notes=`/`state=` filter keeps: `Some(true)` only unanswered ones.
fn notes_filter(s: Option<&str>) -> crate::Result<Option<bool>> {
    match s {
        None => Ok(None),
        Some("open") => Ok(Some(false)),
        Some("unanswered") => Ok(Some(true)),
        Some(other) => Err(Error::BadRequest(format!("notes are open or unanswered, not {other}"))),
    }
}

async fn list(
    AxState(e): S,
    axum::Extension(visible): axum::Extension<Visible>,
    who: Option<axum::Extension<roll_auth::SignedIn>>,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    Query(q): Query<ListQuery>,
) -> crate::Result<Json<Vec<Preview>>> {
    let state = q.state.as_deref().map(State::parse).transpose()?;
    let with_notes = notes_filter(q.notes.as_deref())?;
    // `by=me`, `for=me`: every name the caller goes by, the person signed in or behind their
    // token. A person's token sees only the projects its person is on, as their session does.
    for (name, value) in [("by", &q.by), ("for", &q.waiting_on)] {
        if let Some(other) = value.as_deref().filter(|v| !WHOSE.contains(v)) {
            return Err(Error::BadRequest(format!("{name} is me, not {other}")));
        }
    }
    let (person, visible) = match (q.by.is_some(), q.waiting_on.is_some()) {
        (false, false) => (None, visible),
        (by, _) => {
            let mut me = me(&e, who, grant, if by { "by=me lists a person's own previews" } else { "for=me lists what waits on a person" }).await?;
            let visible = me.projects.take().unwrap_or(visible);
            (Some(me), visible)
        }
    };
    let rows = blocking(e.clone(), move |e| {
        if let Some(p) = &q.project {
            if !visible.sees(p) {
                return Err(Error::NotFound("no such preview or project".into()));
            }
            e.workspace_project(p)?;
        }
        let rows = e.store.rows(q.project.as_deref())?;
        Ok(rows.into_iter().filter(|r| visible.sees(&r.project_id) && state.is_none_or(|s| r.state == s)).collect::<Vec<_>>())
    })
    .await?;
    let rows = match &person {
        Some(me) if q.by.is_some() => e.authored_by(rows, &me.names).await?,
        _ => rows,
    };
    // Every row's open notes, counted in one read of them all (never one per row). One being
    // deleted counts none, as the project's notes list none of its.
    let open = e.open_notes_in(rows.iter().filter(|r| r.desired != crate::Desired::Deleted)).await.map_err(|err| Error::Internal(format!("{err:#}")))?;
    // `for=me`: what of each waits on the caller, and only the rows with anything.
    let waiting = match &person {
        Some(me) if q.waiting_on.is_some() => Some(e.waiting_on(&rows, &me.user, &me.names, &open).await?),
        _ => None,
    };
    blocking(e, move |e| {
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let count = open.get(&r.id).map(|n| crate::notes::NoteCount::of(n));
            match (with_notes, count) {
                (Some(_), None) => continue,
                (Some(true), Some(n)) if n.unanswered == 0 => continue,
                _ => {}
            }
            let waits = waiting.as_ref().map(|w| w.get(&r.id).copied());
            if waits == Some(None) {
                continue;
            }
            let mut p = e.store.view(r)?.light();
            p.notes = count;
            p.waiting = waits.flatten();
            out.push(p);
        }
        Ok(out)
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectNotesQuery {
    /// `open` (the default) or `unanswered`.
    state: Option<String>,
    limit: Option<usize>,
    /// The `next` of the page before.
    after: Option<String>,
    /// Only the notes assigned to this roll handle, to the caller (`me`), or to nobody (`none`).
    assignee: Option<String>,
    /// Only the notes of this priority (`urgent`, `high`, `medium` or `low`).
    priority: Option<String>,
}

/// A priority as a caller names it: 400 for any other word.
fn priority_of(s: &str) -> crate::Result<crate::notes::Priority> {
    crate::notes::Priority::parse(s).ok_or_else(|| Error::BadRequest(format!("priority is urgent, high, medium or low, not {s}")))
}

/// Whether the caller reads preview `r`, asked of the gate's own decision: a person's (their
/// session, or their token within it) through [`roll_auth::Reach`], a token's by its grant. The
/// operator, an admin and an open daemon carry neither and read every one. Blocking.
fn reads(ext: &axum::http::Extensions, r: &crate::store::Row) -> bool {
    use roll_auth::scope::{Action, Outcome, Resource};
    if let Some(reach) = roll_auth::Reach::on(ext) {
        return reach.allows(&r.id, Action::Read);
    }
    let preview = Resource { product: "previews".into(), id: Some(r.id.clone()), project: Some(r.project_id.clone()), environment: Some("preview".into()), protected: Some(false), ..Default::default() };
    roll_auth::Grant::on(ext).is_none_or(|g| g.allows(&preview, Action::Read) == Outcome::Allow)
}

/// A project's open notes across its previews, newest first, a page at a time (`{notes, next}`):
/// each note names its preview and change. Only the previews the caller reads are read from: a
/// grant that names some of the project's previews sees those previews' notes and no others.
async fn project_notes(
    AxState(e): S,
    Path(project): Path<String>,
    who: Option<axum::Extension<roll_auth::SignedIn>>,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    Query(q): Query<ProjectNotesQuery>,
    ext: axum::http::Extensions,
) -> crate::Result<Json<Value>> {
    let unanswered = notes_filter(q.state.as_deref())?.unwrap_or(false);
    let assignee = match q.assignee.as_deref().map(|a| a.trim_start_matches('@')) {
        None => None,
        Some("none") => Some(None),
        Some("me") => Some(Some(me(&e, who, grant, "assignee=me lists a person's own notes").await?.names.handle)),
        Some(handle) if !handle.is_empty() && handle.len() <= 39 => Some(Some(handle.to_string())),
        Some(_) => return Err(Error::BadRequest("assignee is a roll handle, me or none".into())),
    };
    let only = crate::engine::NotesFilter { unanswered, assignee, priority: q.priority.as_deref().map(priority_of).transpose()? };
    let limit = q.limit.unwrap_or(50).clamp(1, crate::notes::PROJECT_NOTES_MAX);
    let after = match q.after.as_deref() {
        None => None,
        Some(a) => Some(crate::notes::parse_cursor(a).ok_or_else(|| Error::BadRequest("after is a page's next".into()))?),
    };
    let rows = blocking(e.clone(), move |e| {
        e.workspace_project(&project)?;
        Ok(e.store.rows(Some(&project))?.into_iter().filter(|r| reads(&ext, r)).collect::<Vec<_>>())
    })
    .await?;
    let (notes, next) = e.project_notes(&rows, &only, after, limit).await.map_err(|err| Error::Internal(format!("{err:#}")))?;
    let mut v = json!({ "notes": notes, "next": next });
    mark_guests(&mut v);
    Ok(Json(v))
}

/// What a project's list of kept sessions is filtered by, as a caller gives it in the list's
/// address or saves it (`…/session-filters`): the filter's own fields, checked in one place
/// ([`SessionFields::steps`]), and never anything of a session.
#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct SessionFields {
    /// The person's handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    /// The page, exactly (its path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    /// `error`, `request`, `rage` or `sample`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    /// Words in the page, its errors' words, its requests' paths or its console lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    q: Option<String>,
    /// What its person did (`click:<selector>`, `visit:<path>`, `error`, `status:<n>`), and
    /// each `then` after the one before: a funnel of up to [`crate::recording::FUNNEL_STEPS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    did: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    then: Vec<String>,
}

impl SessionFields {
    /// Its steps in order (`did`, then each `then`), once every field is one roll reads: 400 for
    /// a `why` it doesn't know, a field past its length, a step it can't read, `then` without
    /// `did`, or more steps than a funnel has.
    fn steps(&self) -> crate::Result<Vec<crate::recording::Step>> {
        let why = self.why.as_deref().unwrap_or("");
        if !why.is_empty() && !SESSION_WHY.contains(&why) {
            return Err(Error::BadRequest(format!("why is error, request, rage or sample, not {why}")));
        }
        for (name, v, most) in [("q", &self.q, 200), ("by", &self.by, 100), ("path", &self.path, 300), ("preview", &self.preview, 64), ("branch", &self.branch, 255)] {
            if v.as_deref().is_some_and(|v| v.chars().count() > most) {
                return Err(Error::BadRequest(format!("{name} is {most} characters at most")));
            }
        }
        if !self.then.is_empty() && self.did.is_none() {
            return Err(Error::BadRequest("then is what was done after did: give did too".into()));
        }
        let most = crate::recording::FUNNEL_STEPS;
        if self.did.iter().len() + self.then.len() > most {
            return Err(Error::BadRequest(format!("a funnel is {most} steps at most: did and {} then", most - 1)));
        }
        let names = std::iter::once("did").chain(std::iter::repeat("then"));
        self.did
            .iter()
            .chain(&self.then)
            .zip(names)
            .map(|(s, name)| crate::recording::Step::parse(s).ok_or_else(|| Error::BadRequest(format!("{name} is click:<selector>, visit:<path>, error or status:<100 to 599>, not {}", s.chars().take(60).collect::<String>()))))
            .collect()
    }
}

/// The rest of a project's list's address: its time, its page and where it starts. `then` may
/// come more than once (a funnel's steps, in order), so it's read apart ([`project_sessions`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectSessionsQuery {
    by: Option<String>,
    path: Option<String>,
    why: Option<String>,
    preview: Option<String>,
    branch: Option<String>,
    q: Option<String>,
    did: Option<String>,
    /// Kept after this and up to `until` (ms).
    since: Option<i64>,
    until: Option<i64>,
    limit: Option<usize>,
    /// The `next` of the page before.
    after: Option<String>,
}

/// The most sessions a page of a project's list holds.
const PROJECT_SESSIONS_MAX: usize = 100;
/// Why a session was kept, as a project's list filters it (`sample`: nothing went wrong).
const SESSION_WHY: [&str; 4] = ["error", "request", "rage", "sample"];

/// A project's kept sessions across its previews, newest first, a page at a time (`{sessions,
/// next, people, funnel, on, days}`): filtered by person, page, why, preview, branch and time, by
/// what its person did (`did`, and each `then` after the one before: a funnel, counted over what
/// the page read), and searched in each one's page, errors, request paths and console lines
/// (`q`). Only the previews the caller reads are read from, each asked as its notes are
/// ([`reads`]), so a grant that names some of the project's previews sees those previews'
/// sessions and no others. A fork's preview's are outside.
async fn project_sessions(AxState(e): S, Path(project): Path<String>, axum::extract::RawQuery(raw): axum::extract::RawQuery, ext: axum::http::Extensions) -> crate::Result<Response> {
    let (then, rest): (Vec<(String, String)>, Vec<_>) = url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()).into_owned().partition(|(k, _)| k == "then");
    let rest = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(rest).finish();
    let uri: axum::http::Uri = format!("/?{rest}").parse().map_err(|_| Error::BadRequest("the query isn't one".into()))?;
    let Query(q) = Query::<ProjectSessionsQuery>::try_from_uri(&uri).map_err(|err| Error::BadRequest(err.body_text()))?;
    let limit = q.limit.unwrap_or(50).clamp(1, PROJECT_SESSIONS_MAX);
    let after = match q.after.as_deref() {
        None => None,
        Some(a) => Some(a.split_once('.').and_then(|(at, id)| Some((at.parse::<i64>().ok()?, id.to_string()))).filter(|(_, id)| session_id_ok(id)).ok_or_else(|| Error::BadRequest("after is a page's next".into()))?),
    };
    let fields = SessionFields { by: q.by, path: q.path, why: q.why, preview: q.preview, branch: q.branch, q: q.q, did: q.did, then: then.into_iter().map(|(_, v)| v).collect() };
    let steps = fields.steps()?;
    let filter = crate::store::SessionFilter { by: fields.by.unwrap_or_default(), path: fields.path.unwrap_or_default(), why: fields.why.unwrap_or_default(), since: q.since.unwrap_or(0), until: q.until, after, steps };
    let (only_preview, only_branch, words) = (fields.preview, fields.branch, fields.q.unwrap_or_default());
    let v = blocking(e, move |e| {
        e.workspace_project(&project)?;
        let rows: Vec<_> = e.store.rows(Some(&project))?.into_iter().filter(|r| only_preview.as_ref().is_none_or(|p| *p == r.id) && only_branch.as_ref().is_none_or(|b| r.branch.as_ref() == Some(b)) && reads(&ext, r)).collect();
        let page = e.project_sessions(&project, &rows, filter, words.trim(), limit)?;
        let rule = e.store.settings(&project)?.sessions;
        Ok(json!({ "sessions": page.sessions, "next": page.next, "people": page.people, "funnel": page.funnel, "on": rule.on, "days": rule.days }))
    })
    .await?;
    let outside = v["sessions"].as_array().is_some_and(|s| s.iter().any(|s| s["outside"] == true));
    let mut resp = ([(axum::http::header::CACHE_CONTROL, "private, no-store")], Json(v)).into_response();
    if outside {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// `GET …/session-filters` → `{filters: [{id, name, filter, by, at}]}`: the project's saved
/// filters of its sessions, in the order they were made, for whoever reads its previews (the
/// catalogue's row); one naming a preview the caller doesn't read isn't listed.
async fn session_filters(AxState(e): S, Path(project): Path<String>, ext: axum::http::Extensions) -> crate::Result<Json<Value>> {
    let filters = blocking(e, move |e| {
        e.workspace_project(&project)?;
        let readable: std::collections::HashSet<String> = e.store.rows(Some(&project))?.into_iter().filter(|r| r.desired != crate::Desired::Deleted && reads(&ext, r)).map(|r| r.id).collect();
        Ok(e.store.session_filters(&project)?.into_iter().filter(|f| f.filter["preview"].as_str().is_none_or(|p| readable.contains(p))).collect::<Vec<_>>())
    })
    .await?;
    Ok(Json(json!({ "filters": filters })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSessionFilter {
    name: String,
    filter: SessionFields,
}

/// The most characters a saved filter's name has.
const FILTER_NAME_MAX: usize = 60;

/// `{name, filter}` → 201 `{filter}`: a saved filter of the project's sessions, made by whoever
/// manages its previews' rules (the catalogue's row: admin, as the rules are). `filter` holds the
/// list's own fields, checked as its address is, and at least one of them; 409 for a name the
/// project has or past [`crate::store::SAVED_FILTERS`].
async fn save_session_filter(AxState(e): S, Path(project): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Response> {
    let NewSessionFilter { name, filter } = body(&b)?;
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > FILTER_NAME_MAX || name.chars().any(char::is_control) {
        return Err(Error::BadRequest(format!("name is one line of 1 to {FILTER_NAME_MAX} characters")));
    }
    filter.steps()?;
    let filter = serde_json::to_value(&filter).map_err(|err| Error::Internal(err.to_string()))?;
    if filter.as_object().is_none_or(|o| o.is_empty()) {
        return Err(Error::BadRequest("filter names at least one of by, path, why, preview, branch, q or did".into()));
    }
    let (_, by) = maker_of(who, grant);
    let saved = blocking(e, move |e| {
        e.workspace_project(&project)?;
        e.store.save_session_filter(&project, &name, &filter, &by)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(json!({ "filter": saved }))).into_response())
}

/// `DELETE …/session-filters/{filter}` → 204: one of the project's saved filters gone (admin, as
/// making one is).
async fn delete_session_filter(AxState(e): S, Path((project, filter)): Path<(String, String)>) -> crate::Result<StatusCode> {
    blocking(e, move |e| {
        e.workspace_project(&project)?;
        e.store.delete_session_filter(&project, &filter)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsQuery {
    after: Option<i64>,
    limit: Option<usize>,
    latest: Option<String>,
    /// Seconds to wait for an event when there's none after `after` yet (a long poll).
    wait: Option<u64>,
}

/// What happened to previews after `after`, oldest first (`{events, next}`; `next` is where to
/// ask from again, past the events the caller doesn't see too). `latest=1`: none, and the newest
/// seq, to follow from now on. `wait`: with none the caller sees yet, the answer waits up to that
/// many seconds for one (at most [`crate::store::EVENTS_WAIT_MAX_S`]); another project's event
/// doesn't end the wait.
async fn events(AxState(e): S, axum::Extension(visible): axum::Extension<Visible>, Query(q): Query<EventsQuery>) -> crate::Result<Json<Value>> {
    let latest = matches!(q.latest.as_deref(), Some("1" | "true"));
    if latest && q.after.is_some() {
        return Err(Error::BadRequest("latest or after, not both".into()));
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let wait = match q.wait {
        Some(w) if latest || w == 0 || w > crate::store::EVENTS_WAIT_MAX_S => {
            return Err(Error::BadRequest(format!("wait is 1 to {} seconds, and not with latest", crate::store::EVENTS_WAIT_MAX_S)));
        }
        w => w.map(std::time::Duration::from_secs),
    };
    let after = q.after.unwrap_or(0);
    if let Some(w) = wait {
        let (seen, next) = e.store.wait_events(after, limit, w, move |project| visible.sees(project)).await?;
        return Ok(Json(json!({ "events": seen, "next": next })));
    }
    blocking(e, move |e| {
        if latest {
            return Ok(json!({ "events": [], "next": e.store.latest_event()? }));
        }
        let got = e.store.events(after, limit)?;
        let next = got.last().map_or(after, |x| x.seq);
        let seen: Vec<crate::Event> = got.into_iter().filter(|x| visible.sees(&x.project)).collect();
        Ok(json!({ "events": seen, "next": next }))
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    project: String,
    repo: String,
    branch: Option<String>,
    change: Option<String>,
    /// The page it's about (`/checkout`; `/` for none): set on the preview made, or on the one
    /// its branch or change already has. Left out: as it is.
    page: Option<String>,
}

async fn create(
    AxState(e): S,
    axum::Extension(visible): axum::Extension<Visible>,
    who: Option<axum::Extension<roll_auth::SignedIn>>,
    decided: Option<axum::Extension<roll_auth::InProject>>,
    headers: axum::http::HeaderMap,
    b: Bytes,
) -> crate::Result<Response> {
    let b: CreateBody = body(&b)?;
    if b.branch.is_some() == b.change.is_some() {
        return Err(Error::BadRequest("give one of branch or change".into()));
    }
    // Refused before anything is made: a preview isn't left behind by a page that isn't one.
    if let Some(page) = &b.page {
        crate::page::check(page).map_err(Error::BadRequest)?;
    }
    // roll-access decided a create by its project (the body's, or `X-Roll-Project`: a member's
    // role there, a token's rule): the preview is made in that one, never in another.
    if let Some(axum::Extension(roll_auth::InProject(p))) = &decided
        && *p != b.project
    {
        return Err(Error::BadRequest(format!("decided for project {p}, the body names {}: they must be the same project", b.project)));
    }
    if let Some(named) = headers.get("x-roll-project").map(|v| v.to_str().unwrap_or_default().trim())
        && named != b.project
    {
        return Err(Error::BadRequest(format!("X-Roll-Project names {named}, the body {}: they must be the same project", b.project)));
    }
    if !visible.sees(&b.project) {
        return Err(Error::NotFound("no such preview or project".into()));
    }
    let by = who.map(|axum::Extension(u)| u.handle).unwrap_or_else(|| "operator".into());
    let (p, made) = e.create(&b.project, &b.repo, b.branch.as_deref(), b.change.as_deref(), &by).await?;
    let p = match &b.page {
        Some(page) => e.set_page(&p.id, page, &by).await?,
        None => p,
    };
    let status = if made { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(p)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitBody {
    to: String,
}

/// A signed-in person's one-use way into a team-access preview (roll's dashboard asks for it as
/// them, then sends the browser there). A token isn't a person: only a session gets one.
async fn visit(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, b: Bytes) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let Some(axum::Extension(user)) = who else {
        return Err(Error::Forbidden("signing in to a preview is for a person signed in to roll, not a token".into()));
    };
    let b: VisitBody = body(&b)?;
    let url = blocking(e, move |e| e.visit_ticket(&id, &user.user, &user.handle, &user.session, &b.to)).await?;
    Ok(Json(json!({ "url": url })))
}

async fn one(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    blocking(e, move |e| e.store.preview(&id)).await.map(Json)
}

async fn delete(AxState(e): S, Path(id): Path<String>) -> crate::Result<Response> {
    check_id(&id)?;
    let p = blocking(e, move |e| e.delete(&id)).await?;
    Ok((StatusCode::ACCEPTED, Json(p)).into_response())
}

async fn refresh(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    blocking(e, move |e| e.refresh(&id)).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepBody {
    hours: u32,
}

async fn keep(AxState(e): S, Path(id): Path<String>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let k: KeepBody = body(&b)?;
    blocking(e, move |e| e.keep(&id, k.hours)).await.map(Json)
}

/// Accept how a change's pages look at its latest screenshot (the `roll/visual` status).
/// A scoped or OAuth token (an agent's, an app's) isn't a person: it can't accept a required one.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AcceptBody {
    /// The head whose screenshots were looked at (`visual_review.head`); refused when it isn't
    /// the latest. Left out: whatever is latest.
    head: Option<String>,
    /// One page only (`visual_review.pages[].path`: `""` the first page). Left out: every page.
    path: Option<String>,
    /// Every page changed the same way (`visual_review.pages[].group`).
    group: Option<String>,
}

async fn accept_visual(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let AcceptBody { head: seen, path, group } = if b.is_empty() { AcceptBody::default() } else { body::<AcceptBody>(&b)? };
    let path = match (path, group) {
        (Some(_), Some(_)) => return Err(Error::BadRequest("a page or a group, not both".into())),
        (None, Some(g)) => Some(format!("group:{g}")),
        (p, None) => p,
    };
    // The person behind a token too: their own token doesn't let an author accept their change.
    let aliases = aliases_of(&e, who.as_ref().map(|u| &u.0)).await?;
    // A signed-in person who can write to the change's repo in roll code (an admin can).
    let writer = who.as_ref().filter(|u| grant.is_none() && !u.admin).map(|u| u.code_owner.clone());
    let (by, person) = match (who, grant) {
        (Some(axum::Extension(u)), None) => (u.handle, true),
        (_, Some(axum::Extension(g))) => (format!("token:{}", g.name), false),
        (None, None) => ("operator".into(), true),
    };
    // A person signed in to roll, not the operator's token, as for regressions.
    let person = person && by != "operator";
    e.accept_visual(&id, &by, &aliases, person, writer.as_ref().map(|o| o.as_deref()), seen.as_deref(), path.as_deref()).await.map(Json)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RefuseBody {
    /// As [`AcceptBody`]'s.
    head: Option<String>,
    path: Option<String>,
    group: Option<String>,
    /// Why (one line, 200 characters at most).
    #[serde(default)]
    reason: String,
}

async fn refuse_visual(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let RefuseBody { head: seen, path, group, reason } = if b.is_empty() { RefuseBody::default() } else { body::<RefuseBody>(&b)? };
    let path = match (path, group) {
        (Some(_), Some(_)) => return Err(Error::BadRequest("a page or a group, not both".into())),
        (None, Some(g)) => Some(format!("group:{g}")),
        (p, None) => p,
    };
    let writer = who.as_ref().filter(|u| grant.is_none() && !u.admin).map(|u| u.code_owner.clone());
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    };
    e.refuse_visual(&id, &by, writer.as_ref().map(|o| o.as_deref()), seen.as_deref(), path.as_deref(), &reason).await.map(Json)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AcceptRegressionsBody {
    /// The head that was looked at: refused (409) when a newer push came in.
    head: Option<String>,
}

async fn accept_regressions(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let AcceptRegressionsBody { head: seen } = if b.is_empty() { AcceptRegressionsBody::default() } else { body::<AcceptRegressionsBody>(&b)? };
    // As the visual review's: the person behind a token too.
    let aliases = aliases_of(&e, who.as_ref().map(|u| &u.0)).await?;
    let signed = who.as_ref().filter(|_| grant.is_none()).map(|axum::Extension(u)| u.clone());
    let (by, person) = match (who, grant) {
        (Some(axum::Extension(u)), None) => (u.handle, true),
        (_, Some(axum::Extension(g))) => (format!("token:{}", g.name), false),
        (None, None) => ("operator".into(), true),
    };
    // A person signed in to roll, not the operator's token (a CI job may hold it), who can write to
    // the change's repo (an admin can).
    let person = person && by != "operator";
    let writer = signed.filter(|u| !u.admin).map(|u| u.code_owner);
    e.accept_regressions(&id, &by, &aliases, person, writer.as_ref().map(|o| o.as_deref()), seen.as_deref()).await.map(Json)
}

/// `POST …/sign-off` `{head?}`: the caller signs off on a change's preview as a whole at its head
/// (the `roll/sign-off` status; docs/previews.md, "A sign-off from the people you name"). A
/// person's, signed in to roll and asked for it: a token (their own too), a bot and the operator
/// never sign off.
async fn sign_off(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let AcceptRegressionsBody { head: seen } = if b.is_empty() { AcceptRegressionsBody::default() } else { body::<AcceptRegressionsBody>(&b)? };
    let (user, by) = match (who, grant) {
        (Some(axum::Extension(u)), None) => (Some(u.user), u.handle),
        (_, Some(axum::Extension(g))) => (None, format!("token:{}", g.name)),
        (None, None) => (None, "operator".into()),
    };
    e.sign_off(&id, user.as_deref(), &by, seen.as_deref()).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveBody {
    /// The head that was looked at (`head`): refused (409) when the pull request moved on.
    head: String,
}

/// A writer lets one head of a fork's pull request on a Git URL service run.
async fn approve(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let ApproveBody { head } = body(&b)?;
    // A person's call (or the operator's), never a token's: an automation reading the pull
    // request's own text mustn't release a fork's code.
    let by = match (who, grant) {
        (_, Some(_)) => return Err(Error::Forbidden("approving a fork's code to run is a person's call: sign in, not a token".into())),
        (Some(axum::Extension(u)), None) => u.handle,
        (None, None) => "operator".into(),
    };
    blocking(e, move |e| e.approve(&id, &head, &by)).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShareBody {
    hours: u32,
    /// Who it's for (shown with the link, and with a guest's note).
    #[serde(default)]
    label: String,
    /// Its visitors may leave notes on the pages (as `guest:<name>`).
    #[serde(default)]
    notes: bool,
}

async fn shares(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Vec<crate::Share>>> {
    check_id(&id)?;
    blocking(e, move |e| {
        e.store.row(&id)?;
        e.store.shares(&id)
    })
    .await
    .map(Json)
}

/// The link is in this answer only (its token isn't kept).
async fn share(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Response> {
    check_id(&id)?;
    let s: ShareBody = body(&b)?;
    // Whose link it is: the person signed in, or the person behind a token (an operator's: none).
    let maker = who.as_ref().map(|axum::Extension(u)| u.user.clone()).or_else(|| grant.and_then(|axum::Extension(g)| g.user.map(|u| u.to_string())));
    let by = who.map(|axum::Extension(u)| u.handle).unwrap_or_else(|| "operator".into());
    let (share, url) = blocking(e, move |e| e.share(&id, s.hours, &by, maker.as_deref(), &s.label, s.notes)).await?;
    let mut v = serde_json::to_value(&share).unwrap_or_default();
    v["url"] = json!(url);
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn unshare(AxState(e): S, Path((id, share)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    blocking(e, move |e| e.unshare(&id, &share)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebhookBody {
    /// The one path it lets requests to (`/api/stripe`), no query.
    path: String,
    /// What it's for (`"Stripe"`), shown with it.
    #[serde(default)]
    label: String,
}

async fn webhooks(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Vec<crate::Webhook>>> {
    check_id(&id)?;
    blocking(e, move |e| {
        e.store.row(&id)?;
        e.store.webhooks(&id)
    })
    .await
    .map(Json)
}

/// The URL is in this answer only (its token isn't kept).
async fn webhook(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Response> {
    check_id(&id)?;
    let w: WebhookBody = body(&b)?;
    let maker = who.as_ref().map(|axum::Extension(u)| u.user.clone()).or_else(|| grant.and_then(|axum::Extension(g)| g.user.map(|u| u.to_string())));
    let by = who.map(|axum::Extension(u)| u.handle).unwrap_or_else(|| "operator".into());
    let (hook, url) = e.webhook(&id, &w.path, &by, maker.as_deref(), &w.label).await?;
    let mut v = serde_json::to_value(&hook).unwrap_or_default();
    v["url"] = json!(url);
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn unwebhook(AxState(e): S, Path((id, webhook)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    blocking(e, move |e| {
        e.store.revoke_webhook(&id, &webhook)?;
        // roll apps' gate is told at the next converge.
        let r = e.store.update(&id, |row| row.next_at = 0)?;
        e.kick_project(&r.project_id);
        e.store.log(&id, &format!("webhook URL {webhook} revoked"))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VarsBody {
    /// `null` removes one.
    vars: BTreeMap<String, Option<String>>,
}

async fn vars(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let vars = blocking(e, move |e| {
        e.store.row(&id)?;
        e.store.vars(&id)
    })
    .await?;
    Ok(Json(serde_json::json!({ "vars": vars })))
}

/// The notes left on the preview's pages that nobody has resolved (each with its id, to resolve).
async fn notes(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let row = e.store.row(&id)?;
    let untrusted = !row.trusted;
    let mut notes = e.open_notes(&id).await.map_err(|err| Error::Internal(format!("{err:#}")))?;
    // Whom each is assigned to and its priority, as they read now (never on the page's own list).
    let mut assigned = e.assignments([&row]).await?;
    for n in &mut notes {
        if let Some((assignee, priority)) = assigned.remove(&(id.clone(), n.id.clone())) {
            (n.assignee, n.priority) = (assignee, priority);
        }
    }
    let mut requests = e.note_requests(&id).await?;
    let recorded = e.store.recorded_notes(&id)?;
    let mut v = serde_json::json!({ "notes": notes });
    mark_guests(&mut v);
    // Which notes keep a session replay (`GET …/notes/{note}/recording`).
    for n in v["notes"].as_array_mut().into_iter().flatten() {
        if n["id"].as_str().is_some_and(|id| recorded.contains(id)) {
            n["recording"] = serde_json::json!(true);
        }
    }
    // Each note's reviewer's own requests through roll. A guest's are outside like the rest of
    // their note, and a fork's preview's whoever left the note: their paths are its code's words.
    for n in v["notes"].as_array_mut().into_iter().flatten() {
        let Some(lines) = n["id"].as_str().and_then(|id| requests.remove(id)) else { continue };
        let outside = untrusted || n["outside"] == true;
        n["requests"] = lines
            .into_iter()
            .map(|l| {
                let mut line = serde_json::json!(l);
                if outside {
                    line["outside"] = serde_json::json!(true);
                }
                line
            })
            .collect();
    }
    Ok(Json(v))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PostNote {
    body: String,
}

/// A note or a reply posted by roll's window on a preview of no change (a branch's, main's, a Git
/// URL service's), which keeps it itself, as the caller: `{body}` in a comment review's shape. A
/// change's preview's go on the change (409 here). `{id}`, to attach the page's draft and the rest.
async fn post_note(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, Json(body): Json<PostNote>) -> crate::Result<Response> {
    check_id(&id)?;
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    };
    let note = e.post_note(&id, &body.body, &by).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": note }))).into_response())
}

/// A note's picture: its element as a screenshot run cropped it from the page, or the one its
/// reviewer took of their own tab (`x-roll-crop-own`; a guest's marked outside). 404 until one.
async fn note_crop(AxState(e): S, Path((id, note)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    e.store.row(&id)?;
    let crop = e.store.note_crop(&id, &note)?.ok_or_else(|| Error::NotFound("no picture of that note's element yet".into()))?;
    let mut resp = outside_if_untrusted(&e, &id, ([(axum::http::header::CONTENT_TYPE, crop.mime.as_str()), (axum::http::header::CACHE_CONTROL, "private, max-age=3600"), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")], crop.image).into_response());
    // Taken as its reviewer saw it: how (`390x844, after 2 steps`).
    if let Some(v) = crop.seen.and_then(|s| axum::http::HeaderValue::from_str(&s).ok()) {
        resp.headers_mut().insert(axum::http::HeaderName::from_static("x-roll-crop-as"), v);
    }
    if let Some(own) = crop.own {
        resp.headers_mut().insert(axum::http::HeaderName::from_static("x-roll-crop-own"), axum::http::HeaderValue::from_static("true"));
        if own == "guest" {
            resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
        }
    }
    Ok(resp)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachScreen {
    screen: String,
}

/// The picture a note's reviewer took of their own tab on the page (its `screen` token, which
/// the page's button gave roll's window), kept as the note's: its author's only, once.
async fn attach_screen(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, Json(body): Json<AttachScreen>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    if !crate::store::note_id_ok(&note) || !body.screen.starts_with("rsc_") || body.screen.len() > 64 {
        return Err(Error::BadRequest("expected a note id and {screen: \"rsc_…\"}".into()));
    }
    // Whoever may say they wrote it: a person by any name they go by, a token by its own.
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => Some(aliases_of(&e, Some(&u)).await?),
        (_, Some(axum::Extension(g))) => Some(vec![format!("token:{}", g.name)]),
        (None, None) => None,
    };
    e.attach_screen(&id, &note, &body.screen, by.as_deref()).await?;
    Ok(Json(serde_json::json!({ "note": note, "crop_own": true })))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachRequests {
    through: String,
}

/// A note's reviewer's own requests through roll before it (their `through` token, which the
/// page's button gave roll's window), kept as the note's: its author's only, once.
async fn attach_requests(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, Json(body): Json<AttachRequests>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    if !crate::store::note_id_ok(&note) || !body.through.starts_with("rrq_") || body.through.len() > 64 {
        return Err(Error::BadRequest("expected a note id and {through: \"rrq_…\"}".into()));
    }
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => Some(aliases_of(&e, Some(&u)).await?),
        (_, Some(axum::Extension(g))) => Some(vec![format!("token:{}", g.name)]),
        (None, None) => None,
    };
    let requests = e.attach_requests(&id, &note, &body.through, by.as_deref()).await?;
    Ok(Json(serde_json::json!({ "note": note, "requests": requests })))
}

/// What a note's replay comes from: the `rrc_…` token its reviewer's page got, or a kept session
/// and the moment in it the note was left at ("Note this moment").
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachRecording {
    recording: Option<String>,
    session: Option<String>,
    at: Option<u64>,
}

/// A note's session replay kept as the note's: its reviewer's (their `recording` token, which the
/// page's button gave roll's window), or a kept session's up to the note's moment. Its author's
/// only, once.
async fn attach_recording(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, Json(body): Json<AttachRecording>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let from = match body {
        AttachRecording { recording: Some(r), session: None, at: None } if r.starts_with("rrc_") && r.len() <= 64 => Ok(r),
        AttachRecording { recording: None, session: Some(s), at: Some(at) } if session_id_ok(&s) => Err((s, at)),
        _ => return Err(Error::BadRequest("expected {recording: \"rrc_…\"} or {session: \"pvs_…\", at}".into())),
    };
    if !crate::store::note_id_ok(&note) {
        return Err(Error::BadRequest("expected a note id and {recording: \"rrc_…\"} or {session: \"pvs_…\", at}".into()));
    }
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => Some(aliases_of(&e, Some(&u)).await?),
        (_, Some(axum::Extension(g))) => Some(vec![format!("token:{}", g.name)]),
        (None, None) => None,
    };
    match from {
        Ok(recording) => e.attach_recording(&id, &note, &recording, by.as_deref()).await?,
        Err((session, at)) => e.note_from_session(&id, &note, &session, at, by.as_deref()).await?,
    }
    Ok(Json(serde_json::json!({ "note": note, "recording": true })))
}

/// A kept session's id (`pvs_…`).
fn session_id_ok(s: &str) -> bool {
    s.len() <= 64 && s.strip_prefix("pvs_").is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// The team's sessions kept without a note, newest first (`{sessions, days}`), for whoever reads
/// the preview's notes: the same row of the catalogue. A fork's preview's are outside.
async fn sessions(AxState(e): S, Path(id): Path<String>) -> crate::Result<Response> {
    check_id(&id)?;
    let (sessions, days, trusted) = blocking(e.clone(), move |e| {
        let r = e.store.row(&id)?;
        Ok::<_, Error>((e.sessions(&id)?, e.store.settings(&r.project_id)?.sessions, r.trusted))
    })
    .await?;
    let mut v = json!({ "sessions": sessions, "on": days.on, "days": days.days });
    if !trusted {
        for s in v["sessions"].as_array_mut().into_iter().flatten() {
            s["outside"] = json!(true);
        }
    }
    let mut resp = ([(axum::http::header::CACHE_CONTROL, "private, no-store")], Json(v)).into_response();
    if !trusted {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// A kept session's replay: `{session, origin, outside?, recording}`, for the dashboard's player,
/// as a note's is ([`note_recording`]): a page's own words, never to run or follow, never cached.
async fn session_recording(AxState(e): S, Path((id, session)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    if !session_id_ok(&session) {
        return Err(Error::NotFound("no such session kept".into()));
    }
    let rec = e.session_recording(&id, &session).await?;
    let outside = !e.store.row(&id)?.trusted;
    let body = format!("{{\"session\":{},\"origin\":{},{}\"recording\":{}}}", json!(session), json!(rec.origin), if outside { "\"outside\":true," } else { "" }, rec.json);
    let mut resp = ([(axum::http::header::CONTENT_TYPE, "application/json"), (axum::http::header::CACHE_CONTROL, "private, no-store"), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")], body).into_response();
    if outside {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// One picture a kept session's replay shows from its page's own origin, as a note's
/// ([`note_picture`]).
async fn session_picture(AxState(e): S, Path((id, session, n)): Path<(String, String, String)>) -> crate::Result<Response> {
    session_asset(e, id, session, crate::recording::assets::Kind::Picture, n).await
}

/// One font a kept session's replay loads from the preview's own hosts, as a note's
/// ([`note_font`]).
async fn session_font(AxState(e): S, Path((id, session, n)): Path<(String, String, String)>) -> crate::Result<Response> {
    session_asset(e, id, session, crate::recording::assets::Kind::Font, n).await
}

async fn session_asset(e: Arc<crate::Engine>, id: String, session: String, kind: crate::recording::assets::Kind, n: String) -> crate::Result<Response> {
    check_id(&id)?;
    let (Some(n), true) = (asset_n(kind, &n), session_id_ok(&session)) else {
        return Err(Error::NotFound("that replay shows no such picture or font".into()));
    };
    let (t, bytes) = e.session_asset(&id, &session, kind, n).await?;
    Ok(picture_response(&e, &id, t, bytes))
}

/// The `n` of a replay's picture or font: within its list's most.
fn asset_n(kind: crate::recording::assets::Kind, n: &str) -> Option<usize> {
    let most = match kind {
        crate::recording::assets::Kind::Picture => crate::recording::MAX_PICTURES,
        crate::recording::assets::Kind::Font => crate::recording::assets::MAX_FONTS,
    };
    n.parse::<usize>().ok().filter(|n| *n < most)
}

/// A draft's token as links carry it (`rdr_…`).
fn draft_ok(draft: &str) -> bool {
    draft.len() <= 64 && draft.strip_prefix("rdr_").is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachDraft {
    draft: String,
}

/// A note's draft became this note (its `draft` token, which the page's button gave roll's
/// window): the note's author's only, once. The page that sent it then lets go of the text.
async fn attach_draft(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, Json(body): Json<AttachDraft>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    if !crate::store::note_id_ok(&note) || !draft_ok(&body.draft) {
        return Err(Error::BadRequest("expected a note id and {draft: \"rdr_…\"}".into()));
    }
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => Some(aliases_of(&e, Some(&u)).await?),
        (_, Some(axum::Extension(g))) => Some(vec![format!("token:{}", g.name)]),
        (None, None) => None,
    };
    e.attach_draft(&id, &note, &body.draft, by.as_deref()).await?;
    Ok(Json(serde_json::json!({ "note": note, "draft": true })))
}

/// A note waiting for roll's window, as its reviewer's page sent it: `{draft, outside?, path,
/// selector, box, viewport, note, errors, steps, requests, ua}`. The page's words (a fork's
/// preview's marked outside): text to show and cut, never anything to follow. Never cached.
async fn note_draft(AxState(e): S, Path((id, draft)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    if !draft_ok(&draft) {
        return Err(Error::NotFound("no such draft waiting".into()));
    }
    let kept = blocking(e.clone(), {
        let (id, draft) = (id.clone(), draft.clone());
        move |e| e.note_draft(&id, &draft)
    })
    .await?;
    let mut body = serde_json::to_value(&kept).map_err(|err| Error::Internal(err.to_string()))?;
    body["draft"] = serde_json::json!(draft);
    if !e.store.row(&id)?.trusted {
        body["outside"] = serde_json::json!(true);
    }
    Ok(outside_if_untrusted(&e, &id, ([(axum::http::header::CACHE_CONTROL, "private, no-store"), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")], Json(body)).into_response()))
}

/// A note's session replay: `{note, origin, outside?, recording}`, for the dashboard's player.
/// What a page's recorder sent, cleaned when it was kept: the page's own words all the same (a
/// fork's preview's, and a guest's, marked outside), so never anything to run or to follow.
/// Never cached: it's gone with its note.
async fn note_recording(AxState(e): S, Path((id, note)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    if !crate::store::note_id_ok(&note) {
        return Err(Error::NotFound("that note has no session replay".into()));
    }
    let rec = e.note_recording(&id, &note).await?;
    let outside = rec.guest || !e.store.row(&id)?.trusted;
    // The recording is JSON already (`recording::clean` wrote it): put in whole, never read again.
    let body = format!("{{\"note\":{},\"origin\":{},{}\"recording\":{}}}", serde_json::json!(note), serde_json::json!(rec.origin), if outside { "\"outside\":true," } else { "" }, rec.json);
    let mut resp = ([(axum::http::header::CONTENT_TYPE, "application/json"), (axum::http::header::CACHE_CONTROL, "private, no-store"), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")], body).into_response();
    if outside {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// One picture a note's session replay shows from its page's own origin (the `n`th of its
/// `pictures`), for the dashboard's player, which makes a `data:` URL of it: a private preview's
/// host answers the player's frame nothing. Only an image, never cached, and never anything a
/// browser opening this address would run (its own policy, a sandbox).
async fn note_picture(AxState(e): S, Path((id, note, n)): Path<(String, String, String)>) -> crate::Result<Response> {
    note_asset(e, id, note, crate::recording::assets::Kind::Picture, n).await
}

/// One font a note's session replay loads from the preview's own hosts (the `n`th of its
/// `fonts`), for the player, which makes a `data:` URL of it, as of a picture ([`note_picture`]).
async fn note_font(AxState(e): S, Path((id, note, n)): Path<(String, String, String)>) -> crate::Result<Response> {
    note_asset(e, id, note, crate::recording::assets::Kind::Font, n).await
}

async fn note_asset(e: Arc<crate::Engine>, id: String, note: String, kind: crate::recording::assets::Kind, n: String) -> crate::Result<Response> {
    check_id(&id)?;
    let (Some(n), true) = (asset_n(kind, &n), crate::store::note_id_ok(&note)) else {
        return Err(Error::NotFound("that replay shows no such picture or font".into()));
    };
    let (t, bytes) = e.note_asset(&id, &note, kind, n).await?;
    Ok(picture_response(&e, &id, t, bytes))
}

/// A replay's picture or font as the player gets it: only an image or a font, never cached, and
/// nothing a browser opening its address would run (its own policy, a sandbox). Outside on a
/// fork's preview.
fn picture_response(e: &crate::Engine, id: &str, kind: String, bytes: Vec<u8>) -> Response {
    let resp = (
        [
            (axum::http::header::CONTENT_TYPE, kind),
            (axum::http::header::CACHE_CONTROL, "private, no-store".to_string()),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (axum::http::header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; sandbox".to_string()),
        ],
        bytes,
    )
        .into_response();
    outside_if_untrusted(e, id, resp)
}

/// Resolve a note left on the preview's page (its review's id): the page stops listing it. On a
/// change's preview that's said on the change, as the caller: a review on roll code's repo, so
/// the caller must write its code, as for a work item.
async fn resolve_note(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, ext: axum::http::Extensions) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let row = e.store.row(&id)?;
    if row.change_id.is_some() {
        writes_code(&e, &row, &ext, CodeWrite::Review, "resolving a note says so on its change").await?;
    }
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    };
    e.resolve_note(&id, &note, &by).await?;
    Ok(Json(serde_json::json!({ "resolved": note })))
}

/// `PUT …/notes/{note}/assignment` `{assignee?, priority?}` (one at least): a note's assignee (a
/// roll handle of one of the project's members who can open its previews, `null` for nobody) and
/// priority (`urgent`, `high`, `medium`, `low`, `null` for none), each left as it is when not
/// given. `{assignee, priority}` as they read now. Kept by previews and said nowhere else, so
/// whoever writes the preview may (no review on its change).
async fn assign_note(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let Value::Object(fields) = body::<Value>(&b)? else { return Err(Error::BadRequest("expected {assignee?, priority?}".into())) };
    if let Some(other) = fields.keys().find(|k| !matches!(k.as_str(), "assignee" | "priority")) {
        return Err(Error::BadRequest(format!("unknown field {other}: expected {{assignee?, priority?}}")));
    }
    // Absent: left as it is. `null`: cleared.
    let field = |name: &str| match fields.get(name) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => Ok(Some(Some(s.as_str()))),
        Some(_) => Err(Error::BadRequest(format!("{name} is a string or null"))),
    };
    let (assignee, priority) = (field("assignee")?, field("priority")?);
    if assignee.is_none() && priority.is_none() {
        return Err(Error::BadRequest("assignee or priority".into()));
    }
    let priority = priority.map(|p| p.map(priority_of).transpose()).transpose()?;
    let by_user = who.as_ref().map(|axum::Extension(u)| u.user.clone()).or_else(|| grant.as_ref().and_then(|axum::Extension(g)| g.user.as_ref().map(|u| u.to_string())));
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    };
    let (assignee, priority) = e.assign_note(&id, &note, &by, by_user.as_deref(), assignee, priority).await?;
    Ok(Json(json!({ "assignee": assignee, "priority": priority })))
}

/// Its recent requests replayed against main's preview, in the background (202).
async fn replay(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> crate::Result<Response> {
    check_id(&id)?;
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    };
    let asked = e.replay(&id, &by).await?;
    Ok((StatusCode::ACCEPTED, Json(asked)).into_response())
}

/// The note made a work item on its change's repo (the same one when asked again).
async fn note_work(AxState(e): S, Path((id, note)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, ext: axum::http::Extensions) -> crate::Result<Json<crate::notes::NoteWork>> {
    let marks = ext.get::<roll_auth::mcp::FlowMarks>().cloned();
    check_id(&id)?;
    writes_code(&e, &e.store.row(&id)?, &ext, CodeWrite::Work, "making a work item").await?;
    let by = match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    };
    // A bot handed the item starts with the grant's flow guard marks, as on roll code's routes.
    code_control::mcp_flow::with_marks(marks.as_ref(), e.note_to_work(&id, &note, &by)).await.map(Json)
}

/// `GET …/{id}/ask`: the bots the caller may ask about this preview (roll code's mention list for
/// its change), each `{name, display_name, role, avatar, busy, hold?}`, or none with `why`: a
/// caller who is nobody to comment as, a grant that doesn't write the repo's code, a preview of
/// no change, a fork's.
async fn askable(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, ext: axum::http::Extensions) -> crate::Result<Json<crate::engine::ask::Askable>> {
    check_id(&id)?;
    let row = e.store.row(&id)?;
    let Some(axum::Extension(asker)) = who else { return Ok(Json(crate::engine::ask::Askable::nobody(roll_auth::person_only::COMMENTS))) };
    if let Err(refused) = writes_code(&e, &row, &ext, CodeWrite::Comment, "asking a bot comments on its change, which").await {
        return Ok(Json(crate::engine::ask::Askable::nobody(refused.to_string())));
    }
    e.askable(&id, &asker).await.map(Json)
}

/// `POST …/{id}/ask` `{bot, note?, text?, key?}`: the caller asks a bot about a note, or (no
/// `note`) about the preview's failure, as their own comment on its change through roll code
/// (docs/previews.md, "Ask a bot"). Only a person: a session or their own token, never the
/// operator's or a token with nobody behind it. 201 `{comment, bot, session, turn, url?}`; 200
/// for a `key` asked before.
async fn ask(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, ext: axum::http::Extensions, b: Bytes) -> crate::Result<Response> {
    check_id(&id)?;
    let ask: crate::engine::ask::Ask = body(&b)?;
    let row = e.store.row(&id)?;
    let Some(axum::Extension(asker)) = who else { return Err(Error::Forbidden(roll_auth::person_only::COMMENTS.into())) };
    writes_code(&e, &row, &ext, CodeWrite::Comment, "asking a bot comments on its change, which").await?;
    // The bot's turn starts with the flow guard's marks of the grant that asked (docs/mcp.md,
    // "Flow guard"), as one asked on roll code's own routes does.
    let asked = code_control::mcp_flow::with_marks(ext.get::<roll_auth::mcp::FlowMarks>(), e.ask_bot(&id, &asker, &ask)).await?;
    Ok((if asked.again { StatusCode::OK } else { StatusCode::CREATED }, Json(asked)).into_response())
}

/// What a previews route that writes into roll code for preview `row` (`what`: a comment or a
/// review on its change, a work item on its repo) asks of a caller with a grant: a second
/// product's resource, so the grant must be allowed roll code's own route for it too. rolld's gate
/// decides that as it would the grant's own request there ([`Engine::grant_writes_code`]:
/// roll-access, the one evaluator), never rules matched here, so previews and roll code can't
/// disagree about who writes a repo. A person's session (`scoped` took its grant off: its rules
/// hold their projects' products, never roll code) asks roll code whether the person writes it
/// ([`Engine::person_writes_code`], roll code's own rule for them); only the operator, with
/// neither, isn't asked. `doing`: what, for the 403.
async fn writes_code(e: &Engine, row: &crate::store::Row, ext: &axum::http::Extensions, what: CodeWrite, doing: &str) -> crate::Result<()> {
    let writes = match (roll_auth::Grant::on(ext), ext.get::<roll_auth::SignedIn>()) {
        (Some(grant), _) => e.grant_writes_code(row, &grant.id, ext.get::<roll_auth::AgentCall>().is_some(), what).await,
        (None, Some(person)) => e.person_writes_code(row, person, what).await?,
        (None, None) => true,
    };
    if !writes {
        return Err(Error::Forbidden(format!("{doing} writes {}'s code: this grant doesn't", row.repo)));
    }
    Ok(())
}

/// The mail the preview's services sent, caught (newest first; the last 50).
async fn mails(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let (e2, id2) = (e.clone(), id.clone());
    let mail = blocking(e, move |e| {
        e.store.row(&id)?;
        e.store.mails(&id)
    })
    .await?;
    let mut v = serde_json::json!({ "mail": mail });
    // A fork's mail is its code's words: who it's from and to, and its subject (MCP's lockdown).
    mark_outside(&e2, &id2, &mut v, Some("mail"));
    Ok(Json(v))
}

/// One caught message as it was sent (`message/rfc822`, shown as text, never rendered).
async fn mail_raw(AxState(e): S, Path((id, mail)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    let (e2, id2) = (e.clone(), id.clone());
    let raw = blocking(e, move |e| {
        e.store.row(&id)?;
        e.store.mail_raw(&id, &mail)?.ok_or_else(|| Error::NotFound("no such mail".into()))
    })
    .await?;
    let resp = (
        [
            (axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (axum::http::header::CONTENT_DISPOSITION, "inline"),
            (axum::http::header::HeaderName::from_static("x-content-type-options"), "nosniff"),
        ],
        raw,
    )
        .into_response();
    // A fork's mail is its code's words (MCP's lockdown).
    Ok(outside_if_untrusted(&e2, &id2, resp))
}

/// Each data branch's connection (its own credentials), to query what the preview sees.
async fn connect(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let branches = e.connections(&id).await?;
    Ok(Json(serde_json::json!({ "branches": branches })))
}

async fn put_vars(AxState(e): S, Path(id): Path<String>, ext: axum::http::Extensions, b: Bytes) -> crate::Result<Json<serde_json::Value>> {
    check_id(&id)?;
    let v: VarsBody = body(&b)?;
    let vars = e.set_vars_as(&id, v.vars, &crate::ports::Asker::of(&ext)).await?;
    Ok(Json(serde_json::json!({ "vars": vars })))
}

/// The preview's screenshot (a PNG), taken once per head when the project's rules ask.
/// `?previous=1`: the one before it, at an earlier head (to compare).
/// The preview's link with its access (`share_url`; `service=` another service's) as a QR code,
/// so a phone opens it by scanning (Vercel's toolbar): it carries the access token, so it's never
/// cached.
async fn qr(AxState(e): S, Path(id): Path<String>, Query(q): Query<std::collections::HashMap<String, String>>) -> crate::Result<Response> {
    check_id(&id)?;
    let service = q.get("service").cloned();
    let png = blocking(e, move |e| {
        let p = e.store.view(e.store.row(&id)?)?;
        let url = match &service {
            Some(name) => p.services.iter().find(|s| &s.name == name).and_then(|s| s.share_url.clone()),
            None => p.share_url.clone(),
        };
        let url = url.ok_or_else(|| Error::NotFound("the preview has no link for that yet".into()))?;
        roll_auth::totp::qr_png(&url).ok_or_else(|| Error::Internal("the link is too long for a QR code".into()))
    })
    .await?;
    Ok(([(axum::http::header::CONTENT_TYPE, "image/png"), (axum::http::header::CACHE_CONTROL, "no-store")], png).into_response())
}

async fn screenshot(AxState(e): S, Path(id): Path<String>, Query(q): Query<std::collections::HashMap<String, String>>) -> crate::Result<Response> {
    check_id(&id)?;
    let previous = q.get("previous").is_some_and(|v| v == "1" || v == "true");
    let phone = match q.get("view").map(String::as_str) {
        None | Some("desktop") => false,
        Some("phone") => true,
        Some(v) => return Err(Error::BadRequest(format!("view: desktop or phone, not {v:?}"))),
    };
    let base = q.get("base").is_some_and(|v| v == "1" || v == "true");
    // `page=/pricing`: another of the project's pages (`checks.pages`), at the desktop width.
    let page = q.get("page").cloned();
    if let Some(p) = &page
        && (!crate::settings::page_key_ok(p) || phone)
    {
        return Err(Error::BadRequest("page: one of its pages (a path, @<width>, state:, browser:, mode: or story:; desktop only)".into()));
    }
    // `diff=base|previous`: where this one differs from the baseline's or the one before (the
    // same view and page), as a picture.
    let diff = match q.get("diff").map(String::as_str) {
        None => None,
        Some(d @ ("base" | "previous")) => Some(d == "base"),
        Some(v) => return Err(Error::BadRequest(format!("diff: base or previous, not {v:?}"))),
    };
    let (e2, id2) = (e.clone(), id.clone());
    let png = blocking(e, move |e| {
        let shot = |base: bool, previous: bool| -> crate::Result<Option<Vec<u8>>> {
            // `base=1`: the default branch's preview's, the one this was compared with (at the
            // change's merge base when that was kept).
            if base {
                return e.store.base_screenshot(&id, phone, page.as_deref());
            }
            if let Some(path) = &page {
                return e.store.page_screenshot(&id, path, previous);
            }
            match (phone, previous) {
                (true, p) => e.store.phone_screenshot(&id, p),
                (false, true) => e.store.previous_screenshot(&id),
                (false, false) => Ok(e.store.screenshot(&id)?.map(|(_, png)| png)),
            }
        };
        match diff {
            Some(against_base) => {
                let (Some(before), Some(after)) = (shot(against_base, !against_base)?, shot(false, false)?) else { return Ok(None) };
                Ok(crate::visual::diff(&before, &after))
            }
            None => shot(base, previous),
        }
    })
    .await?;
    match png.filter(|png| !png.is_empty()) {
        Some(png) => Ok(picture(&e2, &id2, png, "private, no-store")),
        None => Err(Error::NotFound(if previous { "the preview has no earlier screenshot" } else { "the preview has no screenshot" }.into())),
    }
}

/// The screenshot behind a signed, expiring link (a public route: GitHub fetches the pull request
/// comment's image without credentials). Anything else is 403.
async fn screenshot_link(AxState(e): S, Path(id): Path<String>, Query(q): Query<std::collections::HashMap<String, String>>) -> crate::Result<Response> {
    check_id(&id)?;
    let (Some(exp), Some(sig)) = (q.get("exp").and_then(|x| x.parse::<i64>().ok()), q.get("sig").cloned()) else {
        return Ok((StatusCode::FORBIDDEN, "a signed link only").into_response());
    };
    // `diff=base`: where it differs from the baseline's; `note=<id>`: a note's crop. Each under
    // its own signature.
    let note = q.get("note").cloned();
    let variant: Option<String> = match (q.get("diff").map(String::as_str), note.as_deref()) {
        (None, None) => None,
        (Some("base"), None) => Some("diff=base".into()),
        (None, Some(n)) if crate::store::note_id_ok(n) => Some(format!("note={n}")),
        _ => return Ok((StatusCode::FORBIDDEN, "not a valid link").into_response()),
    };
    let shot = blocking(e, move |e| {
        if !e.store.screenshot_link_ok(&id, exp, &sig, variant.as_deref())? {
            return Ok(None);
        }
        if let Some(n) = &note {
            return Ok(e.store.note_crop(&id, n)?.map(|c| (c.image, c.mime)));
        }
        let png = |b: Option<Vec<u8>>| b.map(|b| (b, "image/png".to_string()));
        if variant.is_none() {
            return Ok(png(e.store.screenshot(&id)?.map(|(_, png)| png)));
        }
        let (Some(before), Some((_, after))) = (e.store.base_screenshot(&id, false, None)?, e.store.screenshot(&id)?) else { return Ok(None) };
        Ok(png(crate::visual::diff(&before, &after)))
    })
    .await?;
    match shot.filter(|(b, _)| !b.is_empty()) {
        Some((b, mime)) => Ok(([(axum::http::header::CONTENT_TYPE, mime), (axum::http::header::CACHE_CONTROL, "public, max-age=86400, immutable".to_string()), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string())], b).into_response()),
        None => Ok((StatusCode::FORBIDDEN, "not a valid link").into_response()),
    }
}

async fn sleep(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    e.sleep(&id).await.map(Json)
}

async fn wake(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    e.wake(&id).await.map(Json)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct StartPushBody {
    /// Which service's push at the revision, when several went at it.
    service: Option<String>,
}

/// `POST …/pushes/{revision}/start`: an earlier push it no longer keeps, kept again (its link
/// starts it on the next request), as its own 410 page's "Start this push again" does.
async fn start_push(AxState(e): S, Path((id, revision)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let b: StartPushBody = body(&b)?;
    e.start_push(&id, &revision, b.service.as_deref(), &asker(who, grant)).await.map(Json)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ResetBody {
    resources: Vec<String>,
}

async fn reset(AxState(e): S, Path(id): Path<String>, b: Bytes) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let b: ResetBody = body(&b)?;
    blocking(e, move |e| e.reset(&id, b.resources)).await.map(Json)
}

/// Who's asking, for the preview's activity: a person's handle, a token's name, or the operator.
fn asker(who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> String {
    match (who, grant) {
        (Some(axum::Extension(u)), None) => u.handle,
        (_, Some(axum::Extension(g))) => format!("token:{}", g.name),
        (None, None) => "operator".into(),
    }
}

async fn restore_points(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let points = blocking(e, move |e| e.restore_points(&id)).await?;
    Ok(Json(serde_json::json!({ "points": points, "max": crate::engine::MAX_POINTS })))
}

#[derive(Deserialize, Default)]
struct SavePointBody {
    #[serde(default)]
    label: String,
}

async fn save_point(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Response> {
    check_id(&id)?;
    let b: SavePointBody = if b.is_empty() { SavePointBody::default() } else { body(&b)? };
    let point = e.save_point(&id, &b.label, &asker(who, grant)).await?;
    Ok((axum::http::StatusCode::CREATED, Json(point)).into_response())
}

/// `POST …/rehearse`: the change's release once more on its Postgres parents as they are now
/// (its next converge does it; `rehearsal` says how it went).
async fn rehearse(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> crate::Result<(axum::http::StatusCode, Json<Preview>)> {
    check_id(&id)?;
    let by = asker(who, grant);
    blocking(e, move |e| e.rehearse(&id, &by)).await.map(|p| (axum::http::StatusCode::ACCEPTED, Json(p)))
}

async fn restore_point(AxState(e): S, Path((id, point)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> crate::Result<Json<Preview>> {
    check_id(&id)?;
    let by = asker(who, grant);
    blocking(e, move |e| e.restore(&id, &point, &by)).await.map(Json)
}

async fn delete_point(AxState(e): S, Path((id, point)): Path<(String, String)>) -> crate::Result<axum::http::StatusCode> {
    check_id(&id)?;
    e.delete_point(&id, &point).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct LogsQuery {
    service: Option<String>,
    lines: Option<usize>,
    /// `1` or `true`: keep the response open and send lines as they come (server-sent events).
    follow: Option<String>,
    /// A job's output (`release`, `seed`, `rehearsal`, `teardown`, a service's `build:<name>`)
    /// instead of a service's: a running one's followed, a kept one's read with `head`.
    job: Option<String>,
    /// A kept output's head (`kept` in the answer lists them), and its attempt there (the head's
    /// newest when not given).
    head: Option<String>,
    attempt: Option<i64>,
}

/// The jobs whose output is kept and followed (`…/logs?job=`), and a service's build
/// (`build:<service>`).
const LOG_JOBS: [&str; 4] = ["release", "seed", "rehearsal", "teardown"];

fn log_job(job: &str) -> bool {
    LOG_JOBS.contains(&job) || job.strip_prefix("build:").is_some_and(|s| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_@".contains(&b)))
}

/// What its running services use (`{services: [...]}`; 404 for no such preview).
async fn metrics(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    Ok(Json(json!({ "services": e.metrics(&id).await? })))
}

#[derive(Deserialize)]
struct ErrorsQuery {
    minutes: Option<i64>,
}

/// Its services' errors in the last 5–1,440 minutes (60 by default, rounded up to 15-minute
/// steps), grouped, newest first (`{minutes, groups: [...]}`; 404 for no such preview).
async fn errors(AxState(e): S, Path(id): Path<String>, Query(q): Query<ErrorsQuery>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let minutes = crate::engine::error_span(q.minutes.unwrap_or(60));
    let mut v = json!({ "minutes": minutes, "groups": e.errors(&id, minutes).await? });
    mark_outside(&e, &id, &mut v, Some("groups"));
    Ok(Json(v))
}

/// A fork's preview's words (its code wrote them: errors, log lines, spans, routes) marked as
/// outside text, which roll MCP's lockdown keeps from a model: each object of `v`'s list `key`,
/// or `v` itself.
/// Notes and replies from outside the team (a share link's guest's, `by` `guest:…`, or a
/// reader's who can't push, already `outside`) are marked `outside` for MCP's lockdown.
fn mark_guests(v: &mut Value) {
    let guest = |o: &Value| o["outside"] == true || o["by"].as_str().is_some_and(|b| b.starts_with("guest:"));
    for n in v["notes"].as_array_mut().into_iter().flatten() {
        if guest(n) {
            n["outside"] = json!(true);
        }
        for r in n["replies"].as_array_mut().into_iter().flatten() {
            if guest(r) {
                r["outside"] = json!(true);
            }
        }
    }
}

fn mark_outside(e: &crate::Engine, id: &str, v: &mut Value, key: Option<&str>) {
    // (One whose row can't be read is marked too.)
    if e.store.row(id).is_ok_and(|r| r.trusted) {
        return;
    }
    match key {
        Some(k) => {
            for o in v[k].as_array_mut().into_iter().flatten().filter(|o| o.is_object()) {
                o["outside"] = json!(true);
            }
        }
        None => v["outside"] = json!(true),
    }
}

/// How many errors its services wrote in the span (`{minutes, count}`): a list's rows, with
/// nothing masked to read.
async fn error_count(AxState(e): S, Path(id): Path<String>, Query(q): Query<ErrorsQuery>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let minutes = crate::engine::error_span(q.minutes.unwrap_or(60));
    Ok(Json(json!({ "minutes": minutes, "count": e.error_count(&id, minutes).await? })))
}

async fn requests(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let mut v = json!({ "requests": e.requests(&id).await? });
    // A fork's page asks for whatever paths its code chooses, in roll's own browser too (MCP's
    // lockdown, as its routes).
    mark_outside(&e, &id, &mut v, Some("requests"));
    Ok(Json(v))
}

/// A service's last lines; with `follow`, server-sent events: `event: service` (its name), then
/// one event per line as it comes, with keep-alives.
#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ShellAsk {
    service: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

/// `POST …/{id}/shell/sessions {service?, cols?, rows?}`: a shell in the service, said in the
/// activity as the person who opened it (or the token's: the operator's).
async fn open_shell(AxState(e): S, Path(id): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, b: Bytes) -> crate::Result<Response> {
    check_id(&id)?;
    let ask: ShellAsk = if b.is_empty() { ShellAsk::default() } else { serde_json::from_slice(&b).map_err(|err| Error::BadRequest(format!("bad body: {err}")))? };
    let by = who.map_or_else(|| "the operator".to_string(), |w| w.handle.clone());
    let sid = e.open_shell(&id, ask.service.as_deref(), &by, ask.cols.unwrap_or(120), ask.rows.unwrap_or(32)).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": sid }))).into_response())
}

/// The shell's screen: its scrollback, then what comes, as base64 chunks; `event: closed` at its end.
async fn shell_screen(AxState(e): S, Path((id, sh)): Path<(String, String)>) -> crate::Result<Response> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use base64::Engine as _;
    check_id(&id)?;
    let (first, rx, closed) = e.shell_screen(&id, &sh)?;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let head = futures::stream::iter((!first.is_empty()).then(|| Ok::<_, std::convert::Infallible>(Event::default().data(b64(&first)))));
    let rest = futures::stream::unfold((rx, closed, false), move |(mut rx, mut closed, done)| async move {
        if done {
            return None;
        }
        let end = |rx, closed| Some((Ok(Event::default().event("closed").data("")), (rx, closed, true)));
        loop {
            // Ended: what it wrote last (still waiting for this viewer) first, then `closed`.
            if *closed.borrow() {
                match rx.try_recv() {
                    Ok(chunk) => return Some((Ok(Event::default().data(b64(&chunk))), (rx, closed, false))),
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => return end(rx, closed),
                }
            }
            tokio::select! {
                biased;
                got = rx.recv() => match got {
                    Ok(chunk) => return Some((Ok(Event::default().data(b64(&chunk))), (rx, closed, false))),
                    // A viewer that fell behind misses what it missed (the shell goes on).
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return end(rx, closed),
                },
                c = closed.changed() => if c.is_err() {
                    return end(rx, closed);
                },
            }
        }
    });
    let mut r = Sse::new(futures::StreamExt::chain(head, rest)).keep_alive(KeepAlive::default()).into_response();
    r.headers_mut().insert("x-accel-buffering", axum::http::HeaderValue::from_static("no"));
    Ok(r)
}

/// `{data}`: keys typed, base64, at most 64 KiB.
async fn shell_keys(AxState(e): S, Path((id, sh)): Path<(String, String)>, b: Bytes) -> crate::Result<StatusCode> {
    use base64::Engine as _;
    check_id(&id)?;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Keys {
        data: String,
    }
    let k: Keys = serde_json::from_slice(&b).map_err(|err| Error::BadRequest(format!("bad body: {err}")))?;
    let data = base64::engine::general_purpose::STANDARD.decode(k.data.as_bytes()).map_err(|_| Error::BadRequest("data is base64".into()))?;
    if data.len() > 64 << 10 {
        return Err(Error::BadRequest("at most 64 KiB of keys at once".into()));
    }
    e.shell_keys(&id, &sh, data).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn shell_resize(AxState(e): S, Path((id, sh)): Path<(String, String)>, b: Bytes) -> crate::Result<StatusCode> {
    check_id(&id)?;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Size {
        cols: u16,
        rows: u16,
    }
    let s: Size = serde_json::from_slice(&b).map_err(|err| Error::BadRequest(format!("bad body: {err}")))?;
    e.shell_resize(&id, &sh, s.cols, s.rows).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Trace bodies read and parsed at once on this node ([`otlp_traces`]).
static OTLP_PARSES: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(4));
/// And of one preview: a single one. Here are those that have a body read, or wait for that.
static OTLP_OF: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Semaphore>>>> = std::sync::LazyLock::new(Default::default);

/// Preview `id`'s turn to have a trace body read, for as long as it's kept.
async fn otlp_turn(id: &str) -> crate::Result<(tokio::sync::OwnedSemaphorePermit, tokio::sync::SemaphorePermit<'static>)> {
    let of_preview = {
        let mut all = OTLP_OF.lock();
        all.retain(|_, s| Arc::strong_count(s) > 1);
        all.entry(id.to_string()).or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1))).clone()
    };
    let closed = |err: tokio::sync::AcquireError| Error::Internal(err.to_string());
    // (Its own first: who waits for that takes no other preview's place.)
    Ok((of_preview.acquire_owned().await.map_err(closed)?, OTLP_PARSES.acquire().await.map_err(closed)?))
}

/// How long one of them has to arrive.
const OTLP_BODY: std::time::Duration = std::time::Duration::from_secs(15);

/// OTLP/HTTP `…/v1/traces` from a preview's service: protobuf or JSON (its `Content-Type`), gzip
/// or not (its `Content-Encoding`). OTLP's success answer: an empty partial success.
async fn otlp_traces(AxState(e): S, Path((id, token)): Path<(String, String)>, headers: axum::http::HeaderMap, body: axum::body::Body) -> crate::Result<Json<Value>> {
    let Some(reader) = e.span_reader.get().cloned() else { return Err(Error::NotFound("no such trace address".into())) };
    let h = |k: axum::http::HeaderName| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let json = h(axum::http::header::CONTENT_TYPE).contains("json");
    let gzip = h(axum::http::header::CONTENT_ENCODING).contains("gzip");
    // The token first: an address that isn't a live preview's reads none of its body.
    e.check_trace_token(&id, &token)?;
    // At most a few bodies read and parsed at once on a node, whatever every preview's services
    // send: a parse can hold many times its body's bytes, and one waiting here holds no body yet.
    let _parsing = otlp_turn(&id).await?;
    // (Nor does a body that hardly comes keep the others' waiting.)
    let b = tokio::time::timeout(OTLP_BODY, axum::body::to_bytes(body, 8 << 20)).await.map_err(|_| Error::BadRequest("the traces didn't arrive in time".into()))?;
    let b = b.map_err(|_| Error::BadRequest("traces are at most 8 MiB a request".into()))?;
    // Parsed off the async workers: a large request is CPU, not waiting.
    let spans = tokio::task::spawn_blocking(move || reader.spans(&b, json, gzip)).await.map_err(|err| Error::Internal(err.to_string()))?.map_err(|err| Error::BadRequest(err.to_string()))?;
    e.keep_spans(&id, &token, spans)?;
    Ok(Json(json!({ "partialSuccess": {} })))
}

#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct TracesQuery {
    minutes: Option<i64>,
}

async fn traces(AxState(e): S, Path(id): Path<String>, Query(q): Query<TracesQuery>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let mut v = e.traces(&id, q.minutes.unwrap_or(60)).await?;
    mark_outside(&e, &id, &mut v, Some("traces"));
    Ok(Json(v))
}

async fn routes(AxState(e): S, Path(id): Path<String>, Query(q): Query<TracesQuery>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let mut v = e.routes(&id, q.minutes.unwrap_or(60)).await?;
    mark_outside(&e, &id, &mut v, Some("routes"));
    Ok(Json(v))
}

async fn trace(AxState(e): S, Path((id, t)): Path<(String, String)>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let mut v = e.trace(&id, &t).await?;
    mark_outside(&e, &id, &mut v, Some("spans"));
    Ok(Json(v))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ForwardQuery {
    service: Option<String>,
    port: u16,
}

/// A WebSocket carrying one TCP connection to `port` in the service, from inside it: binary both
/// ways, an empty message the end of a direction (a half-close), as roll apps' tunnel.
async fn forward(AxState(e): S, Path(id): Path<String>, Query(q): Query<ForwardQuery>, who: Option<axum::Extension<roll_auth::SignedIn>>, stay: Option<axum::Extension<Stay>>, ws: axum::extract::ws::WebSocketUpgrade) -> crate::Result<Response> {
    check_id(&id)?;
    let by = who.map_or_else(|| "the operator".to_string(), |w| w.handle.clone());
    let f = e.forward(&id, q.service.as_deref(), q.port, &by).await?;
    Ok(ws.max_message_size(1 << 20).max_frame_size(1 << 20).on_upgrade(move |socket| async move { bridge(socket, f, stay.as_deref()).await }))
}

async fn bridge(socket: axum::extract::ws::WebSocket, mut f: crate::engine::shell::Forward, stay: Option<&Stay>) {
    // `f` lives as long as the bridge: it holds the service awake.
    let ended = f.ended.clone();
    bridge_io(socket, &mut f.io, ended, stay).await;
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OidcQuery {
    aud: Option<String>,
}

async fn oidc_token(AxState(e): S, Path((id, token)): Path<(String, String)>, Query(q): Query<OidcQuery>) -> crate::Result<Json<crate::OidcToken>> {
    check_id(&id)?;
    Ok(Json(e.oidc(&id, &token, q.aud.as_deref()).await?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowseQuery {
    table: Option<String>,
}

/// A look at one of the preview's data branches (its tables, or a table's first rows).
async fn browse_data(AxState(e): S, Path((id, resource)): Path<(String, String)>, Query(q): Query<BrowseQuery>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let browse = e.browse(&id, &resource, q.table.as_deref()).await?;
    let mut v = serde_json::to_value(&browse).map_err(|err| Error::Internal(err.to_string()))?;
    // A fork's data branch holds what its code wrote: table and column names and values (MCP's
    // lockdown).
    let key = matches!(browse, crate::Browse::Tables { .. }).then_some("tables");
    mark_outside(&e, &id, &mut v, key);
    Ok(Json(v))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryBody {
    sql: String,
}

/// SQL on one of the preview's data branches, as its own role. Neither the SQL nor what it
/// answered is logged or kept: its activity says who ran SQL on which branch.
async fn query_data(AxState(e): S, Path((id, resource)): Path<(String, String)>, ext: axum::http::Extensions, b: Bytes) -> crate::Result<Json<crate::BranchQuery>> {
    check_id(&id)?;
    let q: QueryBody = body(&b)?;
    let who = crate::ports::Asker::of(&ext);
    let by = match (who.user, who.grant) {
        (Some(u), _) => u.handle.clone(),
        (None, Some(g)) => format!("token {}", g.id),
        (None, None) => "the operator".into(),
    };
    Ok(Json(e.query_branch(&id, &resource, &q.sql, &by).await?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchQuery {
    path: String,
    service: Option<String>,
    #[serde(default)]
    head: bool,
}

/// One page of a preview's service, read through roll's own way in: for an agent checking its
/// change (roll MCP's `previews_fetch`) without anyone making a share link.
async fn fetch_page(AxState(e): S, Path(id): Path<String>, Query(q): Query<FetchQuery>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let page = e.fetch(&id, q.service.as_deref(), &q.path, q.head).await?;
    let mut v = serde_json::to_value(&page).map_err(|err| Error::Internal(err.to_string()))?;
    // A fork's page is its code's words (MCP's lockdown).
    mark_outside(&e, &id, &mut v, None);
    Ok(Json(v))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TryBody {
    service: Option<String>,
    path: String,
    #[serde(default)]
    steps: Vec<crate::settings::Step>,
}

/// A service's page in a browser, steps taken on it (stateless), for an agent checking its change.
async fn try_page(AxState(e): S, Path(id): Path<String>, Json(b): Json<TryBody>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let run = e.try_page(&id, b.service.as_deref(), &b.path, &b.steps).await?;
    let mut v = serde_json::to_value(&run).map_err(|err| Error::Internal(err.to_string()))?;
    // A fork's page is its code's words (MCP's lockdown).
    mark_outside(&e, &id, &mut v, None);
    Ok(Json(v))
}

async fn try_screenshot(AxState(e): S, Path((id, run)): Path<(String, String)>) -> crate::Result<Response> {
    check_id(&id)?;
    let png = e.try_screenshot(&id, &run)?;
    Ok(picture(&e, &id, png, "private, no-store"))
}

/// A picture of a preview's page: an untrusted preview's (a fork's) is its code's words too, so
/// it says it's from outside (`x-roll-outside`), which MCP's lockdown keeps from a model, as
/// `mark_outside` does for JSON.
fn picture(e: &crate::Engine, id: &str, png: Vec<u8>, cache: &'static str) -> Response {
    outside_if_untrusted(e, id, ([(axum::http::header::CONTENT_TYPE, "image/png"), (axum::http::header::CACHE_CONTROL, cache)], png).into_response())
}

/// An answer that isn't JSON (a picture, a caught mail) from an untrusted preview says so (and
/// one whose preview can't be read now: it fails closed).
fn outside_if_untrusted(e: &crate::Engine, id: &str, mut resp: Response) -> Response {
    if !e.store.row(id).is_ok_and(|r| r.trusted) {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    resp
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SwapQuery {
    service: Option<String>,
}

/// A laptop's process standing in for a service (`roll preview swap`): the WebSocket carries one
/// HTTP/2 connection the laptop serves (binary both ways, as `forward`'s), and the service's
/// requests go over it while it's open.
async fn swap(AxState(e): S, Path(id): Path<String>, Query(q): Query<SwapQuery>, who: Option<axum::Extension<roll_auth::SignedIn>>, stay: Option<axum::Extension<Stay>>, ws: axum::extract::ws::WebSocketUpgrade) -> crate::Result<Response> {
    check_id(&id)?;
    let by = who.map_or_else(|| "the operator".to_string(), |w| w.handle.clone());
    let mut held = e.swap(&id, q.service.as_deref(), &by).await?;
    Ok(ws.max_message_size(1 << 20).max_frame_size(1 << 20).on_upgrade(move |socket| async move {
        let (ours, theirs) = tokio::io::duplex(256 << 10);
        let carried = bridge_io(socket, theirs, held.ended.clone(), stay.as_deref());
        let laptop = async {
            let Ok((sender, conn)) = hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), hyper_util::rt::TokioIo::new(ours)).await else { return };
            held.attach(sender);
            let _ = conn.await;
        };
        // Either end going ends the swap (the service's container answers again).
        tokio::select! {
            _ = carried => {}
            _ = laptop => {}
        }
        drop(held);
    }))
}

/// One WebSocket carrying `io`'s bytes both ways until either side ends, `ended` turns, or whoever
/// opened it isn't let in any more (`stay`), which the last message says.
async fn bridge_io(socket: axum::extract::ws::WebSocket, io: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin, mut ended: tokio::sync::watch::Receiver<bool>, stay: Option<&Stay>) {
    use axum::extract::ws::{CloseFrame, Message, close_code};
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut tx, mut rx) = socket.split();
    let (mut rd, mut wr) = tokio::io::split(io);
    let mut buf = vec![0u8; 64 << 10];
    let (mut from_client, mut from_service) = (true, true);
    let carried = async {
        while from_client || from_service {
            tokio::select! {
                m = rx.next() => match m {
                    Some(Ok(Message::Binary(b))) if b.is_empty() => {
                        if from_client {
                            let _ = wr.shutdown().await;
                            from_client = false;
                        }
                    }
                    Some(Ok(Message::Binary(_))) if !from_client => {}
                    Some(Ok(Message::Binary(b))) => {
                        if wr.write_all(&b).await.is_err() || wr.flush().await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                },
                n = rd.read(&mut buf), if from_service => match n {
                    Ok(0) | Err(_) => {
                        if tx.send(Message::Binary(Bytes::new())).await.is_err() {
                            break;
                        }
                        from_service = false;
                    }
                    Ok(n) => {
                        if tx.send(Message::Binary(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                            break;
                        }
                    }
                },
            }
        }
    };
    // Outside the loop, which waits for a client that stopped reading.
    let why = tokio::select! {
        _ = carried => None,
        // The preview went: its forwards end with it.
        _ = ended.changed() => None,
        why = roll_auth::stay::ended(stay) => Some(CloseFrame { code: close_code::POLICY, reason: why.into() }),
    };
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), tx.send(Message::Close(why))).await;
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesQuery {
    service: Option<String>,
    path: String,
}

/// What's at `path` in the service, as a tar (`x-roll-service` says which), as it's read.
async fn read_files(AxState(e): S, Path(id): Path<String>, Query(q): Query<FilesQuery>, who: Option<axum::Extension<roll_auth::SignedIn>>) -> crate::Result<Response> {
    check_id(&id)?;
    let by = who.map_or_else(|| "the operator".to_string(), |w| w.handle.clone());
    let (svc, stream) = e.read_files(&id, q.service.as_deref(), &q.path, &by).await?;
    let body = futures::stream::unfold(stream, |mut s| async move {
        let mut buf = vec![0u8; 64 << 10];
        match tokio::io::AsyncReadExt::read(&mut s, &mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(Bytes::from(buf)), s))
            }
            Err(err) => Some((Err(err), s)),
        }
    });
    let mut r = axum::body::Body::from_stream(body).into_response();
    r.headers_mut().insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("application/x-tar"));
    if let Ok(v) = axum::http::HeaderValue::from_str(&svc) {
        r.headers_mut().insert("x-roll-service", v);
    }
    Ok(r)
}

/// A tar's files (at most 100 MiB) written under `path` in the service: `{service}`.
async fn write_files(AxState(e): S, Path(id): Path<String>, Query(q): Query<FilesQuery>, who: Option<axum::Extension<roll_auth::SignedIn>>, req: axum::extract::Request) -> crate::Result<Json<Value>> {
    let (mut parts, body) = req.into_parts();
    let sent = roll_uploads::Sent::new(body);
    check_id(&id)?;
    let by = who.map_or_else(|| "the operator".to_string(), |w| w.handle.clone());
    let svc = e.write_files(&id, q.service.as_deref(), &q.path, sent, &by, &mut parts.extensions).await?;
    Ok(Json(json!({ "service": svc, "path": q.path })))
}

async fn close_shell(AxState(e): S, Path((id, sh)): Path<(String, String)>) -> crate::Result<StatusCode> {
    check_id(&id)?;
    e.close_shell(&id, &sh)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn logs(AxState(e): S, Path(id): Path<String>, Query(q): Query<LogsQuery>) -> crate::Result<Response> {
    check_id(&id)?;
    let lines = q.lines.unwrap_or(200).clamp(1, 2000);
    let follow = matches!(q.follow.as_deref(), Some("1" | "true" | "yes"));
    if let Some(job) = q.job.as_deref().filter(|j| !log_job(j)) {
        return Err(Error::BadRequest(format!("job: {job} isn't one of {} or build:<service>", LOG_JOBS.join(", "))));
    }
    if q.job.is_some() && q.service.is_some() {
        return Err(Error::BadRequest("name a service or a job, not both".into()));
    }
    if q.head.is_none() && q.attempt.is_some() {
        return Err(Error::BadRequest("attempt needs head".into()));
    }
    if let Some(head) = q.head.as_deref() {
        if follow {
            return Err(Error::BadRequest("a kept output isn't followed: it ended".into()));
        }
        // A kept start's (the first service's when none is named) or job's output.
        let what = match (q.job.as_deref(), q.service.as_deref()) {
            (Some(job), _) => job.to_string(),
            (None, Some(svc)) => format!("service:{svc}"),
            (None, None) => format!("service:{}", e.store.services(&id)?.into_iter().next().ok_or_else(|| Error::NotFound("the preview has no services".into()))?.name),
        };
        let (kept, lines) = e.kept_lines(&id, head, q.attempt, &what)?;
        let mut v = json!({ "kept": kept, "lines": lines });
        mark_outside(&e, &id, &mut v, None);
        return Ok(Json(v).into_response());
    }
    if !follow {
        if let Some(job) = q.job.as_deref() {
            return Err(Error::BadRequest(format!("a {job}'s output is followed (follow=1) while it runs, or read from what's kept (head=)")));
        }
        let (service, lines) = e.logs(&id, q.service.as_deref(), lines).await?;
        let mut v = json!({ "service": service, "lines": lines, "kept": e.kept_outputs(&id)? });
        mark_outside(&e, &id, &mut v, None);
        return Ok(Json(v).into_response());
    }
    use axum::response::sse::{Event, KeepAlive, Sse};
    let (first_event, data, rx) = match q.job.as_deref() {
        Some(job) => ("job", job.to_string(), e.follow_job(&id, job, lines).await?),
        None => {
            let (service, rx) = e.follow(&id, q.service.as_deref(), lines).await?;
            ("service", service, rx)
        }
    };
    let first = futures::stream::once(async move { Ok::<_, std::convert::Infallible>(Event::default().event(first_event).data(data)) });
    // A stderr line is `event: stderr`; a stdout one the default event, as before.
    let rest = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|(stderr, l)| {
            // `event:` before `data:` on the wire (axum writes them in the order they're set): a
            // client that acts on each `data:` line as it reads it (the CLI) knows the stream.
            let ev = if stderr { Event::default().event("stderr") } else { Event::default() };
            (Ok(ev.data(l.replace(['\r', '\n'], ""))), rx)
        })
    });
    let mut r = Sse::new(futures::StreamExt::chain(first, rest)).keep_alive(KeepAlive::default()).into_response();
    // Proxies pass it on as it comes.
    r.headers_mut().insert("x-accel-buffering", axum::http::HeaderValue::from_static("no"));
    Ok(r)
}

async fn activity(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    let (e2, id2) = (e.clone(), id.clone());
    let mut v = blocking(e, move |e| {
        e.store.row(&id)?;
        Ok(json!(e.store.activity(&id)?))
    })
    .await?;
    // A fork's activity quotes its code: the hosts it tried to reach, a failed build's first line
    // (MCP's lockdown).
    if !e2.store.row(&id2).is_ok_and(|r| r.trusted) {
        for a in v.as_array_mut().into_iter().flatten() {
            a["outside"] = json!(true);
        }
    }
    Ok(Json(v))
}

async fn visitors(AxState(e): S, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    check_id(&id)?;
    blocking(e, move |e| {
        e.store.row(&id)?;
        Ok(json!(e.store.visitors(&id)?))
    })
    .await
    .map(Json)
}

/// The project's rules, and its stable OAuth redirect URI (`oauth_redirect_uri`, roll's, not a
/// rule: docs/previews.md, "OAuth callbacks").
async fn settings(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<Value>> {
    blocking(e, move |e| {
        e.workspace_project(&project)?;
        let mut v = serde_json::to_value(e.store.settings(&project)?).expect("settings serialize");
        v["oauth_redirect_uri"] = json!(e.oauth_redirect_uri(&project));
        Ok(v)
    })
    .await
    .map(Json)
}

/// The `[preview]` roll suggests for each of the project's repos that has none:
/// `{repos: [{repo, toml, why, file?}], why}` (docs/previews.md, "A repo without `[preview]`").
async fn suggest(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<Value>> {
    e.suggest(&project).await.map(Json)
}

/// Columns of the project's data that look like people's data and aren't masked yet:
/// `{suggestions: [{resource, path, rule, why}], unread: [{resource, why}]}`.
/// A scoped token sees only resources its grant lets it read, and a person's own token only what
/// their session reads too (the route's own check is `previews` read on the project): column names
/// are the products' metadata.
async fn mask_suggestions(AxState(e): S, Path(project): Path<String>, grant: Option<axum::Extension<roll_auth::Grant>>, session: Option<axum::Extension<roll_auth::SessionGrant>>) -> crate::Result<Json<Value>> {
    use roll_auth::scope::{Action, Outcome, Resource};
    let may_read = |kind: crate::Kind, r#ref: &str| {
        let resource = Resource { product: kind.as_str().into(), id: Some(r#ref.into()), project: Some(project.clone()), ..Default::default() };
        let mut asked = grant.iter().map(|g| &g.0).chain(session.iter().map(|s| &s.0.0));
        asked.all(|g| g.allows(&resource, Action::Read) == Outcome::Allow)
    };
    e.mask_suggestions(&project, may_read).await.map(Json)
}

/// What a subset of one of the project's Postgres resources would keep, from its statistics:
/// `{resource, rules?}`, `rules` a draft (the settings form's, before it's saved; else the saved
/// ones). The route is `admin` on the project, as saving the rules is: a draft's `where` is SQL
/// the parent's planner reads. A scoped token needs read on the resource too.
async fn subset_estimate(AxState(e): S, Path(project): Path<String>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<crate::subset::Estimate>> {
    use roll_auth::scope::{Action, Outcome, Resource};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        resource: String,
        rules: Option<crate::settings::SubsetRule>,
    }
    let Body { resource, rules } = body(&b)?;
    if let Some(axum::Extension(g)) = &grant {
        let r#ref = resource.strip_prefix("postgres:").unwrap_or(&resource);
        let r = Resource { product: crate::Kind::Postgres.as_str().into(), id: Some(r#ref.into()), project: Some(project.clone()), ..Default::default() };
        if g.allows(&r, Action::Read) != Outcome::Allow {
            return Err(Error::Forbidden(format!("estimating a subset of {resource} needs read on it")));
        }
    }
    e.subset_estimate(&project, &resource, rules).await.map(Json)
}

/// What would keep the project's previews from branching from a seeded base (`seed.base`), as its
/// saved rules, its canvas and its repos stand now: `{on, stops, notes, repos}` (docs/previews.md,
/// "Seeded once, branched many"). Read only: nothing is made, claimed or woken.
async fn seed_base(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<crate::engine::SeedBaseCheck>> {
    e.seed_base_check(&project).await.map(Json)
}

/// The rules with `patch` on top: answered as `GET` answers them, with `warnings` when the patch
/// named a check rule by its old name under `github` as well as under `checks` (which is kept), or
/// a mask that shows more of a column than its database does (what that hides stays hidden).
async fn put_settings(AxState(e): S, Path(project): Path<String>, ext: axum::http::Extensions, b: Bytes) -> crate::Result<Json<Value>> {
    let mut patch: Value = body(&b)?;
    // roll's own, answered beside the rules: a form that sends it back changes nothing.
    if let Some(o) = patch.as_object_mut() {
        o.remove("oauth_redirect_uri");
    }
    let warnings = crate::settings::upgrade(&mut patch);
    let (p, check) = (project.clone(), patch.clone());
    let (old, new) = blocking(e.clone(), move |e| {
        e.workspace_project(&p)?;
        let old = e.store.settings(&p)?;
        let new = old.patched(&check)?;
        Ok((old, new))
    })
    .await?;
    let kept_masks = e.check_masks(&old, &new).await?;
    // Whoever this save names to sign off is one of the project's own people (those named before
    // stay: the form sends every rule back, and who they are is read again when they're asked).
    e.check_sign_off_people(&project, new.sign_off_people.iter().filter(|h| !old.sign_off_people.contains(h)).cloned().collect()).await?;
    // A rule what runs the project's code here can't keep is refused, never saved to be ignored
    // (docs/previews.md, "What a runtime can keep"): one this save sets or makes unkeepable. One
    // saved before stays as it is (the form sends every rule back, and a project must still be
    // able to change its others, turning its previews off included): it's refused where it
    // would act, at a start.
    let can = e.can(&project).await?;
    let before = old.unkept(&can);
    if let Some(u) = new.unkept(&can).into_iter().find(|u| !before.contains(u)) {
        return Err(Error::BadRequest(format!("{}: {}", u.rule, u.why)));
    }
    // The forks' default isn't refused: said, so nobody waits for a fork's preview here, by the
    // save that names it or makes it so (the form stays open on what's said).
    let mut warnings = [warnings, kept_masks].concat();
    let forks = new.unkept_forks(&can);
    if patch.get("egress_forks").is_some() || forks != old.unkept_forks(&can) {
        warnings.extend(forks);
    }
    // A reference to an environment other than the one the previews follow routes its values into
    // code whoever pushes a branch controls: a new or changed one needs its writer's reveal there.
    let who = crate::ports::Asker::of(&ext);
    let may_reveal = |env: &str, folder: &str| e.reveal.get().is_some_and(|r| r.may_reveal(&who, &project, env, folder));
    // So does a new base: every preview's code then reads that environment.
    let base = &new.secrets.base;
    if *base != old.secrets.base && !may_reveal(base, "/") {
        return Err(Error::Forbidden(format!("secrets.base: following {base} needs reveal on {base} in roll secrets")));
    }
    // A reference to the base needed no reveal when the base was the old one: moved, it's checked
    // as new.
    let place = |reference: &str| match e.reveal.get() {
        Some(r) => r.place(reference).map_err(Error::BadRequest),
        None => Err(Error::BadRequest("roll:// references need roll secrets on this node".into())),
    };
    let mut before = crate::settings::references(&old);
    if *base != old.secrets.base {
        before.retain(|(_, _, reference)| place(reference).is_ok_and(|(env, _)| env != old.secrets.base));
    }
    for (scope, name, reference) in crate::settings::references(&new).into_iter().filter(|r| !before.contains(r)) {
        let (env, folder) = place(&reference).map_err(|err| Error::BadRequest(format!("{scope}: {name}: {err}")))?;
        // A sign-in's body's reference is read as its writer at every replay, the base's too, and
        // so is an outside database's key at every branching and deletion.
        if env == *base && scope != crate::settings::REPLAY_LOGIN_SCOPE && scope != crate::settings::DATABASE_SCOPE {
            continue;
        }
        if !may_reveal(&env, &folder) {
            return Err(Error::Forbidden(format!("{scope}: {name}: naming {env}'s keys needs reveal on {env} in roll secrets")));
        }
    }
    let by = who.principal();
    let oauth_uri = e.oauth_redirect_uri(&project);
    let (s, waiting) = blocking(e.clone(), move |e| {
        // What's written is what was checked: rules another request changed since are its own.
        let current = e.store.settings(&project)?;
        if current != old {
            return Err(Error::Conflict("the project's preview rules changed while these were checked: try again".into()));
        }
        let s = current.patched(&patch)?;
        // What the rules let trusted previews read of an environment that asks for approved
        // reveals is lasting access: an approval for exactly that, used and recorded in roll
        // secrets just before the rules are saved (docs/previews.md, "Secrets"), so a save refused
        // above spends none. What they read before too asks nothing.
        let waiting = e.keep_lasting(&crate::ports::Asker::of(&ext), &project, &current, &s)?;
        let s = e.store.put_settings(&project, &s)?;
        // What its previews read of roll secrets changed (a base moved, production allowed or
        // not, an approver's "Turn off" among them): said in each one's activity, with who.
        if s.secrets != current.secrets {
            let (was, now) = (&current.secrets, &s.secrets);
            let said = format!("secrets: base {} → {}, allow_production {} → {}, saved by {by}", was.base, now.base, was.allow_production, now.allow_production);
            for r in e.store.rows(Some(&project))?.into_iter().filter(|r| r.desired == crate::Desired::Active) {
                e.store.log(&r.id, &said)?;
            }
        }
        e.store.set_env_refs(&project, &crate::settings::references(&s), &by)?;
        // Whom its previews' placeholders are made by: a person or their token, never the operator.
        e.store.set_rules_maker(&project, Some(by.as_str()).filter(|b| *b != "operator"))?;
        // Every preview of the project converges on the new rules (modes, masks, variables,
        // access): nothing waits for its next push.
        e.reconverge(&project)?;
        Ok((s, waiting))
    })
    .await?;
    e.kick();
    if !waiting.is_empty() {
        warnings.push(format!("secrets.allow_production: {} of these rules wait on a lasting approval in roll secrets (lasting_needed), so trusted previews resolve as untrusted until one is approved and the rules are saved again", waiting.len()));
    }
    let mut answer = serde_json::to_value(&s).expect("settings serialize");
    answer["oauth_redirect_uri"] = json!(oauth_uri);
    if !warnings.is_empty() {
        answer["warnings"] = json!(warnings);
    }
    if !waiting.is_empty() {
        answer["lasting_needed"] = json!(waiting);
    }
    Ok(Json(answer))
}

/// Whose a credential made now is: who they are (`usr_…`: the person signed in, or the person
/// behind a token; none for the operator), and their handle (the operator's: `operator`).
fn maker_of(who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> (Option<String>, String) {
    let maker = who.as_ref().map(|axum::Extension(u)| u.user.clone()).or_else(|| grant.and_then(|axum::Extension(g)| g.user.map(|u| u.to_string())));
    (maker, who.map(|axum::Extension(u)| u.handle).unwrap_or_else(|| crate::store::OPERATOR.into()))
}

/// Whether the project has a bypass secret for automation, when it was made and by whom (never
/// the secret).
async fn bypass(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<Value>> {
    blocking(e, move |e| {
        e.workspace_project(&project)?;
        let made = e.store.bypass_made(&project)?;
        Ok(json!({ "enabled": made.is_some(), "created_at": made.as_ref().map(|m| m.created_at), "made_by": made.map(|m| m.made_by), "header": crate::runtime::BYPASS_HEADER }))
    })
    .await
    .map(Json)
}

/// A new bypass secret (the old one stops working): the only time it's shown. It's its maker's:
/// it opens the project's previews only while they still may.
async fn rotate_bypass(AxState(e): S, Path(project): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> crate::Result<Response> {
    let (maker, by) = maker_of(who, grant);
    let v = blocking(e.clone(), move |e| {
        e.workspace_project(&project)?;
        let (secret, at) = e.store.rotate_bypass(&project, &by, maker.as_deref())?;
        // Services that check access themselves (roll apps) get the new secret's hash.
        e.reconverge(&project)?;
        Ok(json!({ "enabled": true, "created_at": at, "made_by": by, "header": crate::runtime::BYPASS_HEADER, "secret": secret }))
    })
    .await?;
    e.kick();
    let mut r = (StatusCode::CREATED, Json(v)).into_response();
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(r)
}

async fn delete_bypass(AxState(e): S, Path(project): Path<String>) -> crate::Result<StatusCode> {
    blocking(e.clone(), move |e| {
        e.workspace_project(&project)?;
        e.store.delete_bypass(&project)?;
        e.reconverge(&project)
    })
    .await?;
    e.kick();
    Ok(StatusCode::NO_CONTENT)
}

/// `{hooks: [{id, name, branches, created_at, fired_at, made_by}]}`: never their secrets.
async fn hooks(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<Value>> {
    let hooks = blocking(e, move |e| {
        e.workspace_project(&project)?;
        e.store.hooks(&project)
    })
    .await?;
    Ok(Json(json!({ "hooks": hooks })))
}

#[derive(Deserialize)]
struct NewHook {
    name: String,
    #[serde(default = "every_branch")]
    branches: Vec<String>,
}

fn every_branch() -> Vec<String> {
    vec!["*".into()]
}

/// `{name, branches?}` → 201 `{hook, path}`: the path (`/v1/previews/hooks/rlb_…`) is shown
/// only here.
async fn create_hook(AxState(e): S, Path(project): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Response> {
    let b: NewHook = serde_json::from_slice(&b).map_err(|err| Error::BadRequest(format!("expected {{name, branches?}}: {err}")))?;
    let (maker, by) = maker_of(who, grant);
    let (hook, path) = blocking(e, move |e| e.create_hook(&project, &b.name, &b.branches, &by, maker.as_deref())).await?;
    let mut r = (StatusCode::CREATED, Json(json!({ "hook": hook, "path": path }))).into_response();
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(r)
}

async fn delete_hook(AxState(e): S, Path((project, hook)): Path<(String, String)>) -> crate::Result<StatusCode> {
    blocking(e, move |e| {
        e.workspace_project(&project)?;
        e.store.delete_hook(&project, &hook)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET …/flows`: the project's flows by name, and the latest makes, changes and deletes of them.
/// A typed step's given value is only said to be (`{"set": true}`): whoever reads the previews
/// lists them, and only the project's admins read the values (`GET …/flows/{flow}`).
async fn flows(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<Value>> {
    let (flows, log) = blocking(e, move |e| {
        e.workspace_project(&project)?;
        Ok::<_, Error>((e.store.flows(&project)?, e.store.flow_log(&project)?))
    })
    .await?;
    let flows: Vec<Value> = flows.iter().map(crate::flows::Flow::listed).collect();
    Ok(Json(json!({ "flows": flows, "log": log })))
}

/// `GET …/flows/{flow}` → `{flow}`: one flow with its typed values, for its editor (the
/// project's admins, as editing it is).
async fn flow(AxState(e): S, Path((project, flow)): Path<(String, String)>) -> crate::Result<Json<Value>> {
    let flow = blocking(e, move |e| {
        e.workspace_project(&project)?;
        e.store.flow(&project, &flow)?.ok_or_else(|| Error::NotFound("no such flow".into()))
    })
    .await?;
    Ok(Json(json!({ "flow": flow })))
}

/// `GET …/flows/{flow}/recording` → `{flow, preview, origin, outside?, recording}`: a failed flow's
/// last run's recording for the dashboard's player, in a kept session's shape, read as the flow's
/// results are (docs/previews.md, "A failed flow's run as a replay").
async fn flow_recording(AxState(e): S, Path((project, flow)): Path<(String, String)>) -> crate::Result<Response> {
    let (ok, p) = (e.clone(), project.clone());
    blocking(ok, move |e| e.workspace_project(&p)).await?;
    let rec = e.flow_recording(&project, &flow).await?;
    let body = format!(
        "{{\"flow\":{},\"preview\":{},\"origin\":{},{}\"recording\":{}}}",
        json!(flow),
        json!(rec.preview),
        json!(rec.origin),
        if rec.outside { "\"outside\":true," } else { "" },
        rec.json
    );
    let mut resp = ([(axum::http::header::CONTENT_TYPE, "application/json"), (axum::http::header::CACHE_CONTROL, "private, no-store"), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")], body).into_response();
    if rec.outside {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, axum::http::HeaderValue::from_static("true"));
    }
    Ok(resp)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewFlow {
    name: String,
    preview: Option<String>,
    session: Option<String>,
    note: Option<String>,
    repo: Option<String>,
    service: Option<String>,
    page: Option<String>,
    steps: Option<Vec<crate::flows::FlowStep>>,
    #[serde(default)]
    given: std::collections::BTreeMap<String, String>,
    spec: Option<String>,
}

/// `{name, preview, session | note}` → 201 `{flow, said}`: a flow derived from that recording;
/// `{name, service, page, steps, given?, repo?, spec?}` → 201 `{flow, said: []}`: one made from
/// those steps (a Playwright test the dashboard read).
async fn make_flow(AxState(e): S, Path(project): Path<String>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Response> {
    let b: NewFlow = serde_json::from_slice(&b).map_err(|err| Error::BadRequest(format!("expected {{name, preview, session or note}} or {{name, service, page, steps, given?}}: {err}")))?;
    if let Some(steps) = b.steps {
        let (Some(service), Some(page), None, None, None) = (b.service, b.page, &b.preview, &b.session, &b.note) else {
            return Err(Error::BadRequest("a flow made from steps has a service and a page, and no preview, session or note".into()));
        };
        if service.is_empty() || service.len() > 63 || b.repo.as_deref().is_some_and(|r| r.is_empty() || r.len() > 255) {
            return Err(Error::BadRequest("service: one of the project's previews' services (repo: one of its repos)".into()));
        }
        let (_, by) = maker_of(who, grant);
        let p = project.clone();
        blocking(e.clone(), move |e| e.workspace_project(&p).map(drop)).await?;
        let f = crate::engine::flows::Imported { name: b.name, repo: b.repo, service, page, steps, given: b.given, spec: b.spec };
        let flow = e.import_flow(&project, f, &by).await?;
        return Ok((StatusCode::CREATED, Json(json!({ "flow": flow, "said": [] }))).into_response());
    }
    if b.service.is_some() || b.page.is_some() || b.repo.is_some() || !b.given.is_empty() || b.spec.is_some() {
        return Err(Error::BadRequest("service, page, given, repo and spec go with steps".into()));
    }
    let Some(preview) = b.preview else { return Err(Error::BadRequest("preview: the preview the recording is on".into())) };
    check_id(&preview)?;
    let source = match (b.session, b.note) {
        (Some(s), None) if session_id_ok(&s) => crate::engine::flows::FlowSource::Session(s),
        (None, Some(n)) if !n.is_empty() && n.len() <= 64 => crate::engine::flows::FlowSource::Note(n),
        _ => return Err(Error::BadRequest("one of session (a kept session's id) or note".into())),
    };
    let (_, by) = maker_of(who, grant);
    let p = project.clone();
    blocking(e.clone(), move |e| e.workspace_project(&p).map(drop)).await?;
    let (flow, said) = e.make_flow(&project, &preview, &b.name, source, &by).await?;
    Ok((StatusCode::CREATED, Json(json!({ "flow": flow, "said": said }))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowEdit {
    name: Option<String>,
    steps: Option<Vec<crate::flows::FlowStep>>,
    version: Option<i64>,
}

/// `{name?, steps?, version?}` → `{flow}`: renamed, or its steps replaced within its recording's.
async fn update_flow(AxState(e): S, Path((project, flow)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>, b: Bytes) -> crate::Result<Json<Value>> {
    let b: FlowEdit = serde_json::from_slice(&b).map_err(|err| Error::BadRequest(format!("expected {{name?, steps?, version?}}: {err}")))?;
    let (_, by) = maker_of(who, grant);
    let p = project.clone();
    blocking(e.clone(), move |e| e.workspace_project(&p).map(drop)).await?;
    let flow = e.update_flow(&project, &flow, b.name.as_deref(), b.steps.as_deref(), b.version, &by).await?;
    Ok(Json(json!({ "flow": flow })))
}

async fn delete_flow(AxState(e): S, Path((project, flow)): Path<(String, String)>, who: Option<axum::Extension<roll_auth::SignedIn>>, grant: Option<axum::Extension<roll_auth::Grant>>) -> crate::Result<StatusCode> {
    let (_, by) = maker_of(who, grant);
    blocking(e, move |e| {
        e.workspace_project(&project)?;
        e.store.delete_flow(&project, &flow, &by)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The person a request is, for their own settings: a signed-in person's session, never the
/// operator or a token (rolld's gate lets no token reach these routes).
fn person(who: Option<axum::Extension<roll_auth::SignedIn>>) -> crate::Result<String> {
    who.map(|axum::Extension(u)| u.user).ok_or_else(|| Error::BadRequest("only a signed-in person has their own previews mail settings".into()))
}

/// `GET /v1/previews/health`: `{reseal}`, the reseal under the current deployment key
/// (`store/reseal.rs`): `{key, resealed: "all" | count, unopened, finished_at}`, the key its id
/// (a hash, never the key); null without a key.
async fn health(AxState(e): S) -> crate::Result<Json<Value>> {
    let r = blocking(e, |e| e.store.resealed()).await?;
    Ok(Json(serde_json::json!({ "reseal": r.map(|r| r.json()) })))
}

/// `GET /v1/previews/mail/me`: `{note_mail: "all" | "threads" | "off", preview_mail: bool}`, the
/// caller's own settings for the mail about notes and about their pushes' failed previews, in
/// every project.
async fn my_mail(AxState(e): S, who: Option<axum::Extension<roll_auth::SignedIn>>) -> crate::Result<Json<Value>> {
    let user = person(who)?;
    let (note_mail, preview_mail) = blocking(e, move |e| Ok((e.store.note_mail(&user)?, e.store.preview_mail(&user)?))).await?;
    Ok(Json(json!({ "note_mail": note_mail, "preview_mail": preview_mail })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MyMailBody {
    note_mail: Option<crate::notes::NoteMail>,
    preview_mail: Option<bool>,
}

/// `PUT /v1/previews/mail/me` `{note_mail?, preview_mail?}` (one at least): what of previews'
/// mail reaches the caller. Both settings back.
async fn put_my_mail(AxState(e): S, who: Option<axum::Extension<roll_auth::SignedIn>>, b: Bytes) -> crate::Result<Json<Value>> {
    let user = person(who)?;
    let MyMailBody { note_mail, preview_mail } = body(&b)?;
    if note_mail.is_none() && preview_mail.is_none() {
        return Err(Error::BadRequest("note_mail or preview_mail".into()));
    }
    let (note_mail, preview_mail) = blocking(e, move |e| {
        if let Some(m) = note_mail {
            e.store.set_note_mail(&user, m)?;
        }
        if let Some(on) = preview_mail {
            e.store.set_preview_mail(&user, on)?;
        }
        Ok((e.store.note_mail(&user)?, e.store.preview_mail(&user)?))
    })
    .await?;
    Ok(Json(json!({ "note_mail": note_mail, "preview_mail": preview_mail })))
}

#[derive(Deserialize)]
struct UnsubscribeQuery {
    #[serde(default)]
    t: String,
}

/// A small page of its own (no dashboard, no session), every value escaped, linking to the
/// person's own settings (the Account page, a path on roll's own URL: rolld serves both).
fn unsubscribe_html(status: StatusCode, heading: &str, lead: &str, form: Option<&str>) -> Response {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let form = form.map_or(String::new(), |t| {
        format!(
            "<form method=\"post\" action=\"?t={}\"><input type=\"hidden\" name=\"List-Unsubscribe\" value=\"One-Click\"><button type=\"submit\">Unsubscribe</button></form>",
            esc(t)
        )
    });
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\"><title>roll</title>\
         <style>body{{margin:0;font:14px/1.6 -apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif;background:#000;color:#ededed}}main{{max-width:420px;margin:12vh auto;padding:0 16px}}h1{{font-size:20px;font-weight:600;letter-spacing:-0.04em;margin:0 0 8px}}p{{color:#a1a1a1;margin:0 0 20px}}button{{font:inherit;background:#ededed;color:#000;border:0;border-radius:8px;padding:9px 16px;cursor:pointer}}a{{color:#4c8dff}}form{{margin:0 0 20px}}\
         @media (prefers-color-scheme:light){{body{{background:#fff;color:#0a0a0a}}p{{color:#525252}}button{{background:#0a0a0a;color:#fff}}a{{color:#2065df}}}}</style></head>\
         <body><main><h1>{}</h1><p>{}</p>{form}<p><a href=\"/dashboard/account\">Your previews mail settings</a></p></main></body></html>",
        esc(heading),
        esc(lead)
    );
    (status, [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"), (axum::http::header::CACHE_CONTROL, "no-store")], page).into_response()
}

fn bad_unsubscribe() -> Response {
    unsubscribe_html(StatusCode::BAD_REQUEST, "This link doesn't work", "It isn't one roll made, or it's expired. Your previews mail settings in roll change what reaches you.", None)
}

/// `GET /v1/previews/unsubscribe?t=…`: what the link does and a button to do it. A GET never
/// acts (mail scanners open links).
async fn unsubscribe_page(AxState(e): S, Query(q): Query<UnsubscribeQuery>) -> Response {
    match e.unsubscribe_what(&q.t) {
        None => bad_unsubscribe(),
        Some(crate::notes::Unsubscribe::Notes) => unsubscribe_html(StatusCode::OK, "Stop roll previews' mail about notes?", "You won't get mail about notes and replies on previews, in any project. Your previews mail settings in roll turn it back on.", Some(&q.t)),
        Some(crate::notes::Unsubscribe::Failed) => unsubscribe_html(StatusCode::OK, "Stop mail about your failed previews, assigned notes and sign-offs?", "You won't get mail when a preview of your push fails, a note is assigned to you or a preview asks for your sign-off, in any project. Your previews mail settings in roll turn it back on.", Some(&q.t)),
    }
}

/// `POST /v1/previews/unsubscribe?t=…` (RFC 8058; a mail program's one click, or the page's
/// button): the link's person gets none of the mail it's about now (notes, or failed previews).
/// The token is the credential and a POST is never a scanner's, so the body isn't read.
async fn unsubscribe(AxState(e): S, Query(q): Query<UnsubscribeQuery>) -> Response {
    match blocking(e, move |e| e.unsubscribe(&q.t)).await {
        Ok(crate::notes::Unsubscribe::Notes) => unsubscribe_html(StatusCode::OK, "You're unsubscribed", "roll previews' mail about notes won't reach you. Your previews mail settings in roll turn it back on.", None),
        Ok(crate::notes::Unsubscribe::Failed) => unsubscribe_html(StatusCode::OK, "You're unsubscribed", "Mail about your pushes' failed previews, notes assigned to you and sign-offs asked of you won't reach you. Your previews mail settings in roll turn it back on.", None),
        Err(Error::BadRequest(_)) => bad_unsubscribe(),
        Err(e) => e.into_response(),
    }
}

/// A deploy hook fired: 202 `{rebuilt: [preview ids], coalesced}`; anything but a live hook is
/// a 404, and a 503 (nothing done) when whether its maker still may couldn't be read. The body is
/// ignored (a CMS sends its own payload).
async fn run_hook(AxState(e): S, Path(secret): Path<String>, req: axum::extract::Request) -> crate::Result<Response> {
    let from = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_string());
    let (rebuilt, coalesced) = blocking(e, move |e| e.run_hook(&secret, from.as_deref())).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "rebuilt": rebuilt, "coalesced": coalesced }))).into_response())
}

async fn usage(AxState(e): S, Path(project): Path<String>) -> crate::Result<Json<Value>> {
    blocking(e, move |e| {
        e.workspace_project(&project)?;
        let mut total = Cost::default();
        let mut n = 0;
        for r in e.store.rows(Some(&project))? {
            n += 1;
            total.add(&e.store.view(r)?.cost);
        }
        // Its seeded bases (`seed.base`) are kept for its previews like their branches.
        let (bytes, usd_month) = e.store.seed_base_usage(&project)?;
        total.bytes += bytes;
        total.sleeping_usd_month += usd_month;
        let t = total.rounded();
        // This month against the budget: live previews and the ones deleted this month.
        let now = e.store.now_ms()?;
        let spent = e.store.spent(&project, crate::store::month_start(now))? + t.month_to_date_usd;
        let s = e.store.settings(&project)?;
        let budget = s.max_usd_month;
        // The spent budget that holds its previews asleep now (`budget_action: "sleep"`), since when.
        let asleep_since = e.store.budget_sleep(&project)?.map(|h| h.at);
        Ok(json!({
            "previews": n,
            "sleeping_usd_month": t.sleeping_usd_month,
            "active_usd_hour": t.active_usd_hour,
            "month_to_date_usd": t.month_to_date_usd,
            "bytes": t.bytes,
            "spent_usd_month": (spent * 1e6).round() / 1e6,
            "max_usd_month": budget,
            "budget_action": s.budget_action,
            "budget_asleep_since": asleep_since,
        }))
    })
    .await
    .map(Json)
}

#[cfg(test)]
mod tests {
    /// Of one preview a single trace body is read at a time, and however many it sends, another's is read beside it.
    #[tokio::test]
    async fn one_trace_body_of_each_preview_at_a_time() {
        let soon = std::time::Duration::from_millis(50);
        let first = super::otlp_turn("pv_a").await.unwrap();
        let more: Vec<_> = (0..10).map(|_| tokio::spawn(async { super::otlp_turn("pv_a").await })).collect();
        assert!(tokio::time::timeout(soon, super::otlp_turn("pv_a")).await.is_err(), "it waits for the first");
        drop(tokio::time::timeout(soon * 100, super::otlp_turn("pv_b")).await.expect("another preview's doesn't").unwrap());
        drop(first);
        for m in more {
            drop(m.await.unwrap().unwrap());
        }
        drop(super::otlp_turn("pv_b").await.unwrap());
        assert_eq!(super::OTLP_OF.lock().len(), 1, "nothing is kept of those that are done");
    }

    /// A route's id read by the middlewares is the one the handler's `Path` reads: a client may
    /// percent-encode it (`pv%5Fabc`), and a `+` in a path is itself.
    #[test]
    fn path_segments_are_read_as_the_handlers_read_them() {
        assert_eq!(super::segments("/v1/previews/pv%5Fabc/logs"), ["v1", "previews", "pv_abc", "logs"]);
        assert_eq!(super::segments("/a+b/%2"), ["a+b", "%2"]);
    }

    /// A port carried to a laptop (`…/forward`, `…/swap`) ends when whoever opened it isn't let in
    /// any more, and says so. Somebody who has stopped reading by then doesn't keep it open.
    #[tokio::test]
    async fn a_carried_port_ends_when_its_opener_isnt_let_in_any_more() {
        use axum::extract::ws::WebSocketUpgrade;
        use futures::StreamExt;
        use roll_auth::stay::{EVERY, LetIn, Question, Said, Stay, Stays, StillIn, watch};
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio_tungstenite::tungstenite::Message;

        struct No;
        impl StillIn for No {
            fn still_in<'a>(&'a self, _: &'a Question) -> roll_auth::BoxFuture<'a, Result<Said<'a>, String>> {
                Box::pin(async { Ok(Said::Answer(LetIn::No)) })
            }
        }
        let stays = Stays::new(std::sync::Arc::new(No), EVERY);
        let (over, mut ended) = tokio::sync::mpsc::unbounded_channel();
        // A service that never stops talking.
        let carry = move |stay: Option<axum::Extension<Stay>>, ws: WebSocketUpgrade| {
            let over = over.clone();
            async move {
                ws.on_upgrade(move |socket| async move {
                    let (mut service, io) = tokio::io::duplex(64 << 10);
                    let (_here, gone) = tokio::sync::watch::channel(false);
                    let talks = tokio::spawn(async move { while service.write_all(&[7; 4096]).await.is_ok() {} });
                    super::bridge_io(socket, io, gone, stay.as_deref()).await;
                    let _ = talks.await;
                    let _ = over.send(());
                })
            }
        };
        let ada = roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() };
        let api = axum::Router::new().route("/port", axum::routing::get(carry)).layer(axum::middleware::from_fn_with_state(stays.clone(), watch)).layer(axum::Extension(ada));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/port", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, api).await });

        let (mut reads, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        let (_doesnt, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        assert!(matches!(reads.next().await, Some(Ok(Message::Binary(_)))));
        // Until what the second one doesn't read fills everything on the way.
        tokio::time::sleep(Duration::from_millis(500)).await;
        stays.ask_now("usr_ada");
        let said = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match reads.next().await {
                    Some(Ok(Message::Close(why))) => return why.map(|w| w.reason.to_string()),
                    Some(Ok(_)) => {}
                    _ => return None,
                }
            }
        });
        assert_eq!(said.await.unwrap().as_deref(), Some("You can't do this here any more."));
        for which in ["one", "both"] {
            tokio::time::timeout(Duration::from_secs(20), ended.recv()).await.unwrap_or_else(|_| panic!("{which} still open"));
        }
    }
}
