//! Email for a person's inbox (GitHub's notification emails): what writes their inbox's row
//! (`inbox::put`) also queues a mail, in the same transaction, when their setting wants that
//! reason. One mail per pull request or issue per window ([`Config::mail_window_ms`]): what
//! happens there meanwhile is that mail's. One node sends (`Code::singleton`), claiming each row
//! in a write first; before it goes the person must still read the repo. Mail goes only to the
//! person's own account address (rolld's [`Mailbox`], roll-accounts' `mail_user`): no caller names
//! an address. Every mail carries a one-click unsubscribe link (RFC 8058) signed for its person.
//!
//! [`Config::mail_window_ms`]: crate::Config::mail_window_ms

use crate::{Caller, Code, Error, Result};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{Conn, OptionalExtension, params};
use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::Sha256;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's email setting (`off`, `participating`, `all`); no row: participating.
CREATE TABLE IF NOT EXISTS mail_prefs (
    owner_id TEXT PRIMARY KEY,
    level TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
-- Mail waiting to go, one per person and pull request or issue: the reason it's sent for, who did
-- it and the comment, and how many things happened there since it was queued (`queued_at`, ms).
-- `version` moves with each; `claimed_until` is a sender's hold.
CREATE TABLE IF NOT EXISTS mail_queue (
    owner_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    actor TEXT NOT NULL,
    comment_id TEXT,
    events INTEGER NOT NULL,
    version INTEGER NOT NULL,
    queued_at INTEGER NOT NULL,
    claimed_until INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    PRIMARY KEY (owner_id, subject_kind, subject_id)
);
CREATE INDEX IF NOT EXISTS mail_queue_due ON mail_queue (queued_at);
-- The key unsubscribe links are signed with (hex), made once.
CREATE TABLE IF NOT EXISTS mail_keys (
    id TEXT PRIMARY KEY,
    key TEXT NOT NULL
);
"#;

/// Email to people, rolld's (roll-accounts' mailer, to each account's own address).
#[async_trait::async_trait]
pub trait Mailbox: Send + Sync {
    /// Whether mail goes out at all here.
    fn on(&self) -> bool;
    /// Mail the person whose roll code owner is `owner_id` at their own account's address, with
    /// `unsubscribe` as its one-click link (`List-Unsubscribe`, RFC 8058).
    async fn send(&self, owner_id: &str, subject: &str, text: &str, unsubscribe: &str) -> anyhow::Result<()>;
}

/// What reaches a person's email.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Off,
    /// What they take part in: mentions, review requests, assignments, replies, their own pull
    /// requests' outcomes (GitHub's "Participating").
    Participating,
    /// That, and what they subscribed to or watch (a release).
    All,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Off => "off",
            Level::Participating => "participating",
            Level::All => "all",
        }
    }

    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "off" => Some(Level::Off),
            "participating" => Some(Level::Participating),
            "all" => Some(Level::All),
            _ => None,
        }
    }

    fn wants(self, reason: &str) -> bool {
        match self {
            Level::Off => false,
            Level::Participating => !matches!(reason, "subscribed" | "released"),
            Level::All => true,
        }
    }
}

/// A person's level when they never chose one.
const DEFAULT: Level = Level::Participating;
/// The reasons a mail keeps once queued: a later reply doesn't turn "mentioned you" into "commented".
const STRONG: &str = "('mention', 'review_requested', 'assigned')";
const SINGLETON: &str = "code-mail";
const EVERY: Duration = Duration::from_secs(5);
/// Mails one pass sends at most.
const BATCH: i64 = 50;
/// How long a sender holds a row it claimed before another may try it.
const CLAIM_MS: i64 = 5 * 60_000;
/// Tries before a mail that keeps failing is dropped.
const MAX_ATTEMPTS: i64 = 5;
/// What waits when no mail goes out here, at most (it's dropped after).
const KEEP_MS: i64 = 86_400_000;

