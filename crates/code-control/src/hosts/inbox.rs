//! Hosts' webhook deliveries, durable until handled (the shape of GitHub's `github_inbox`, one
//! part per delivery: the route names the repo).
//!
//! `POST /v1/code/hosts/hooks/{repo}` verifies a delivery with that repo's sealed secret (every
//! header goes to the host's `verify`: Azure DevOps signs with HTTP Basic), drops one about
//! another repository (a host's "test" button), then records it by the host's delivery id in
//! one transaction (`host_deliveries`, `host_inbox`) before anything runs, so a delivery sent
//! twice is handled once and an acknowledged one is never lost:
//!
//! - **Handled in time** on this node (the repo's owner): the row goes; the host gets 200.
//! - **Not the owner here, too slow, or failed**: the row stays and the host gets 202. The owner
//!   handles it (when it's woken, takes the repo, and every few seconds); a failure is retried
//!   with backoff, at most [`MAX_ATTEMPTS`] times.
//!
//! Each attempt holds a claim on its row (`next_at` a claim's length ahead on the database's
//! clock, a compare-and-swap), renewed while it runs, so two nodes never handle one delivery at
//! once. Handling is at-least-once and idempotent: upserts keyed by the host's numbers.

use super::{connections, remote_of, sync};
use crate::{Code, Error, Result, new_id};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use code_forge::Headers;
use code_sql::{OptionalExtension, params};
use std::sync::Arc;
use std::time::Duration;

/// How long one attempt holds a delivery (renewed while it runs).
const CLAIM_MS: i64 = 30_000;
/// Attempts before a delivery is given up (`failed`, kept for the record).
const MAX_ATTEMPTS: i64 = 8;
/// First retry delay, then ×4 per attempt (at most an hour).
const RETRY_BASE_MS: i64 = 2_000;
/// How often an owner looks for due deliveries of its repos.
const POLL: Duration = code_sql::Worker::SAFETY;

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers.iter().filter_map(|(k, v)| v.to_str().ok().map(|v| (k.as_str().to_string(), v.to_string()))).collect()
}

/// How long a delivery given up on is kept (for the record), and its de-duplication row.
const FAILED_KEEP_MS: i64 = 7 * 24 * 3600 * 1000;
const DELIVERED_KEEP_S: i64 = 30 * 24 * 3600;
/// How often to sweep what's past keeping.
const SWEEP_EVERY: Duration = Duration::from_secs(600);

