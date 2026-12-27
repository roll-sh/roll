//! Approval notifications (docs/secrets.md, "Protected environments and approvals"): when a change
//! request opens on an environment whose policy has a `notify_url`, its approvers hear about it.
//!
//! The notice is written to an outbox in the request's own transaction and delivered by the
//! sweeper (never inline from a request), with retries. Its body works as a Slack or Discord
//! incoming webhook (`text`, `content`) and carries the request's fields for anything else: key
//! names, never values.
//!
//! Rotation reminders use the same outbox: once a day, an environment with a `max_age_days` limit
//! and a notify URL hears which of its keys are older than that (names only).

use crate::health::Issue;
use crate::{Result, Secrets, Value, names};
use code_sql::{Conn, params};
use serde_json::{Value as Json, json};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notices (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    body TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    sent_at INTEGER,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS notices_due ON notices (sent_at, next_at);
";

/// Tries before a notice is given up on, and the waits between them.
const ATTEMPTS: i64 = 6;
const BACKOFF_MS: i64 = 60_000;

/// Queue a notice (inside a write).
#[allow(clippy::too_many_arguments)]
pub(crate) fn queue(c: &Conn<'_>, project: &str, env_id: &str, env: &str, request: &str, by: &str, message: &str, keys: &[String], link: Option<String>, now: i64) -> Result<()> {
    let shown: Vec<&String> = keys.iter().take(20).collect();
    let more = keys.len().saturating_sub(shown.len());
    let list = shown.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ") + &if more > 0 { format!(" and {more} more") } else { String::new() };
    let what = if message.is_empty() { String::new() } else { format!(": {message}") };
    let mut text = format!("roll secrets: {by} opened change request {request} on {env}{what} ({list}). It needs an approval.");
    if let Some(l) = &link {
        text.push_str(&format!(" Review: {l}"));
    }
    // A request's message and key names are the requester's words: no Slack markup (`<!channel>`,
    // links) and no Discord mentions.
    let slack = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body = json!({ "text": slack, "content": text, "allowed_mentions": { "parse": [] }, "project": project, "environment": env, "request": { "id": request, "by": by, "message": message, "keys": keys }, "link": link });
    queue_body(c, project, env_id, &body, now)
}

/// Queue a notice's body (inside a write): the sweeper delivers it to the environment's URL.
pub(crate) fn queue_body(c: &Conn<'_>, project: &str, env_id: &str, body: &Json, now: i64) -> Result<()> {
    c.execute(
        "INSERT INTO notices (id, project_id, env_id, body, attempts, next_at, sent_at, created_at) VALUES (?, ?, ?, ?, 0, ?, NULL, ?)",
        params![names::new_id("ntc", 16), project, env_id, body.to_string(), now, now],
    )?;
    Ok(())
}

/// A day: how often an environment hears its health.
const REMIND_EVERY_MS: i64 = 86_400_000;

impl Secrets {
    /// The sweeper: queue each due environment's daily notice of its health findings (one write
    /// each: the day is claimed and the notice queued together, so two nodes never both remind).
    /// Every finding there but `unread` and what says something about a value, since the channel's
    /// readers needn't be ones who may reveal it: `weak`, and a value that's also elsewhere
    /// (`Need::Sees`; an `exposed` certificate's key is listed). Returns how many were queued.
    pub(crate) fn sweep_reminders(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        type Due = (String, String, String, Option<i64>, bool);
        let due: Vec<Due> = self.db.read(|c| {
            c.query(
                &format!("SELECT id, project_id, slug, reminded_at, COALESCE(notify_set_by_session, 0) FROM environments WHERE notify_url IS NOT NULL AND forgotten_at IS NULL AND kind = 'standard' AND COALESCE(reminded_at, 0) <= ? AND {} LIMIT 100", crate::deleted::live("environments.project_id")),
                params![now - REMIND_EVERY_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? == 1)),
            )
        })?;
        let mut health: std::collections::HashMap<String, Vec<crate::health::Finding>> = Default::default();
        let mut queued = 0;
        for (env_id, project, slug, at, session) in due {
            if !health.contains_key(&project) {
                // A decoy's staleness as any key's (`exempt` false): nothing to learn by elimination.
                let found = self.findings(&project, &crate::Caller::operator(), false, false).unwrap_or_else(|e| {
                    tracing::warn!(%project, "a project's health for its reminders failed: {e}");
                    vec![]
                });
                health.insert(project.clone(), found);
            }
            // `decoy_used` only to a URL a session or the operator set (`tells_decoy`).
            let findings: Vec<&crate::health::Finding> = health[&project].iter().filter(|f| f.environment == slug && f.dismissed.is_none() && !matches!(f.issue, Issue::Weak | Issue::Unread) && (session || f.issue != Issue::DecoyUsed)).collect();
            let link = self.web_url.as_ref().map(|w| format!("{}/dashboard/projects/{project}/secrets?view=health", w.trim_end_matches('/')));
            let mut parts = vec![];
            for issue in [Issue::Leaked, Issue::Expired, Issue::Missing, Issue::Exposed, Issue::Public, Issue::Expiring, Issue::Stale] {
                let these: Vec<String> = findings.iter().filter(|f| f.issue == issue).map(|f| format!("{} ({}{})", f.key, shown(f), f.owner.as_ref().map(|o| format!("; ask {o}")).unwrap_or_default())).collect();
                if these.is_empty() {
                    continue;
                }
                let more = if these.len() > 10 { format!(" and {} more", these.len() - 10) } else { String::new() };
                let name = serde_json::to_value(issue).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                parts.push(format!("{} {name}: {}{more}", these.len(), these.into_iter().take(10).collect::<Vec<_>>().join(", ")));
            }
            let body = (!parts.is_empty()).then(|| {
                let mut text = format!("roll secrets: {slug} has {}.", parts.join("; "));
                if let Some(l) = &link {
                    text.push_str(&format!(" {l}"));
                }
                let list: Vec<Json> = findings.iter().map(|f| json!({ "issue": f.issue, "path": f.path, "key": f.key, "detail": shown(f) })).collect();
                json!({ "text": text, "content": text, "allowed_mentions": { "parse": [] }, "project": project, "environment": slug, "findings": list, "link": link })
            });
            // The day is claimed either way: health is worked out once a day per environment.
            queued += self.db.write(|c| {
                if c.execute("UPDATE environments SET reminded_at = ? WHERE id = ? AND COALESCE(reminded_at, 0) = ?", params![now, env_id, at.unwrap_or(0)])? != 1 {
                    return Ok::<_, crate::Error>(0);
                }
                let Some(body) = &body else { return Ok(0) };
                c.execute(
                    "INSERT INTO notices (id, project_id, env_id, body, attempts, next_at, sent_at, created_at) VALUES (?, ?, ?, ?, 0, ?, NULL, ?)",
                    params![names::new_id("ntc", 16), project, env_id, body.to_string(), now, now],
                )?;
                Ok(1)
            })?;
        }
        Ok(queued)
    }

    /// The sweeper: deliver due notices. Returns (sent, failed).
    pub(crate) fn sweep_notices(&self) -> Result<(usize, usize)> {
        let Some(deliver) = self.deliver.clone() else { return Ok((0, 0)) };
        let now = self.db.now_ms()?;
        // The environment's URL as it is now (sealed: a chat's incoming webhook URL is a credential);
        // none any more, and the notice is dropped.
        type Due = (String, String, String, Option<Vec<u8>>, String, i64, bool, Option<String>);
        let due: Vec<Due> = self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT n.id, n.project_id, n.env_id, e.notify_url, n.body, n.attempts, COALESCE(e.notify_set_by_session, 0), e.notify_by FROM notices n LEFT JOIN environments e ON e.id = n.env_id
                     WHERE n.sent_at IS NULL AND n.next_at <= ? AND n.attempts < ? AND {} LIMIT 50",
                    crate::deleted::live("n.project_id")
                ),
                params![now, ATTEMPTS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get::<_, i64>(6)? == 1, r.get(7)?)),
            )
        })?;
        let (mut sent, mut failed) = (0, 0);
        for (id, project, env_id, sealed, body, attempts, session, by) in due {
            let body: Json = serde_json::from_str(&body).unwrap_or(Json::Null);
            // Announced only while whoever set the URL may still manage the project (set before
            // members recorded who: as it was).
            let maker_ok = match &by {
                Some(by) => self.registration_reaches(by, &[(crate::access::Action::Admin, crate::access::Scope::whole(&project))])?,
                None => true,
            };
            // No URL any more, its setter gone, or a decoy's news for a URL a token set since it
            // was queued: dropped.
            let Some(sealed) = sealed.filter(|_| maker_ok && (session || !tells_decoy(&body))) else {
                self.db.write(|c| c.execute("DELETE FROM notices WHERE id = ?", [&id]))?;
                continue;
            };
            let url = match self.project(&project).and_then(|dek| dek.open(&notify_aad(&project, &env_id), &sealed).map_err(crate::Error::from)) {
                Ok(u) => u,
                Err(e) => {
                    tracing::warn!(notice = %id, "an approval notice's URL doesn't open: {e}");
                    continue;
                }
            };
            // The claim: push next_at out first, so another node skips it meanwhile.
            let hold = now + BACKOFF_MS * (attempts + 1);
            if self.db.write(|c| c.execute("UPDATE notices SET attempts = attempts + 1, next_at = ? WHERE id = ? AND attempts = ? AND sent_at IS NULL", params![hold, id, attempts]))? != 1 {
                continue;
            }
            match deliver.post(url.expose(), &id, &Value::default(), &body) {
                Ok(()) => {
                    sent += 1;
                    self.db.write(|c| c.execute("UPDATE notices SET sent_at = ? WHERE id = ?", params![now, id]))?;
                }
                Err(e) => {
                    failed += 1;
                    tracing::warn!(notice = %id, attempt = attempts + 1, "an approval notice failed: {e}");
                }
            }
        }
        // Delivered or given up on a week ago: gone.
        let old = now - 7 * 86_400_000;
        self.db.write(|c| c.execute("DELETE FROM notices WHERE created_at < ? AND (sent_at IS NOT NULL OR attempts >= ?)", params![old, ATTEMPTS]))?;
        Ok((sent, failed))
    }
}

/// Whether a notice says a decoy was used (its own alert, or a reminder's `decoy_used`): only for a
/// notify URL a session or the operator set (`notify_set_by_session`, [`Secrets::sees_decoys`]). A
/// token that set one would otherwise learn which keys are decoys from it.
fn tells_decoy(body: &Json) -> bool {
    body["alert"]["kind"] == "decoy_used" || body["findings"].as_array().is_some_and(|f| f.iter().any(|f| f["issue"] == "decoy_used"))
}

/// The associated data of an environment's sealed notify URL.
pub(crate) fn notify_aad(project: &str, env_id: &str) -> String {
    format!("roll-secrets:notify:{project}:{env_id}")
}


/// A finding's detail as a channel may see it: a `public` one says the framework, not what kind of
/// credential the value is (whoever reads the channel may not reveal it).
fn shown(f: &crate::health::Finding) -> String {
    if f.issue == Issue::Public { crate::strength::public_without_reveal(&f.detail) } else { f.detail.clone() }
}