/// Queue the mail for an inbox row `inbox::put` just wrote, in its write: when `to`'s setting
/// wants `reason`. One row per person and subject: a second event there counts on the first.
#[allow(clippy::too_many_arguments)]
pub(crate) fn queue(c: &Conn<'_>, to: &str, reason: &str, kind: &str, subject: &str, repo: &str, actor: &str, comment: Option<&str>) -> code_sql::Result<()> {
    let level = c.query("SELECT level FROM mail_prefs WHERE owner_id = ?", [to], |r| r.get::<_, String>(0))?.into_iter().next().and_then(|l| Level::parse(&l)).unwrap_or(DEFAULT);
    if !level.wants(reason) {
        return Ok(());
    }
    c.execute(
        &format!(
            "INSERT INTO mail_queue (owner_id, subject_kind, subject_id, repo_id, reason, actor, comment_id, events, version, queued_at, claimed_until, attempts) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 1, 1, ?, 0, 0) ON CONFLICT (owner_id, subject_kind, subject_id) DO UPDATE SET \
             reason = CASE WHEN mail_queue.reason IN {STRONG} THEN mail_queue.reason ELSE excluded.reason END, \
             actor = CASE WHEN mail_queue.reason IN {STRONG} THEN mail_queue.actor ELSE excluded.actor END, \
             comment_id = CASE WHEN mail_queue.reason IN {STRONG} THEN mail_queue.comment_id ELSE COALESCE(excluded.comment_id, mail_queue.comment_id) END, \
             events = mail_queue.events + 1, version = mail_queue.version + 1"
        ),
        params![to, kind, subject, repo, reason, actor, comment, code_store::now_ms()],
    )?;
    Ok(())
}

/// The sender: every few seconds, on the one node that runs it.
pub(crate) fn start(code: &Arc<Code>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let weak = Arc::downgrade(code);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(EVERY).await;
            let Some(code) = weak.upgrade() else { return };
            if code.singleton(SINGLETON)
                && let Err(e) = code.send_mail().await
            {
                tracing::warn!(error = %e, "sending people's email");
            }
        }
    });
}

struct Queued {
    owner: String,
    kind: String,
    subject: String,
    repo: String,
    reason: String,
    actor: String,
    comment: Option<String>,
    events: i64,
    version: i64,
    attempts: i64,
}

/// One mail, ready to go.
pub struct Mail {
    pub subject: String,
    pub text: String,
    pub unsubscribe: String,
}

impl Code {
    /// One pass of the sender: the mails whose window ended, each claimed, checked and sent.
    /// Returns how many went. With no mailbox here, what waits past a day is dropped.
    pub async fn send_mail(&self) -> Result<usize> {
        let now = code_store::now_ms();
        let Some(mailbox) = self.mailbox.get().filter(|m| m.on()).cloned() else {
            self.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM mail_queue WHERE queued_at < ?", [now - KEEP_MS])?))?;
            return Ok(0);
        };
        let due = now - self.config.mail_window_ms;
        let claimed: Vec<Queued> = self.db.sql().write(|c| {
            let rows = c.query(
                "SELECT owner_id, subject_kind, subject_id, repo_id, reason, actor, comment_id, events, version, attempts FROM mail_queue \
                 WHERE queued_at <= ? AND claimed_until < ? ORDER BY queued_at LIMIT ?",
                params![due, now, BATCH],
                |r| {
                    Ok(Queued {
                        owner: r.get(0)?,
                        kind: r.get(1)?,
                        subject: r.get(2)?,
                        repo: r.get(3)?,
                        reason: r.get(4)?,
                        actor: r.get(5)?,
                        comment: r.get(6)?,
                        events: r.get(7)?,
                        version: r.get(8)?,
                        attempts: r.get(9)?,
                    })
                },
            )?;
            for q in &rows {
                c.execute(
                    "UPDATE mail_queue SET claimed_until = ?, attempts = attempts + 1 WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?",
                    params![now + CLAIM_MS, q.owner, q.kind, q.subject],
                )?;
            }
            Ok::<_, Error>(rows)
        })?;
        let mut sent = 0;
        for q in claimed {
            // One row that can't be read (a database hiccup) is tried again; the rest go on.
            let went = match self.mail_for(&q) {
                Ok(Some(m)) => mailbox.send(&q.owner, &m.subject, &m.text, &m.unsubscribe).await.map(|()| true),
                // Nothing to tell any more (the repo or the subject gone, no longer theirs to read,
                // or their setting doesn't want it now).
                Ok(None) => Ok(false),
                Err(e) => Err(anyhow::anyhow!("{e}")),
            };
            match went {
                Ok(went) => {
                    sent += usize::from(went);
                    self.db.sql().write(|c| {
                        let gone = c.execute(
                            "DELETE FROM mail_queue WHERE owner_id = ? AND subject_kind = ? AND subject_id = ? AND version = ?",
                            params![q.owner, q.kind, q.subject, q.version],
                        )?;
                        // More happened while it went: that waits for a window of its own.
                        if gone == 0 {
                            c.execute(
                                "UPDATE mail_queue SET events = CASE WHEN events > ? THEN events - ? ELSE 1 END, queued_at = ?, claimed_until = 0, attempts = 0 \
                                 WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?",
                                params![q.events, q.events, code_store::now_ms(), q.owner, q.kind, q.subject],
                            )?;
                        }
                        Ok::<_, Error>(())
                    })?;
                }
                Err(_) if q.attempts + 1 >= MAX_ATTEMPTS => {
                    tracing::warn!(owner = %q.owner, "a mail kept failing; dropped");
                    self.db.sql().write(|c| {
                        Ok::<_, Error>(c.execute("DELETE FROM mail_queue WHERE owner_id = ? AND subject_kind = ? AND subject_id = ?", params![q.owner, q.kind, q.subject])?)
                    })?;
                }
                // Tried again once its hold ends (the error can name the address: not logged).
                Err(_) => tracing::warn!(owner = %q.owner, attempt = q.attempts + 1, "a mail didn't go"),
            }
        }
        Ok(sent)
    }