/// `POST /v1/code/hosts/hooks/{repo}`.
pub async fn webhook(code: Arc<Code>, repo_id: String, req: Request) -> Result<StatusCode> {
    // A repo that has no hook answers as one does whose secret is another.
    let refused = || Error::Unauthorized;
    let r = code.db.repo_by_id(&repo_id)?.ok_or_else(refused)?;
    let remote = remote_of(&r).filter(|rm| rm.connected).ok_or_else(refused)?;
    let secret = connections::hook_secret_kept(&code, &r.id)?.ok_or_else(refused)?;
    let pairs = header_pairs(req.headers());
    let h = Headers(&pairs);
    let connector = code.host_connector();
    connector.verify_headers(remote.kind, &h, &secret).map_err(|_| refused())?;
    let body = code.intake.read(req).await?;
    connector.verify(remote.kind, &h, &body.bytes, &secret).map_err(|_| refused())?;
    let body = code.intake.verified(body).await?;
    if let (Some(said), Some(ours)) = (code_forge::delivery_repository(remote.kind, &h, &body), &remote.id)
        && &said != ours
    {
        // Verified, but about another repository: a host's sample, or a reused hook.
        return Ok(StatusCode::OK);
    }
    let delivery = code_forge::delivery_id(remote.kind, &h, &body);
    // Only what reading it takes: never the secret a host authenticates with (GitLab's
    // `X-Gitlab-Token`, Azure's `Authorization`), nor anything else the request carried.
    let keep = code_forge::kept_headers(remote.kind);
    let kept: Vec<&(String, String)> = pairs.iter().filter(|(k, _)| keep.iter().any(|w| w.eq_ignore_ascii_case(k))).collect();
    let headers_json = serde_json::to_string(&kept).unwrap_or_else(|_| "[]".into());
    let payload = String::from_utf8_lossy(&body).into_owned();
    drop(body);
    let now = code.db.sql().now_ms()?;
    let until = now + CLAIM_MS;
    let id = code.db.write(|c| {
        if c.execute("INSERT OR IGNORE INTO host_deliveries (repo_id, id, at) VALUES (?, ?, ?)", params![r.id, delivery, crate::db::now()])? == 0 {
            return Ok(None);
        }
        let id = new_id("hdi");
        c.wake("roll_host_inbox");
        c.execute(
            "INSERT INTO host_inbox (id, repo_id, headers, payload, state, attempts, next_at, created_at) VALUES (?, ?, ?, ?, 'pending', 0, ?, ?)",
            params![id, r.id, headers_json, payload, until, now],
        )?;
        Ok(Some(id))
    })?;
    // Delivered before: already handled or on its way.
    let Some(id) = id else { return Ok(StatusCode::OK) };
    if !code.owns_repo(&r.id) {
        // Due now, for the owner.
        code.db.sql().execute_waking("roll_host_inbox", "UPDATE host_inbox SET next_at = 0 WHERE id = ? AND next_at = ?", params![id, until])?;
        code.kick_owner(&r.id);
        return Ok(StatusCode::ACCEPTED);
    }
    let budget = code.hosts.opts().webhook_budget;
    let task = tokio::spawn({
        let (code, repo, id) = (code.clone(), r.id.clone(), id.clone());
        async move { process(&code, &repo, &id, until).await }
    });
    match tokio::time::timeout(budget, task).await {
        Ok(Ok(Ok(true))) => Ok(StatusCode::OK),
        // The repo's import isn't done: kept, due, and handled once it is.
        Ok(Ok(Ok(false))) => {
            code.db.sql().execute_waking("roll_host_inbox", "UPDATE host_inbox SET next_at = 0 WHERE id = ? AND state = 'pending' AND next_at = ?", params![id, until])?;
            Ok(StatusCode::ACCEPTED)
        }
        // Kept, and retried here with backoff: the host needn't send it again.
        Ok(Ok(Err(e))) => {
            tracing::warn!(repo = %r.full_name(), error = %e, "a host's delivery failed; it will be retried");
            Ok(StatusCode::ACCEPTED)
        }
        Ok(Err(e)) => Err(Error::Internal(e.into())),
        // Still running: it finishes in the background.
        Err(_) => Ok(StatusCode::ACCEPTED),
    }
}

