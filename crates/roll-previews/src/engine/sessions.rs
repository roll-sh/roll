//! Sessions kept without a note (docs/previews.md, "Sessions kept without a note"): a team
//! visitor's session replay, kept when their page hit an error, a failed request or a rage click
//! (or a small sample), read by whoever reads the preview's notes, one preview's at a time or a
//! project's in one list. Each carries a timeline: its page's errors, console lines and page
//! changes, as the recorder heard them, and its visitor's every request through roll in the time
//! it covers (a waterfall), and a sealed summary of what its person did that its list filters by.

use super::*;

/// The most people a project's list of sessions names for its filter.
pub const PEOPLE_LISTED: usize = 100;
/// The most of a project's kept sessions one page of its list reads (and, searching, opens the
/// sealed summary of): past it the page ends where it got to, and its `next` goes on from there.
pub const SESSIONS_SCANNED: usize = 500;
/// How many rows each read of them takes.
const SCAN_BATCH: usize = 100;

/// A page of a project's kept sessions ([`Engine::project_sessions`]).
pub struct SessionsPage {
    pub sessions: Vec<crate::ProjectSession>,
    /// Where the next page starts (`None`: this was the last).
    pub next: Option<String>,
    /// The people the readable previews' sessions are of.
    pub people: Vec<String>,
    /// With steps to filter by: how many of the sessions the page read reached each.
    pub funnel: Option<Funnel>,
}

/// A funnel over the sessions a page read (PostHog's funnels): `read` of them passed every other
/// filter and the search, and `reached[n]` of those did the first `n + 1` steps in order
/// ([`crate::recording::reached`]). Each session is counted on one page only, so a list's pages add
/// up.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Funnel {
    pub read: usize,
    pub reached: Vec<usize>,
}

/// A kept session's recording as it's read ([`Engine::session_recording`]).
pub struct SessionRecording {
    /// The cleaned recording (`recording::clean`'s JSON).
    pub json: String,
    /// Where its page was served from: the only origin its player loads anything from.
    pub origin: String,
}

impl Engine {
    /// How many days preview `r` keeps its team visitors' sessions, or `None` when it keeps none:
    /// the project's `sessions` rule is off, nothing can be kept sealed, or its pages are a
    /// fork's code at a head nobody approved (one a writer approved runs, and is kept).
    pub fn session_days(&self, r: &Row) -> Result<Option<u32>> {
        if !self.store.keeps_recordings() {
            return Ok(None);
        }
        let rule = self.store.settings(&r.project_id)?.sessions;
        if !rule.on {
            return Ok(None);
        }
        Ok(self.runs_approved(r)?.then_some(rule.days))
    }