    /// The mail for a queued row, as it reads now; none when there's nothing to tell (the person,
    /// the repo or the subject gone, or the repo no longer theirs to read).
    fn mail_for(&self, q: &Queued) -> Result<Option<Mail>> {
        let Some(person) = self.person_caller(&q.owner)? else { return Ok(None) };
        // Their setting as it is now (lowered since it was queued: not sent).
        if !self.level_of(&q.owner)?.wants(&q.reason) {
            return Ok(None);
        }
        let Some(r) = self.db.repo_by_id(&q.repo)? else { return Ok(None) };
        if !Code::can_read(&person, &r) {
            return Ok(None);
        }
        let repo = r.full_name();
        let web = self.config.web_url.trim_end_matches('/');
        // A watcher's row with no comment says how the subject stands: opened, landed or closed.
        let mut state = String::new();
        let (noun, mark, title, link) = match q.kind.as_str() {
            "release" => {
                let Some((tag, name)) = self
                    .db
                    .sql()
                    .query_row("SELECT tag, name FROM releases WHERE id = ? AND draft = 0", [q.subject.as_str()], |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?)))
                    .optional()?
                else {
                    return Ok(None);
                };
                let link = format!("{web}/{repo}/releases/tag/{}", tag.split('/').map(urlencoding).collect::<Vec<_>>().join("/"));
                ("release", tag.clone(), if name.is_empty() { tag } else { name }, link)
            }
            kind => {
                let (sql, noun, path) = if kind == "work" {
                    ("SELECT number, title, state FROM work_items WHERE id = ?", "issue", "work")
                } else {
                    ("SELECT number, title, state FROM changes WHERE id = ?", "pull request", "changes")
                };
                let Some((number, title, now)) =
                    self.db.sql().query_row(sql, [q.subject.as_str()], |x| Ok((x.get::<_, i64>(0)?, x.get::<_, String>(1)?, x.get::<_, String>(2)?))).optional()?
                else {
                    return Ok(None);
                };
                state = now;
                (noun, format!("#{number}"), title, format!("{web}/{repo}/{path}/{number}"))
            }
        };
        // No space known here: a person's own bot is "@ana's bot" (§4.7).
        let actor = crate::bots::comments::author_json(self, &q.actor, None);
        let who = match actor["kind"].as_str() {
            Some("bot") if actor["via"].is_string() => format!("@{}'s bot", actor["via"].as_str().unwrap_or_default()),
            Some("bot") => format!("@{}", actor["handle"].as_str().filter(|h| !h.is_empty()).unwrap_or("a bot")),
            _ => actor["name"].as_str().unwrap_or("someone").to_string(),
        };
        let what = format!("{noun} {mark} in {repo}");
        let (line, because) = match q.reason.as_str() {
            "mention" => (format!("{who} mentioned you in {what}"), "you were mentioned"),
            "review_requested" => (format!("{who} asked for your review on {what}"), "your review was asked for"),
            "assigned" => (format!("{who} assigned you {what}"), "it was assigned to you"),
            "reply" => (format!("{who} commented on {what}"), "you took part in it"),
            "reviewed" => (format!("{who} reviewed {what}"), "you opened it"),
            "landed" => (format!("{what} landed"), "you opened it"),
            "closed" => (format!("{who} closed {what}"), "you opened it"),
            "failed" => (format!("A check failed on {what}"), "you opened it"),
            "auto_land" => (format!("Auto-land on {what}: it landed, or went off"), "you turned auto-land on"),
            "released" => (format!("{who} published {what}"), "you watch its releases"),
            _ if q.comment.is_some() => (format!("{who} commented on {what}"), "you're subscribed to it"),
            _ => match state.as_str() {
                "landed" => (format!("{what} landed"), "you're subscribed to it"),
                "closed" | "done" => (format!("{who} closed {what}"), "you're subscribed to it"),
                _ => (format!("{who} opened {what}"), "you watch its repo"),
            },
        };
        let mut text = format!("{line}: {title}\n");
        if q.events > 1 {
            text.push_str(&format!("({} more since)\n", q.events - 1));
        }
        if let Some(id) = &q.comment
            && let Some(said) = crate::bots::comments::excerpt(self, &r, id)?
            && let Some(words) = said["text"].as_str()
        {
            text.push('\n');
            for l in words.lines() {
                text.push_str("> ");
                text.push_str(l);
                text.push('\n');
            }
        }
        let unsubscribe = self.unsubscribe_link(&q.owner)?;
        text.push_str(&format!(
            "\n{link}\n\n--\nroll: keep the code rolling\nYou get this because {because}. Choose what reaches your email: {web}/dashboard/inbox\nStop roll code's email: {unsubscribe}\n"
        ));
        // One line, as a header must be.
        let subject: String = format!("[{repo}] {title} ({mark})").chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
        Ok(Some(Mail { subject, text, unsubscribe }))
    }

    /// The key unsubscribe links are signed with, made the first time.
    fn unsubscribe_key(&self) -> Result<Vec<u8>> {
        let read = |c: &Conn<'_>| c.query("SELECT key FROM mail_keys WHERE id = 'unsubscribe'", (), |r| r.get::<_, String>(0)).map(|v| v.into_iter().next());
        let kept: Option<String> = self.db.sql().query("SELECT key FROM mail_keys WHERE id = 'unsubscribe'", (), |r| r.get(0))?.into_iter().next();
        if let Some(k) = kept {
            return hex::decode(k).map_err(|e| Error::Internal(e.into()));
        }
        let fresh = hex::encode(roll_crypto::random_array::<32>());
        let k = self.db.sql().write(|c| {
            c.execute("INSERT INTO mail_keys (id, key) VALUES ('unsubscribe', ?) ON CONFLICT (id) DO NOTHING", [fresh.as_str()])?;
            Ok::<_, Error>(read(c)?.unwrap_or_default())
        })?;
        hex::decode(k).map_err(|e| Error::Internal(e.into()))
    }

    fn unsubscribe_mac(&self, owner: &str) -> Result<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.unsubscribe_key()?).map_err(|e| Error::Internal(anyhow::anyhow!("{e}")))?;
        mac.update(b"roll-code-unsubscribe\n");
        mac.update(owner.as_bytes());
        Ok(mac)
    }

    /// A person's one-click unsubscribe link: `?t=<owner>.<signature>`.
    fn unsubscribe_link(&self, owner: &str) -> Result<String> {
        let sig = hex::encode(self.unsubscribe_mac(owner)?.finalize().into_bytes());
        Ok(format!("{}/v1/code/email/unsubscribe?t={owner}.{sig}", self.config.api_url.trim_end_matches('/')))
    }

    /// The person an unsubscribe token was signed for; none for one roll didn't make.
    fn unsubscriber(&self, token: &str) -> Result<Option<String>> {
        let Some((owner, sig)) = token.split_once('.') else { return Ok(None) };
        if owner.len() > 64 || !owner.starts_with("own_") {
            return Ok(None);
        }
        let Ok(sig) = hex::decode(sig) else { return Ok(None) };
        Ok(self.unsubscribe_mac(owner)?.verify_slice(&sig).is_ok().then(|| owner.to_string()))
    }

    fn set_level(&self, owner: &str, level: Level) -> Result<()> {
        self.db.sql().write(|c| {
            c.execute(
                "INSERT INTO mail_prefs (owner_id, level, updated_at) VALUES (?, ?, ?) ON CONFLICT (owner_id) DO UPDATE SET level = excluded.level, updated_at = excluded.updated_at",
                params![owner, level.as_str(), code_store::now_ms()],
            )?;
            // Off: what waits for them doesn't go either.
            if level == Level::Off {
                c.execute("DELETE FROM mail_queue WHERE owner_id = ?", [owner])?;
            }
            Ok::<_, Error>(())
        })
    }

    fn level_of(&self, owner: &str) -> Result<Level> {
        let got: Option<String> = self.db.sql().query_row("SELECT level FROM mail_prefs WHERE owner_id = ?", [owner], |r| r.get(0)).optional()?;
        Ok(got.as_deref().and_then(Level::parse).unwrap_or(DEFAULT))
    }
}