/// On the repo's owner: handle delivery `id` if it's still `expected` (its claim when it was
/// recorded, or the `next_at` it was due at). `Ok(true)` if it's done, or someone else has it;
/// `Ok(false)` while the repo's import isn't done (the delivery waits for it, untouched: the
/// import ends by handling what's due).
pub(crate) async fn process(code: &Arc<Code>, repo_id: &str, id: &str, expected: i64) -> Result<bool> {
    let lock = code.hosts.lock(repo_id);
    let _one = lock.lock().await;
    if code.db.repo_by_id(repo_id)?.is_some_and(|r| r.import.as_ref().and_then(|i| i["state"].as_str()) != Some("done")) {
        return Ok(false);
    }
    let now = code.db.sql().now_ms()?;
    let mut until = now + CLAIM_MS;
    let row: Option<(String, String, i64)> = code.db.write(|c| {
        let n = c.execute(
            "UPDATE host_inbox SET next_at = ?, attempts = attempts + 1 WHERE id = ? AND repo_id = ? AND state = 'pending' AND next_at = ?",
            params![until, id, repo_id, expected],
        )?;
        if n == 0 {
            return Ok(None);
        }
        c.query_row("SELECT headers, payload, attempts FROM host_inbox WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()
    })?;
    let Some((headers, payload, attempts)) = row else { return Ok(true) };
    let work = async {
        let r = code.repo_by_id(repo_id)?;
        let Some(remote) = remote_of(&r).filter(|rm| rm.connected) else { return Ok(()) };
        let pairs: Vec<(String, String)> = serde_json::from_str(&headers).unwrap_or_default();
        let events = code.host_connector().parse(remote.kind, &Headers(&pairs), payload.as_bytes()).map_err(|e| Error::Invalid(e.to_string()))?;
        sync::handle(code, &r, events).await
    };
    let mut work = std::pin::pin!(work);
    let mut renew = tokio::time::interval(Duration::from_millis((CLAIM_MS / 3) as u64));
    renew.tick().await;
    let result = loop {
        tokio::select! {
            r = &mut work => break r,
            _ = renew.tick() => {
                let next = code.db.sql().now_ms().unwrap_or(until) + CLAIM_MS;
                if let Ok(1) = code.db.sql().execute("UPDATE host_inbox SET next_at = ? WHERE id = ? AND state = 'pending' AND next_at = ?", params![next, id, until]) {
                    until = next;
                }
            }
        }
    };
    let now = code.db.sql().now_ms().unwrap_or(now);
    match result {
        Ok(()) => {
            code.db.sql().execute("DELETE FROM host_inbox WHERE id = ? AND next_at = ?", params![id, until])?;
            Ok(true)
        }
        Err(e) => {
            let msg = e.to_string();
            let (state, next) = if attempts >= MAX_ATTEMPTS {
                tracing::warn!(repo = %repo_id, attempts, error = %msg, "giving up on a host's delivery");
                ("failed", i64::MAX / 2)
            } else {
                ("pending", now + RETRY_BASE_MS.saturating_mul(4i64.saturating_pow((attempts - 1).max(0) as u32)).min(3_600_000))
            };
            code.db.sql().execute_waking("roll_host_inbox", "UPDATE host_inbox SET state = ?, next_at = ?, error = ? WHERE id = ? AND next_at = ?", params![state, next, msg, id, until])?;
            Err(e)
        }
    }
}

/// Deliveries given up on, past keeping, and de-duplication rows older than any host retries.
fn sweep(code: &Code, now_ms: i64) -> Result<()> {
    code.db.write(|c| {
        c.execute("DELETE FROM host_inbox WHERE state = 'failed' AND created_at < ?", [now_ms - FAILED_KEEP_MS])?;
        c.execute("DELETE FROM host_deliveries WHERE at < ?", [crate::db::now() - DELIVERED_KEEP_S])?;
        Ok(())
    })?;
    Ok(())
}

/// Handle every due delivery of a repo, oldest first (on its owner).
pub(crate) async fn process_due(code: &Arc<Code>, repo_id: &str) {
    if !code.owns_repo(repo_id) {
        return;
    }
    let Ok(now) = code.db.sql().now_ms() else { return };
    let due: Vec<(String, i64)> = match code.db.sql().query(
        "SELECT id, next_at FROM host_inbox WHERE repo_id = ? AND state = 'pending' AND next_at <= ? ORDER BY created_at, id LIMIT 100",
        params![repo_id, now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ) {
        Ok(d) => d,
        Err(e) => return tracing::warn!(repo = %repo_id, error = %e, "reading a host's deliveries"),
    };
    for (id, next_at) in due {
        if !code.owns_repo(repo_id) {
            return;
        }
        if let Err(e) = process(code, repo_id, &id, next_at).await {
            tracing::warn!(repo = %repo_id, error = %e, "a host's delivery failed; it will be retried");
        }
    }
}

/// On notification, at the next deadline, and periodically: the due deliveries of the repos this node owns (retries, a node that died
/// holding a claim, deliveries another node received), and owners woken for host deliveries due
/// on repos nobody here owns.
pub(super) fn start_poll(code: &Arc<Code>) {
    let me = Arc::downgrade(code);
    let mut work = code.db.sql().worker("roll_host_inbox");
    tokio::spawn(async move {
        let mut delay = Duration::ZERO;
        let mut swept = std::time::Instant::now();
        loop {
            work.wait(delay).await;
            delay = Duration::from_secs(1);
            let Some(code) = me.upgrade() else { return };
            let Ok(now) = code.db.sql().now_ms() else { continue };
            if swept.elapsed() >= SWEEP_EVERY && code.singleton("host-inbox-cleanup") {
                swept = std::time::Instant::now();
                if let Err(e) = sweep(&code, now) {
                    tracing::warn!(error = %e, "sweeping hosts' old deliveries");
                }
            }
            let repos: Vec<String> =
                match code.db.sql().query("SELECT DISTINCT repo_id FROM host_inbox WHERE state = 'pending' AND next_at <= ? LIMIT 1000", [now], |r| r.get(0)) {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(error = %e, "looking for hosts' due deliveries");
                        continue;
                    }
                };
            for repo in repos {
                if code.owns_repo(&repo) {
                    process_due(&code, &repo).await;
                } else if code.cluster().is_some() {
                    code.kick_owner(&repo);
                }
            }
            // A retry or a claim that outlived its node. Due rows still here may
            // belong to another node, or to a repo whose import hasn't finished.
            delay = match code.db.sql().query_row("SELECT MIN(next_at) FROM host_inbox WHERE state = 'pending'", (), |r| r.get::<_, Option<i64>>(0)) {
                Ok(None) => POLL,
                Ok(Some(at)) if at > now => code_sql::Worker::delay(Some(at), code.db.sql().now_ms().unwrap_or(now)),
                _ => Duration::from_secs(1),
            };
        }
    });
}
