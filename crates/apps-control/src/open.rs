//! What somebody has open in roll apps (a shell, a command, a tunnel, a dashboard terminal, a followed
//! log) and why it ends when it isn't theirs any more. Whether it still is, the gate asks
//! (`roll_auth::stay`, docs/permissions.md, "What's open asks again"); here's what's said of it: to
//! whoever has it open, and in the service's audit log.

use crate::Apps;
use crate::logs::{LogLine, Stream};
use axum::extract::ws::{Message, WebSocket};
use futures::SinkExt;
use futures::stream::SplitSink;
use roll_auth::stay::{NOT_ANY_MORE, Stay, UNSURE};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio_util::sync::{CancellationToken, DropGuard};

/// The end of something open: the service's own, its person's cut-off, or the gate's no.
pub struct End {
    pub at: CancellationToken,
    /// The service's own.
    gone: CancellationToken,
    why: Arc<OnceLock<&'static str>>,
    _hold: Option<crate::cut_off::PersonHold>,
    /// What waits for the gate's no goes with it.
    _waits: DropGuard,
}

impl End {
    /// Ends with `at`, which is of its own: `gone`, `hold`'s person cut off and `stay`'s end
    /// cancel it.
    fn new(at: CancellationToken, gone: CancellationToken, hold: Option<crate::cut_off::PersonHold>, stay: Option<Stay>) -> End {
        let (why, waits) = (Arc::new(OnceLock::new()), CancellationToken::new());
        if let Some(stay) = stay {
            let (at, why, waits) = (at.clone(), why.clone(), waits.clone());
            tokio::spawn(async move {
                tokio::select! {
                    said = stay.ended() => {
                        let _ = why.set(said);
                        at.cancel();
                    }
                    _ = waits.cancelled() => {}
                }
            });
        }
        End { at, gone, why, _hold: hold, _waits: waits.drop_guard() }
    }

    /// Why it ended, for whoever is looking, when that's about their access.
    pub fn why(&self) -> Option<&'static str> {
        // Cut off: their person's hold ended it, before the gate was asked.
        self.why.get().copied().or_else(|| (self.at.is_cancelled() && !self.gone.is_cancelled()).then_some(NOT_ANY_MORE))
    }

    /// It's over, and whoever has stopped reading had their time to be told so.
    pub(crate) async fn past(&self) {
        self.at.cancelled().await;
        tokio::time::sleep(SAID_WITHIN).await;
    }

    /// What's said last by one that ended by itself. Its client may still be reading what came
    /// before, so it has as long as a quiet one, unless it's over meanwhile.
    pub(crate) async fn last(&self, said: impl Future<Output = Result<(), axum::Error>>) {
        tokio::select! {
            _ = tokio::time::timeout(crate::shell::IDLE, said) => {}
            _ = self.past() => {}
        }
    }
}

/// How long somebody who has stopped reading is waited for, to be told why it ends.
const SAID_WITHIN: Duration = Duration::from_secs(5);

/// The last of a socket: `words` as its kind says it, and `why` in its close.
pub(crate) async fn say(tx: &mut SplitSink<WebSocket, Message>, words: Option<String>, why: &str) {
    let said = async {
        for m in words.map(|w| Message::Text(w.into())).into_iter().chain([Message::Close(Some(closing(why)))]) {
            if tx.send(m).await.is_err() {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(SAID_WITHIN, said).await;
}

/// `why` is short enough for a close frame.
fn closing(why: &str) -> axum::extract::ws::CloseFrame {
    axum::extract::ws::CloseFrame { code: axum::extract::ws::close_code::POLICY, reason: why.into() }
}

/// What it is, for the audit log. None: a page's news, which nobody works in.
fn kind(route: &str) -> Option<&'static str> {
    Some(match route.rsplit('/').next()? {
        "shell" => "shell",
        "exec" => "command",
        "tunnel" => "tunnel",
        "screen" => "terminal",
        "logs" => "log",
        _ => return None,
    })
}

/// How an event stream at `route` says that it's over and why, so its reader doesn't take the close
/// for a drop and ask for it again: a log's last line and its `end`, a terminal's `closed`. Where
/// only nobody could say, they may ask again, and the gate decides.
pub fn last_words(route: &str, why: &str) -> Option<String> {
    let again = why == UNSURE;
    // Whatever was cut in the middle ends first.
    match kind(route)? {
        "log" => {
            let line = LogLine { t: code_sql::now_ms(), stream: Stream::System, instance: None, deployment: None, text: why.into(), level: None, trace: None };
            let end = if again { "" } else { "event: end\ndata: end\n\n" };
            Some(format!("\n\ndata: {}\n\n{end}", serde_json::to_string(&line).expect("JSON")))
        }
        "terminal" if !again => Some(format!("\n\nevent: closed\ndata: {why}\n\n")),
        _ => None,
    }
}

impl Apps {
    /// The end of something the request with `ext` opened: `gone` (the service's own), its person's
    /// cut-off, or the gate's no, whichever comes first. `asked` is when the request came in
    /// ([`crate::cut_off::asked_at`]), not when its target was found: a wake can take minutes, and
    /// a cut-off in between must still end it.
    pub(crate) fn end_for(&self, ext: &axum::http::Extensions, person: Option<&str>, gone: CancellationToken, asked: i64) -> End {
        // Of its own: `gone` ends everything that's open to the service.
        let at = gone.child_token();
        let hold = person.map(|p| self.hold_person(p, asked, at.clone()));
        End::new(at, gone, hold, ext.get::<Stay>().cloned())
    }

    /// `who`'s access to what's open at `path` ended, and so does that: once in the service's audit
    /// log, never what ran in it. Not a followed log: a tab left open when somebody signs out.
    pub async fn access_ended(self: &Arc<Self>, route: &str, path: &str, who: String) {
        let segments: Vec<&str> = path.split('?').next().unwrap_or(path).split('/').collect();
        let (Some(kind), ["", "v1", "apps", "services", id, "environments", env, ..]) = (kind(route).filter(|k| *k != "log"), segments.as_slice()) else { return };
        self.audit("access.ended", id, env, Some(who), json!({ "what": kind })).await;
    }
}