/// A URL path segment, percent-encoded.
fn urlencoding(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/me/email", get(my_level).put(set_my_level))
        // A mail's one-click link: no session (a mail program POSTs it); its signed token is the
        // credential.
        .route("/v1/code/email/unsubscribe", get(unsubscribe_page).post(unsubscribe))
}

/// `GET /v1/code/me/email` → `{level, available}`: the caller's email setting, and whether mail
/// goes out here at all. Anyone who isn't a person has none (`off`).
async fn my_level(State(code): S, caller: Caller) -> Result<Json<Value>> {
    let available = code.mailbox.get().is_some_and(|m| m.on());
    let level = match crate::inbox::person(&code, &caller)? {
        Some(me) => code.level_of(&me)?,
        None => Level::Off,
    };
    Ok(Json(json!({ "level": level.as_str(), "available": available })))
}

#[derive(Deserialize)]
struct SetLevel {
    level: String,
}

/// `PUT /v1/code/me/email {level}`: a person's own (`not_a_person` for anyone else).
async fn set_my_level(State(code): S, caller: Caller, crate::api::Body(b): crate::api::Body) -> Result<Json<Value>> {
    let Some(me) = crate::inbox::person(&code, &caller)? else {
        return Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::EMAIL.into()));
    };
    let b: SetLevel = serde_json::from_value(b).map_err(|e| Error::Invalid(e.to_string()))?;
    let level = Level::parse(&b.level).ok_or_else(|| Error::Invalid("level is off, participating or all".into()))?;
    code.set_level(&me, level)?;
    Ok(Json(json!({ "level": level.as_str(), "available": code.mailbox.get().is_some_and(|m| m.on()) })))
}