    /// Whether preview `r`'s pages run code its team stands behind: its own repo's, or a fork's at
    /// a head a writer approved (one nobody approved keeps no recording of its pages).
    fn runs_approved(&self, r: &Row) -> Result<bool> {
        Ok(r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build())))
    }

    /// Whether a failed flow's run on preview `r` (not main's: the caller says) may keep its
    /// recording (docs/previews.md, "A failed flow's run as a replay"): where recordings can be
    /// kept sealed, as its sessions' rule has it for a fork's preview. The project's `sessions`
    /// rule is about its people's sessions; a flow's run is roll's own browser, and goes with
    /// its run.
    pub fn keeps_flow_recordings(&self, r: &Row) -> Result<bool> {
        Ok(self.store.keeps_recordings() && self.runs_approved(r)?)
    }

    /// `POST /__roll/session`: a team visitor's session replay (`bytes`, through `service`), sent
    /// by their page when something went wrong on it (`why`, the page's word) or as a sample.
    /// Only a signed-in person's (`user`: the runtime let them in by a live team session;
    /// `visitor`: their visit, counted as a note's uploads are), only while
    /// [`Engine::session_days`] says so, read and cleaned as a note's
    /// ([`crate::recording::clean`]) and kept sealed within the caps. Its timeline: the page's
    /// errors, console lines and page changes in it, and the requests roll's proxy answered
    /// (`proxied`: the visitor's own, the preview's others the page names by id, and when the page
    /// sent it), each a note's request line ([`crate::notes::request_line`]) with its path masked
    /// as a note's is; the page's words masked too, and none of it kept when the masks can't be
    /// read ([`crate::recording::session_log`]). Its id, or `None` where none is kept. A roll apps
    /// `pv-` host's session comes here too (rolld's `FeedbackNotes` port: apps' proxy let `user`
    /// in by their roll session), with the lines apps' proxy kept, by the same rules.
    #[allow(clippy::too_many_arguments)]
    pub async fn keep_session(self: &Arc<Self>, id: &str, user: &str, visitor: &str, service: &str, why: &str, bytes: Vec<u8>, mut proxied: crate::recording::Proxied) -> Result<Option<String>> {
        let r = self.store.row(id)?;
        if self.session_days(&r)?.is_none() {
            return Ok(None);
        }
        self.take_upload(id, None, visitor)?;
        let origin = self.service_origin(id, service)?;
        let hosts = self.preview_origins(id)?;
        let mut handle = self.store.visit_handle(id, user)?;
        // A person with no visit of previews' own (roll apps' host let them in by their own
        // session): named by their roll handle, as a visit names them.
        if handle == user
            && let Some(v) = self.visitors.get().cloned()
        {
            let u = user.to_string();
            if let Ok(Ok(names)) = tokio::task::spawn_blocking(move || v.names_of(&u)).await
                && let Some(h) = names.into_iter().next().filter(|h| !h.is_empty())
            {
                handle = h;
            }
        }
        let canvas = self.store.settings(&r.project_id)?.replay_canvas;
        let masks = self.masks(id).await.ok();
        for lines in [&mut proxied.own, &mut proxied.named] {
            *lines = match &masks {
                Some(m) => std::mem::take(lines)
                    .into_iter()
                    .map(crate::notes::request_line)
                    .map(|mut l| {
                        l.path = code_control::ci::mask(&l.path, m);
                        l.trace = None;
                        l
                    })
                    .collect(),
                None => Vec::new(),
            };
        }
        proxied.service = service.to_string();
        proxied.origins = self.store.services(id)?.into_iter().filter_map(|s| Some((s.name, url::Url::parse(&s.url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?.origin().ascii_serialization()))).collect();
        let (store, id, service, user, why) = (self.store.clone(), id.to_string(), service.to_string(), user.to_string(), why.to_string());
        let kept = tokio::task::spawn_blocking(move || {
            let json = crate::recording::clean(&bytes, Some(&origin), &hosts, canvas).map_err(Error::BadRequest)?;
            let json = crate::recording::session_log(&json, masks.as_deref(), &proxied);
            let (path, ms) = crate::recording::summary(&json);
            let log = crate::recording::log_summary(&json);
            let why = crate::recording::reasons(&why);
            let k = crate::store::NewSession { preview: &id, project: &r.project_id, user: &user, handle: &handle, service: &service, path: &path, why: &why, ms, log: &log };
            store.keep_session(&k, &json).map(|sid| sid.map(|sid| (sid, json, id, service)))
        })
        .await
        .map_err(|e| Error::Internal(format!("reading a session: {e}")))??;
        Ok(kept.map(|(sid, json, id, service)| {
            self.keep_assets(&id, &sid, &service, json);
            sid
        }))
    }

    /// The oldest a session may have been kept and still be read (ms): the project's `days` ago.
    fn sessions_since(&self, r: &Row) -> Result<i64> {
        let days = self.store.settings(&r.project_id)?.sessions.days;
        Ok(self.store.now_ms()? - crate::store::days_ms(days))
    }

    /// `GET …/sessions`: the preview's kept sessions, newest first, each with its link.
    pub fn sessions(&self, id: &str) -> Result<Vec<crate::Session>> {
        let r = self.store.row(id)?;
        let mut sessions = self.store.sessions(id, self.sessions_since(&r)?)?;
        for s in &mut sessions {
            s.link = self.session_link(&r.project_id, id, &s.id, None);
        }
        Ok(sessions)
    }

    /// Where roll's dashboard opens a kept session's player (`at`: a moment on its recording's
    /// clock, ms; none: where it ends): the project's previews page, which reads it through
    /// `GET …/sessions/{session}`, so only those who read the preview's notes see anything there.
    /// The link names the session, never anything it holds.
    pub fn session_link(&self, project: &str, preview: &str, session: &str, at: Option<u64>) -> String {
        let web = self.cfg.web_url.as_deref().unwrap_or("").trim_end_matches('/');
        let at = at.map(|t| format!("&at={t}")).unwrap_or_default();
        format!("{web}/dashboard/projects/{}/previews?session={}&of={}{at}", crate::visit::encode(project), crate::visit::encode(session), crate::visit::encode(preview))
    }

    /// `GET …/projects/{project}/sessions`: the project's kept sessions on `rows` (the previews the
    /// caller reads, each asked as a preview's notes are), newest first, past the project's days,
    /// that pass `f` (its steps, in order, read from each one's sealed summary:
    /// [`crate::recording::reached`]) and whose page, errors, request paths or console lines hold
    /// `q` (any case, the masked words its summary keeps), `limit` of them, each with a link at its
    /// first error; where the next page starts (`None`: the last); the people they're of (on those
    /// previews, at most [`PEOPLE_LISTED`]); and with steps, the funnel of what the page read. A
    /// page reads at most [`SESSIONS_SCANNED`] sessions, a batch at a time, and opens a summary
    /// only to search or filter it or to list its session, never a recording: a search or filter
    /// that finds fewer than `limit` in them ends the page there, with a `next` that goes on after
    /// the last read.
    pub fn project_sessions(&self, project: &str, rows: &[Row], mut f: crate::store::SessionFilter, q: &str, limit: usize) -> Result<SessionsPage> {
        let days = self.store.settings(project)?.sessions.days;
        let since = self.store.now_ms()? - crate::store::days_ms(days);
        f.since = f.since.max(since);
        let readable: std::collections::HashMap<&str, &Row> = rows.iter().filter(|r| r.project_id == project && r.desired != crate::Desired::Deleted).map(|r| (r.id.as_str(), r)).collect();
        // Only theirs are read: another preview's row never reaches a page, its `next` or its count.
        let ids: Vec<String> = readable.keys().map(|id| id.to_string()).collect();
        let q = q.to_lowercase();
        let mut out = Vec::new();
        // Where the next page starts: after the last session listed when another follows it, or
        // after the last one read when the scan ran out first.
        let mut next: Option<(i64, String)> = None;
        let mut scanned = 0;
        let mut funnel = (!f.steps.is_empty()).then(|| Funnel { read: 0, reached: vec![0; f.steps.len()] });
        'scan: loop {
            let batch = self.store.project_sessions(project, &ids, &f, SCAN_BATCH.min(SESSIONS_SCANNED - scanned))?;
            let ended = batch.len() < SCAN_BATCH.min(SESSIONS_SCANNED - scanned);
            for row in batch {
                scanned += 1;
                // The row before this one: where a page that's full here ends, so whatever it read
                // (and its funnel counted) is never read again on the next.
                let before = f.after.replace((row.session.at, row.session.id.clone()));
                let Some(r) = readable.get(row.preview.as_str()) else { continue };
                let log = (!q.is_empty() || !f.steps.is_empty()).then(|| self.store.session_log(&row));
                let holds = |words: &[String]| words.iter().any(|w| w.to_lowercase().contains(&q));
                if let Some(log) = &log
                    && !q.is_empty()
                    && !row.session.path.to_lowercase().contains(&q)
                    && !holds(&log.errors)
                    && !holds(&log.paths)
                    && !holds(&log.console_lines)
                {
                    continue;
                }
                let reached = log.as_ref().map_or(0, |log| crate::recording::reached(log, &f.steps));
                if reached < f.steps.len() {
                    if let Some(funnel) = &mut funnel {
                        funnel.read += 1;
                        funnel.reached[..reached].iter_mut().for_each(|n| *n += 1);
                    }
                    continue;
                }
                if out.len() == limit {
                    next = before;
                    break 'scan;
                }
                if let Some(funnel) = &mut funnel {
                    funnel.read += 1;
                    funnel.reached.iter_mut().for_each(|n| *n += 1);
                }
                let log = log.unwrap_or_else(|| self.store.session_log(&row));
                let mut session = row.session;
                let at = crate::recording::Step::Error.when(&log).map(|(first, _)| first);
                session.link = self.session_link(project, &r.id, &session.id, at);
                out.push(crate::ProjectSession {
                    preview: r.id.clone(),
                    title: r.title.clone(),
                    change: r.change_id.clone(),
                    branch: r.branch.clone(),
                    number: r.number,
                    github_pr: r.github_pr,
                    error: log.errors.first().cloned(),
                    errors: log.errors.len(),
                    requests: log.requests,
                    console: log.console,
                    outside: !r.trusted,
                    session,
                });
            }
            if ended {
                break;
            }
            if scanned == SESSIONS_SCANNED {
                next = f.after.clone();
                break;
            }
        }
        let next = next.map(|(at, id)| crate::notes::cursor(at, &id));
        let people: std::collections::BTreeSet<String> = self.store.session_people(project, since)?.into_iter().filter(|(p, _)| readable.contains_key(p.as_str())).map(|(_, h)| h).collect();
        Ok(SessionsPage { sessions: out, next, people: people.into_iter().take(PEOPLE_LISTED).collect(), funnel })
    }

    /// `GET …/sessions/{session}`: a kept session's recording and the origin of its page's service
    /// (the one place its player may load from).
    pub async fn session_recording(&self, id: &str, session: &str) -> Result<SessionRecording> {
        let (json, service) = self.kept_session(id, session).await?;
        let origin = self.service_origin(id, &service)?;
        Ok(SessionRecording { json, origin })
    }

    /// `GET …/sessions/{session}/pictures/{n}` and `…/fonts/{n}`: the `n`th picture or font a kept
    /// session's recording lists, as a note's are served ([`Engine::note_asset`]).
    pub async fn session_asset(self: &Arc<Self>, id: &str, session: &str, kind: crate::recording::assets::Kind, n: usize) -> Result<(String, Vec<u8>)> {
        let (json, service) = self.kept_session(id, session).await?;
        self.replay_asset(id, session, &service, json, kind, n).await
    }

    pub(super) async fn kept_session(&self, id: &str, session: &str) -> Result<(String, String)> {
        let r = self.store.row(id)?;
        let since = self.sessions_since(&r)?;
        let (store, id, session) = (self.store.clone(), id.to_string(), session.to_string());
        let kept = tokio::task::spawn_blocking(move || store.session(&id, &session, since)).await.map_err(|e| Error::Internal(format!("opening a session: {e}")))??;
        kept.map(|k| (k.json, k.service)).ok_or_else(|| Error::NotFound("no such session kept (they go after the project's days)".into()))
    }

    /// `POST …/notes/{note}/recording {session, at}` ("Note this moment"): a kept session's
    /// recording, ending at `at` on its clock, kept as the note's. Only the note's author (`by`:
    /// every name the caller goes by; `None` for the operator), and a note has one once. The
    /// session stays until its days end.
    pub async fn note_from_session(&self, id: &str, note: &str, session: &str, at: u64, by: Option<&[String]>) -> Result<()> {
        let r = self.store.row(id)?;
        self.own_note(&r, note, by).await?;
        let since = self.sessions_since(&r)?;
        let (store, id, note, session) = (self.store.clone(), id.to_string(), note.to_string(), session.to_string());
        let kept = tokio::task::spawn_blocking(move || store.note_recording_from_session(&id, &session, since, &note, at)).await.map_err(|e| Error::Internal(format!("keeping a recording: {e}")))??;
        if !kept {
            return Err(Error::NotFound("no such session kept, or the note has a replay already".into()));
        }
        Ok(())
    }
}
