//! Sessions kept without a note (docs/previews.md, "Sessions kept without a note"): a team
//! visitor's session replay, kept when their page hit an error, a failed request or a rage click
//! (or a small sample), read by whoever reads the preview's notes.

use super::*;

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
        let approved = r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build()));
        Ok(approved.then_some(rule.days))
    }

    /// `POST /__roll/session`: a team visitor's session replay (`bytes`, through `service`), sent
    /// by their page when something went wrong on it (`why`, the page's word) or as a sample.
    /// Only a signed-in person's (`user`: the runtime let them in by a live team session;
    /// `visitor`: their visit, counted as a note's uploads are), only while
    /// [`Engine::session_days`] says so, read and cleaned as a note's
    /// ([`crate::recording::clean`]) and kept sealed within the caps. Its id, or `None` where
    /// none is kept.
    pub async fn keep_session(&self, id: &str, user: &str, visitor: &str, service: &str, why: &str, bytes: Vec<u8>) -> Result<Option<String>> {
        let r = self.store.row(id)?;
        if self.session_days(&r)?.is_none() {
            return Ok(None);
        }
        self.take_upload(id, None, visitor)?;
        let origin = self.service_origin(id, service)?;
        let handle = self.store.visit_handle(id, user)?;
        let canvas = self.store.settings(&r.project_id)?.replay_canvas;
        let (store, id, service, user, why) = (self.store.clone(), id.to_string(), service.to_string(), user.to_string(), why.to_string());
        tokio::task::spawn_blocking(move || {
            let json = crate::recording::clean(&bytes, Some(&origin), canvas).map_err(Error::BadRequest)?;
            let (path, ms) = crate::recording::summary(&json);
            let why = crate::recording::reasons(&why);
            let k = crate::store::NewSession { preview: &id, project: &r.project_id, user: &user, handle: &handle, service: &service, path: &path, why: &why, ms };
            store.keep_session(&k, &json)
        })
        .await
        .map_err(|e| Error::Internal(format!("reading a session: {e}")))?
    }

    /// The oldest a session may have been kept and still be read (ms): the project's `days` ago.
    fn sessions_since(&self, r: &Row) -> Result<i64> {
        let days = self.store.settings(&r.project_id)?.sessions.days;
        Ok(self.store.now_ms()? - crate::store::days_ms(days))
    }

    /// `GET …/sessions`: the preview's kept sessions, newest first.
    pub fn sessions(&self, id: &str) -> Result<Vec<crate::Session>> {
        let r = self.store.row(id)?;
        self.store.sessions(id, self.sessions_since(&r)?)
    }

    /// `GET …/sessions/{session}`: a kept session's recording and the origin of its page's service
    /// (the one place its player may load from).
    pub async fn session_recording(&self, id: &str, session: &str) -> Result<SessionRecording> {
        let (json, service) = self.kept_session(id, session).await?;
        let origin = self.service_origin(id, &service)?;
        Ok(SessionRecording { json, origin })
    }

    /// `GET …/sessions/{session}/pictures/{n}`: the `n`th picture a kept session's recording
    /// lists, as a note's are served ([`Engine::note_picture`]).
    pub async fn session_picture(self: &Arc<Self>, id: &str, session: &str, n: usize) -> Result<(String, Vec<u8>)> {
        let (json, service) = self.kept_session(id, session).await?;
        self.replay_picture(id, &service, json, n).await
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