#[derive(Deserialize)]
struct Token {
    #[serde(default)]
    t: String,
}

/// `GET /v1/code/email/unsubscribe?t=`: what the link does, and a button to do it. A GET never
/// acts (a mail program's link checker opens links).
async fn unsubscribe_page(State(code): S, Query(q): Query<Token>) -> Result<Response> {
    if code.unsubscriber(&q.t)?.is_none() {
        return Ok(bad_link());
    }
    Ok(page(StatusCode::OK, "Stop roll code's email?", "Pull requests and issues won't reach your email. Your inbox in roll keeps everything, and its settings turn email back on.", Some(&q.t)))
}

/// `POST /v1/code/email/unsubscribe?t=` (RFC 8058's one click, or the page's button): the link's
/// person gets no more of roll code's email.
async fn unsubscribe(State(code): S, Query(q): Query<Token>) -> Result<Response> {
    let Some(owner) = code.unsubscriber(&q.t)? else { return Ok(bad_link()) };
    code.set_level(&owner, Level::Off)?;
    Ok(page(StatusCode::OK, "You're unsubscribed", "roll code's email won't reach you. Your inbox in roll keeps everything, and its settings turn email back on.", None))
}

fn bad_link() -> Response {
    page(StatusCode::BAD_REQUEST, "This link doesn't work", "It isn't one roll made. Your inbox's settings in roll change what reaches your email.", None)
}

/// A small page of its own (no dashboard, no session), every value escaped.
fn page(status: StatusCode, heading: &str, lead: &str, form: Option<&str>) -> Response {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let form = form.map_or(String::new(), |t| format!("<form method=\"post\" action=\"?t={}\"><button type=\"submit\">Unsubscribe</button></form>", esc(t)));
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\"><title>roll</title>\
         <style>body{{margin:0;font:14px/1.6 -apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif;background:#000;color:#ededed}}main{{max-width:420px;margin:12vh auto;padding:0 16px}}h1{{font-size:20px;font-weight:600;letter-spacing:-0.04em;margin:0 0 8px}}p{{color:#a1a1a1;margin:0 0 20px}}button{{font:inherit;background:#ededed;color:#000;border:0;border-radius:8px;padding:9px 16px;cursor:pointer}}\
         @media (prefers-color-scheme:light){{body{{background:#fff;color:#0a0a0a}}p{{color:#525252}}button{{background:#0a0a0a;color:#fff}}}}</style></head>\
         <body><main><h1>{}</h1><p>{}</p>{form}</main></body></html>",
        esc(heading),
        esc(lead)
    );
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], body).into_response()
}
