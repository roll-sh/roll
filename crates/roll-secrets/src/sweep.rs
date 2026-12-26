//! Leases, rotation and the sweeper (docs/secrets.md, "Links", "Where it runs"): dynamic
//! credentials and retired managed ones are revoked when they expire, managed links rotate on
//! their schedule, ephemeral environments expire, and old audit rows go. Leaked live links'
//! rotations, and live rotations whose node stopped midway, are [`Secrets::sweep_rotations`]'.
//!
//! One lease holder sweeps each queue. Claims still protect individual items across a handoff.

use crate::access::{Action, Caller, Scope, Takes};
use crate::envs;
use crate::links::{Link, Mode, SourceFailed};
use crate::write::{Applied, Item, ItemAction, retire, seal_parts};
use crate::{Error, Result, Secrets, names};
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use serde_json::Value as Json;

/// Data keys a sweep reseals at most (sweep.rs, `reseal_keys`), and how many of them may ask KMS.
const RESEAL_PER_PASS: i64 = 500;
const RESEAL_KMS_PER_PASS: usize = 50;
/// How long a node's claim on a data key to reseal holds before another node may take it.
const RESEAL_CLAIM_MS: i64 = 600_000;

#[derive(Debug, Serialize)]
pub struct Lease {
    pub id: String,
    pub environment: String,
    /// The folder of the secret it was issued for (`/` for a retired credential's).
    pub path: String,
    pub key: String,
    pub kind: String,
    pub link: Option<Link>,
    pub consumer: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
}

/// A managed credential and its rotation (`GET …/rotations`).
#[derive(Debug, Serialize)]
pub struct Rotation {
    pub environment: String,
    pub path: String,
    /// The keys that share it (rotating one rotates all).
    pub keys: Vec<String>,
    pub kind: String,
    pub r#ref: String,
    /// The resource's name, where its product knows it.
    pub name: String,
    #[serde(skip)]
    credential: String,
    /// Days between scheduled rotations; none: only by hand.
    pub rotate_days: Option<u64>,
    /// When a due rotation may run (UTC), as set; none: as soon as it's due.
    pub rotate_window: Option<String>,
    pub grace_minutes: u64,
    pub issued_at: Option<i64>,
    pub next_due: Option<i64>,
    /// Why the last scheduled rotation failed, until one works.
    pub last_error: Option<String>,
    pub failed_at: Option<i64>,
}

/// What [`Secrets::retire_previous_now`] did.
#[derive(Clone, Debug, Serialize)]
pub struct Retired {
    pub key: String,
    pub version: i64,
    /// Its credential is revoked (false: revoking it failed, and the sweeper retries at once).
    pub revoked: bool,
}

const LEASE_SELECT: &str = "SELECT l.id, e.slug, COALESCE(l.path, '/'), l.key, l.kind, l.link, l.consumer, l.issued_at, l.expires_at, l.revoked_at FROM leases l JOIN environments e ON e.id = l.env_id";

fn lease_row(r: &code_sql::Row<'_>) -> code_sql::Result<Lease> {
    Ok(Lease {
        id: r.get(0)?,
        environment: r.get(1)?,
        path: r.get(2)?,
        key: r.get(3)?,
        kind: r.get(4)?,
        link: serde_json::from_str(&r.get::<_, String>(5)?).ok(),
        consumer: r.get(6)?,
        issued_at: r.get(7)?,
        expires_at: r.get(8)?,
        revoked_at: r.get(9)?,
    })
}

/// The longest a dynamic credential lives, renewals included (from when it was issued).
const LEASE_LIFE_MAX: i64 = 30 * 86_400_000;
/// Who runs scheduled rotations.
const ROTATION: &str = "roll:rotation";

/// How long a live rotation's claim holds off another ([`Secrets::claim_live_rotation`]) after its
/// node last said it's still running ([`LIVE_ROTATION_HEARTBEAT`]): a claim lapses only once its
/// node went quiet, however long its product takes (roll apps follows a Postgres link's redeploys
/// for 15 minutes).
pub(crate) const LIVE_ROTATION_HELD_MS: i64 = 20 * 60_000;
/// How often the node running a live rotation says so (`live_rotations.seen_at`).
const LIVE_ROTATION_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a node says so at most: a product call that never answers then lets the claim lapse
/// [`LIVE_ROTATION_HELD_MS`] later (recorded interrupted, a leak's rotation queued again), instead
/// of holding the resource, and its project's leak queue, for as long as it hangs. Past roll apps'
/// 15 minutes of following redeploys, with room.
const LIVE_ROTATION_MAX: std::time::Duration = std::time::Duration::from_secs(45 * 60);

/// A rotation still running: a request that asks again (or stopped waiting) gets it, as a 202,
/// instead of a second rotation.
#[derive(Clone, Debug, Serialize)]
pub struct Pending {
    pub kind: String,
    pub r#ref: String,
    pub started_at: i64,
    /// The key the request named.
    pub key: String,
}

/// A live rotation's claim as stored: who asked, when, and where (NULL on claims from before
/// their place was kept).
struct Claim {
    by: String,
    started_at: i64,
    /// When its node last said it's still running (NULL until the first heartbeat).
    seen_at: Option<i64>,
    project: Option<String>,
    env: Option<String>,
    path: Option<String>,
    key: Option<String>,
}

fn claim_of(c: &code_sql::Conn<'_>, kind: &str, r#ref: &str) -> Result<Option<Claim>> {
    Ok(c.query_row("SELECT by, started_at, project_id, env, path, key, seen_at FROM live_rotations WHERE kind = ? AND ref = ?", [kind, r#ref], |r| {
        Ok(Claim { by: r.get(0)?, started_at: r.get(1)?, project: r.get(2)?, env: r.get(3)?, path: r.get(4)?, key: r.get(5)?, seen_at: r.get(6)? })
    })
    .optional()?)
}

impl Claim {
    /// Whether its node went quiet longer ago than a claim holds, at `now`.
    fn lapsed(&self, now: i64) -> bool {
        self.seen_at.unwrap_or(self.started_at).max(self.started_at) <= now - LIVE_ROTATION_HELD_MS
    }
}

/// Record a claim whose node stopped before the product answered (in the write that takes it
/// over or lets it go): the credential may have changed, so it's a failed rotation that may have,
/// as its asker's, with `rotation.failed`, as [`Secrets::rotate`] records one the product failed.
fn record_interrupted(c: &code_sql::Conn<'_>, keys: &crate::Keyring, kind: &str, r#ref: &str, claim: &Claim, now: i64) -> Result<()> {
    let project = claim.project.as_deref();
    let known = match project {
        Some(p) => c.query_row("SELECT 1 FROM projects WHERE project_id = ?", [p], |r| r.get::<_, i64>(0)).optional()?.is_some(),
        None => false,
    };
    let (Some(project), true) = (project, known) else {
        tracing::warn!(%kind, "a live rotation whose node stopped midway may have changed the credential, and has no project to record it in");
        return Ok(());
    };
    let why = format!("the rotation started at {} didn't finish (its node stopped midway)", crate::deleted::utc(claim.started_at));
    let mut data = serde_json::json!({ "mode": "live", "scheduled": claim.by == ROTATION, "reason": why });
    if claim.by == crate::leaks::LEAKS {
        data["via"] = serde_json::json!("leak");
    }
    let event = crate::events::Event::new(crate::events::Kind::RotationFailed, data);
    let keys_named: Vec<String> = claim.key.iter().cloned().collect();
    let summary = format!("rotating {kind} {ref}'s credential failed, and it may have changed: {why}", ref = r#ref);
    crate::audit::record_event(c, keys, project, &Caller::consumer(&claim.by), "secrets.rotate", claim.env.as_deref(), claim.path.as_deref(), &keys_named, &summary, now, event)?;
    if let (Some(env), Some(path), Some(key)) = (&claim.env, &claim.path, &claim.key) {
        keep_may_have_changed(c, (project, env, path, key), &why, now)?;
    }
    Ok(())
}

/// A live rotation that failed and may have changed the credential (its node stopped, its product
/// failed after the swap or didn't answer in time), kept on the key it was asked for (`place`), as
/// a leak's failure is (`note_rotation`): health lists it as failing (`rotation_failing`) until a
/// rotation works.
fn keep_may_have_changed(c: &code_sql::Conn<'_>, (project, env, path, key): Place<'_>, why: &str, now: i64) -> Result<()> {
    let why: String = why.chars().take(300).collect();
    c.execute(
        "UPDATE secrets SET rotation_error = ?, rotation_failed_at = ? WHERE project_id = ? AND path = ? AND key = ? AND owner = '' AND env_id = (SELECT id FROM environments WHERE project_id = ? AND slug = ? AND forgotten_at IS NULL)",
        params![why, now, project, path, key, project, env],
    )?;
    Ok(())
}

/// Where a live rotation is asked: project, environment slug, folder and key.
type Place<'a> = (&'a str, &'a str, &'a str, &'a str);

impl Applied {
    fn pending(p: Pending) -> Applied {
        let what = format!("{} {}", p.kind, p.r#ref);
        let warnings = vec![format!(
            "a rotation of {what}'s credential is still going (roll apps redeploys what runs with it, 15 minutes at most), so this started none of its own: its `secrets.rotate` audit row and a rotation.succeeded or rotation.failed event say how it ends"
        )];
        Applied { change: None, items: vec![], warnings, request: None, pending: Some(p) }
    }
}

/// Independent background queues, so a slow delivery never blocks rotation or syncs.
#[derive(Clone, Copy, Debug)]
pub enum Sweep {
    Sinks,
    Leaks,
    Certificates,
    Notifications,
    Syncs,
}

impl Sweep {
    pub fn channel(self) -> &'static str {
        match self {
            Self::Sinks => "roll_secrets_sinks",
            Self::Leaks => "roll_secrets_leaks",
            Self::Certificates => "roll_secrets_certs",
            Self::Notifications => "roll_secrets_notifications",
            Self::Syncs => "roll_secrets_syncs",
        }
    }
}

impl Secrets {
    pub fn worker(&self, queue: Sweep) -> code_sql::Worker {
        self.db.worker(queue.channel())
    }

    /// The next timer after a pass. Claims, backoff and the audit settlement window
    /// are lower bounds on when another pass can make progress.
    pub fn sweep_delay(&self, queue: Sweep) -> Result<std::time::Duration> {
        let next: Option<i64> = match queue {
            Sweep::Leaks => None,
            Sweep::Syncs => self.db.query_row(&format!(
                "SELECT MIN(CASE WHEN retry_at > running_until THEN retry_at ELSE running_until END)
                 FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL
                 WHERE s.checked_at IS NULL AND s.paused_at IS NULL AND {}", crate::deleted::live("s.project_id")), (), |r| r.get(0))?,
            Sweep::Notifications if self.notifier.get().is_some() => self.db.query_row(
                "SELECT MIN(CASE WHEN n.running_until > n.due_at AND n.running_until > n.retry_at THEN n.running_until
                         WHEN n.retry_at > n.due_at THEN n.retry_at ELSE n.due_at END)
                 FROM notifications n JOIN audit_heads h ON h.project_id = n.project_id
                 WHERE n.state = 'active' AND COALESCE(h.event_seq, h.seq) > n.cursor", (), |r| r.get(0))?,
            Sweep::Sinks if self.deliver.is_some() => self.db.query_row(
                "SELECT MIN(CASE WHEN running_until > ready AND running_until > retry_at THEN running_until
                         WHEN retry_at > ready THEN retry_at ELSE ready END)
                 FROM (SELECT running_until, retry_at, CASE WHEN stop IS NULL THEN
                    (SELECT a.at FROM audit a WHERE a.project_id = s.project_id AND a.id > s.cursor ORDER BY a.id LIMIT 1) + ?
                    WHEN cursor < stop_at AND stop_by > ? THEN 0 END AS ready FROM audit_sinks s) pending",
                [crate::sinks::SETTLE_MS, code_sql::now_ms()], |r| r.get(0))?,
            Sweep::Certificates if self.public_ca.get().is_some() => self.db.query_row(&format!(
                "SELECT MIN(due) FROM (
                 SELECT MIN(CASE WHEN claimed_until IS NOT NULL THEN claimed_until
                    WHEN failed_at IS NOT NULL THEN failed_at + ?
                    WHEN certificate IS NULL OR renew_requested > COALESCE(renew_served, 0) THEN 0
                    ELSE renew_at END) AS due FROM public_certs WHERE {certs}
                 UNION ALL SELECT MIN(COALESCE(claimed_until, failed_at + ?, 0)) FROM public_cert_revocations
                    WHERE revoked_at IS NULL AND held IS NULL AND not_after > ? AND {revocations}) deadlines",
                    certs = crate::deleted::live("public_certs.project_id"),
                    revocations = crate::deleted::live("public_cert_revocations.project_id")),
                [crate::public_certs::RETRY_MS, crate::public_certs::REVOKE_RETRY_MS, code_sql::now_ms()], |r| r.get(0))?,
            _ => None,
        };
        Ok(match next {
            Some(at) => code_sql::Worker::delay(Some(at), self.db.now_ms()?),
            None => code_sql::Worker::SAFETY,
        })
    }

    pub fn sweep_queue(&self, queue: Sweep) -> Result<Swept> {
        match queue {
            Sweep::Sinks => self.sweep_sinks(),
            Sweep::Leaks => self.sweep_leak_rotations(),
            Sweep::Certificates => self.sweep_public_certs(),
            Sweep::Notifications => self.sweep_notifications().map(|(synced, failed)| Swept { synced, failed, ..Swept::default() }),
            Sweep::Syncs => self.sweep_due_syncs().map(|(synced, failed)| Swept { synced, failed, ..Swept::default() }),
        }
    }
}

/// What one sweep did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub revoked: usize,
    pub rotated: usize,
    pub expired: usize,
    pub synced: usize,
    pub failed: usize,
}

impl Secrets {
    /// Every managed credential the caller may read, one per environment, credential and folder:
    /// what it links to, its keys, when it was issued and is next due, and why its last scheduled
    /// rotation failed (as Infisical's rotation page shows them).
    pub fn rotations(&self, project: &str, caller: &Caller) -> Result<Vec<Rotation>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        type Row = (String, String, String, String, String, Option<String>, Option<i64>);
        let rows: Vec<Row> = self.db.read(|c| {
            c.query(
                "SELECT e.slug, s.path, s.key, s.link, s.link_state, s.rotation_error, s.rotation_failed_at FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL
                 WHERE s.project_id = ? AND s.owner = '' AND s.link_state IS NOT NULL AND s.link LIKE '%\"mode\":\"managed\"%' ORDER BY e.position, s.path, s.key",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
        })?;
        let mut out: Vec<Rotation> = vec![];
        for (environment, path, key, link, state, error, failed_at) in rows {
            if !caller.allows(Action::Read, &Scope::at(project, &environment, &path)) {
                continue;
            }
            let (Ok(link), Ok(state)) = (serde_json::from_str::<Link>(&link), serde_json::from_str::<Json>(&state)) else { continue };
            let credential = state.get("credential").and_then(Json::as_str).unwrap_or_default().to_string();
            // One rotation per credential, and per folder ([`Secrets::shared_within`]).
            let within = self.shared_within(&link, &path);
            if let Some(r) = out.iter_mut().find(|r| r.environment == environment && r.credential == credential && within.is_none_or(|w| r.path == w)) {
                r.keys.push(key);
                r.last_error = r.last_error.take().or(error);
                r.failed_at = r.failed_at.or(failed_at);
                continue;
            }
            let issued_at = state.get("issued_at").and_then(Json::as_i64);
            let rotate_days = link.rotate_days();
            out.push(Rotation {
                name: self.links.get(&link.kind).ok().and_then(|p| p.name(&link.r#ref)).unwrap_or_else(|| link.r#ref.clone()),
                environment,
                path,
                keys: vec![key],
                kind: link.kind.clone(),
                r#ref: link.r#ref.clone(),
                credential,
                rotate_days,
                rotate_window: link.options.get("rotate_window").and_then(Json::as_str).map(str::to_string),
                grace_minutes: link.grace_minutes(),
                issued_at,
                next_due: issued_at.and_then(|at| link.next_rotation(at, now)),
                last_error: error,
                failed_at,
            });
        }
        Ok(out)
    }

    pub fn leases(&self, project: &str, caller: &Caller) -> Result<Vec<Lease>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        self.db.read(|c| {
            let rows = c.query(
                &format!("{LEASE_SELECT} WHERE l.project_id = ? ORDER BY l.issued_at DESC LIMIT 500"),
                [project],
                lease_row,
            )?;
            Ok(rows.into_iter().filter(|l| caller.allows(Action::Read, &Scope::at(project, &l.environment, &l.path))).collect())
        })
    }

    fn lease(&self, project: &str, id: &str) -> Result<Lease> {
        self.db
            .read(|c| c.query_row(&format!("{LEASE_SELECT} WHERE l.id = ? AND l.project_id = ?"), [id, project], lease_row).optional())?
            .ok_or_else(|| Error::NotFound(format!("no lease {id}")))
    }

    /// Push a live dynamic lease's expiry out by `ttl_minutes` (default: its link's TTL), at most 30
    /// days from when it was issued: a long-running service keeps its credential without
    /// restarting. Needs `reveal` on the lease's environment (whoever could read the credential).
    pub fn renew_lease(&self, project: &str, id: &str, ttl_minutes: Option<u64>, caller: &Caller) -> Result<Lease> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        let l = self.lease(project, id)?;
        let handle: Option<String> = self.db.read(|c| c.query_row("SELECT handle FROM leases WHERE id = ?", [id], |r| r.get(0)).optional())?;
        let (env, kind, issued_at, expires_at, revoked_at) = (l.environment.clone(), l.kind.clone(), l.issued_at, l.expires_at, l.revoked_at);
        // As ending one: whoever may delete there, or the caller it was issued to (the person,
        // through any of their sessions and tokens: `Secrets::yours`) while it may still reveal there (keeping another's credential alive is as much theirs to decide).
        let at = Scope::at(project, &env, &l.path);
        // Whoever may, it keeps a credential read there alive.
        caller.kept(Action::Reveal, &at)?;
        if !caller.allows(Action::Delete, &at.takes(Takes::Nothing)) {
            caller.need(Action::Reveal, &at)?;
            let by: Option<String> = self.db.read(|c| c.query_row("SELECT issued_by FROM leases WHERE id = ?", [id], |r| r.get(0)))?;
            if !by.map(|b| self.yours(&b, caller)).transpose()?.unwrap_or(false) {
                return Err(Error::Forbidden(format!("{id} wasn't issued to you: renewing another's lease needs delete on {env}")));
            }
        }
        if kind != "dynamic" {
            return Err(Error::BadRequest(format!("{id} is a retired credential's: only dynamic leases renew")));
        }
        if revoked_at.is_some() || expires_at <= now {
            return Err(Error::Conflict("conflict", format!("{id} has ended: resolve again for a new credential")));
        }
        let link: Link = l.link.ok_or_else(|| Error::Internal("a lease's link isn't JSON".into()))?;
        let ttl = ttl_minutes.unwrap_or_else(|| link.ttl_minutes()).clamp(crate::links::TTL_MIN, 7 * 24 * 60) as i64;
        let until = (now + ttl * 60_000).min(issued_at + LEASE_LIFE_MAX);
        if until <= expires_at {
            return Err(Error::Conflict("conflict", format!("{id} can't live past 30 days from when it was issued: resolve again for a new credential")));
        }
        // Renewed under an approval that ends (an elevation): never past its end.
        let until = until.min(caller.approved_until().unwrap_or(i64::MAX));
        if until <= expires_at {
            return Err(Error::Conflict("conflict", format!("{id} can't outlive the approval that lets you renew it: it ends when that does")));
        }
        // A resource moved to another project (or off the canvas) is no longer this project's to
        // keep a credential alive on: as a read refuses it, so does a renewal.
        if !self.members(project)?.contains(&(link.kind.clone(), link.r#ref.clone())) {
            return Err(Error::Conflict("conflict", format!("{} {} isn't in this project any more: {id} ends when it's due", link.kind, link.r#ref)));
        }
        let handle: Json = handle.and_then(|h| serde_json::from_str(&h).ok()).unwrap_or_default();
        // The product first: if recording fails, the old expiry stands and the sweeper revokes then.
        self.provider_for(&link.kind, &link.r#ref)?.renew(&link.r#ref, &handle, until)?;
        let n = self.db.write(|c| c.execute("UPDATE leases SET expires_at = ? WHERE id = ? AND revoked_at IS NULL AND expires_at = ?", params![until, id, expires_at]))?;
        if n == 0 {
            return Err(Error::Conflict("conflict", format!("{id} changed meanwhile: try again")));
        }
        self.audit_now(project, caller, "lease.renew", Some(&env), None, &[], &format!("renewed {id} for {ttl} min"));
        self.lease(project, id)
    }

    /// Revoke a lease now: whoever may delete there, or the caller it was issued to (the person,
    /// through any of their sessions and tokens: `Secrets::yours`) while it may still reveal there (Terraform's ephemeral reads close their own leases with a read token).
    /// A reader can't end another's: that would drop a running service's credential.
    pub fn revoke_lease(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let l = self.lease(project, id)?;
        let env = l.environment;
        // Ending a credential deletes nothing that's kept there: no guardrail stops it.
        let at = Scope::at(project, &env, &l.path).takes(Takes::Nothing);
        if !caller.allows(Action::Delete, &at) {
            caller.need(Action::Reveal, &at)?;
            let by: Option<String> = self.db.read(|c| c.query_row("SELECT issued_by FROM leases WHERE id = ?", [id], |r| r.get(0)))?;
            if !by.map(|b| self.yours(&b, caller)).transpose()?.unwrap_or(false) {
                return Err(Error::Forbidden(format!("{id} wasn't issued to you: ending another's lease needs delete on {env}")));
            }
        }
        // A credential the product can't end early (a bound Kubernetes token) keeps working.
        let note = match &l.link {
            Some(link) if self.links.get(&link.kind).is_ok_and(|p| !p.revocable(link)) => format!(" (a {} credential can't be ended early: it works until it expires)", link.kind),
            _ => String::new(),
        };
        match self.revoke_one(id)? {
            true => {
                self.audit_now(project, caller, "lease.revoke", Some(&env), None, &[], &format!("revoked {id}{note}"));
                Ok(())
            }
            false => Err(Error::Conflict("conflict", format!("{id} is already revoked"))),
        }
    }

    /// Claim and revoke one lease. `Ok(false)`: someone else did.
    pub(crate) fn revoke_one(&self, id: &str) -> Result<bool> {
        let now = self.db.now_ms()?;
        type Claimed = (String, String, String, Option<String>, Option<String>);
        let claimed: Option<Claimed> = self.db.write(|c| {
            let row = c
                .query_row(
                    "SELECT l.link, l.handle, l.project_id, e.slug, l.path FROM leases l LEFT JOIN environments e ON e.id = l.env_id WHERE l.id = ? AND l.revoked_at IS NULL",
                    [id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?)),
                )
                .optional()?;
            if row.is_some() {
                c.execute("UPDATE leases SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL", params![now, id])?;
            }
            Ok::<_, Error>(row)
        })?;
        let Some((link, handle, project, env, path)) = claimed else { return Ok(false) };
        let link: Link = serde_json::from_str(&link).map_err(|_| Error::Internal("a lease's link isn't JSON".into()))?;
        let handle: Json = serde_json::from_str(&handle).unwrap_or_default();
        let revoked = self.links.get(&link.kind).and_then(|p| p.revoke_or_gone(&link.r#ref, &handle));
        // Its resource went first, and the credential with it: ended, and said so (a deleted
        // environment or project then purges, which waits for its last lease).
        if let Ok(true) = revoked {
            let roll = Caller::consumer("roll:leases");
            self.audit_now(&project, &roll, "lease.revoke", env.as_deref(), path.as_deref(), &[], &format!("{id} ended with {} {}: what it was issued on is gone", link.kind, link.r#ref));
        }
        if let Err(e) = revoked {
            // Give it back to the sweeper, which tries again.
            // Kept for health (`revoke_failing`) while the sweeper retries.
            let why: String = e.to_string().chars().take(300).collect();
            crate::metrics::Counters::add(&self.counters.revoke_failures, 1);
            self.db.write(|c| c.execute("UPDATE leases SET revoked_at = NULL, expires_at = ?, revoke_error = ? WHERE id = ?", params![now + 60_000, why, id]))?;
            return Err(Error::Link(format!("revoking {id}: {e}")));
        }
        crate::metrics::Counters::add(&self.counters.leases_revoked, 1);
        Ok(true)
    }

    /// Revoke every live lease matching `cond` (`env_id = ?`, `project_id = ?`), best effort.
    pub(crate) fn revoke_leases_where(&self, cond: &str, arg: &str) {
        let ids = self.db.read(|c| c.query(&format!("SELECT id FROM leases WHERE revoked_at IS NULL AND {cond}"), [arg], |r| r.get::<_, String>(0)));
        for id in ids.unwrap_or_default() {
            if let Err(e) = self.revoke_one(&id) {
                tracing::warn!(lease = %id, "revoking a lease failed: {e}");
            }
        }
    }

    /// The managed credentials of the secrets matching `cond` (`env_id = ?`, `project_id = ?`),
    /// one per credential: collected before what holds them is deleted.
    pub(crate) fn managed_where(&self, cond: &str, arg: &str) -> Vec<(Link, Json)> {
        self.db.read(|c| managed_in(c, cond, arg)).unwrap_or_default()
    }

    /// Revoke credentials whose secrets are gone (an environment or a project deleted), best
    /// effort: a failure is logged, and the product still holds the credential.
    /// Revoke credentials whose secrets are gone. One that can't be revoked now is left to the
    /// sweeper, as a lease already due.
    pub(crate) fn revoke_gone(&self, project: &str, creds: Vec<(Link, Json)>) {
        let failed = self.revoke_managed(creds);
        if failed.is_empty() {
            return;
        }
        let kept = self.db.now_ms().map_err(Error::from).and_then(|now| {
            self.db.write(|c| {
                for (link, handle) in &failed {
                    c.execute(
                        "INSERT INTO leases (id, project_id, env_id, key, kind, link, handle, consumer, issued_at, expires_at, revoked_at) VALUES (?, ?, '', '', 'retired', ?, ?, 'roll:revoke', ?, ?, NULL)",
                        params![names::new_id("lse", 16), project, crate::json(link), crate::json(handle), now, now],
                    )?;
                }
                Ok::<_, Error>(())
            })
        });
        if let Err(e) = kept {
            tracing::error!(%project, "keeping credentials to revoke later failed: {e}");
        }
    }

    /// Revoke credentials whose secrets are gone; those that couldn't be, with their handles.
    pub(crate) fn revoke_managed(&self, creds: Vec<(Link, Json)>) -> Vec<(Link, Json)> {
        let mut failed = vec![];
        for (link, state) in creds {
            let Some(handle) = state.get("handle") else { continue };
            if let Err(e) = self.links.get(&link.kind).and_then(|p| p.revoke(&link.r#ref, handle)) {
                tracing::warn!(kind = %link.kind, "revoking a deleted secret's credential failed: {e}");
                failed.push((link, handle.clone()));
            }
        }
        failed
    }

    /// Rotate a managed link's credential (with every secret that shares it), or a live link's
    /// resource credential. A rotation doesn't need approval on a protected environment.
    pub fn rotate(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller) -> Result<Applied> {
        let out = self.rotate_now(project, slug, path, key, caller, false, false, true);
        if out.is_ok() {
            self.note_rotation(project, slug, path, key, None, false);
        }
        out
    }

    /// A leaked key's rotation ("When a value leaks"): [`Secrets::rotate`] with no grace for the
    /// leaked credential, which is revoked as soon as its replacement is stored (a failed revoke
    /// is the sweeper's, at once); `rotation.succeeded` says `via: leak`. Its caller checks the
    /// environment's approvals first: a rotation itself never asks for them. `revoke`: whoever
    /// reported it may also take back at its source a credential other environments hold (a
    /// public certificate's: [`Secrets::may_revoke_for`]); otherwise that waits for an admin.
    pub(crate) fn rotate_leaked(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller, revoke: bool) -> Result<Applied> {
        let out = self.rotate_now(project, slug, path, key, caller, true, false, revoke);
        match &out {
            Ok(_) => self.note_rotation(project, slug, path, key, None, true),
            Err(e) => self.note_rotation(project, slug, path, key, Some(&e.to_string()), true),
        }
        out
    }

    /// End a managed key's previous `version`'s credential now rather than after its grace (roll
    /// apps, once every instance runs on the new one): its retirement is due now, and it's revoked
    /// as soon as that commits, outside the transaction (a failed revoke is the sweeper's, at
    /// once). Checked as `by`, the maker of what asks, now, with a rotation's action. The current
    /// version (or a later one) is refused; one already revoked is left as it is.
    pub fn retire_previous_now(&self, project: &str, slug: &str, path: &str, key: &str, version: i64, by: &str) -> Result<Retired> {
        let caller = self.maker_caller(by, "retire_previous_now")?;
        let path = names::path(path)?;
        caller.need(Action::Write, &Scope::at(project, slug, &path).key(key))?;
        self.project(project)?;
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        let now = self.db.now_ms()?;
        let due: Vec<String> = self.db.write(|c| {
            let cur: Option<(i64, Option<String>)> = c
                .query_row("SELECT version, link FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", params![env.id, path, key], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((current, link)) = cur else { return Err(Error::NotFound(format!("no secret {key} in {slug}:{path}"))) };
            if !link.and_then(|l| serde_json::from_str::<Link>(&l).ok()).is_some_and(|l| l.mode == Mode::Managed) {
                return Err(Error::BadRequest(format!("{key} isn't a managed link: it has no previous credential to retire")));
            }
            if version >= current {
                return Err(Error::BadRequest(format!("version {version} is {key}'s current one or later: only a previous version's credential is retired")));
            }
            // The retirements its version held (a pair's credential is held by both its keys): the
            // key's name narrows the rows, the exact (folder, key, version) decides.
            let this: crate::write::Held = (path.clone(), key.to_string(), version);
            let rows: Vec<(String, Option<i64>, String)> = c.query(
                "SELECT id, revoked_at, held FROM leases WHERE env_id = ? AND kind = 'retired' AND held LIKE ?",
                params![env.id, format!("%\"{key}\"%")],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let rows: Vec<(String, Option<i64>)> = rows.into_iter().filter(|(_, _, h)| serde_json::from_str::<Vec<crate::write::Held>>(h).is_ok_and(|h| h.contains(&this))).map(|(id, revoked, _)| (id, revoked)).collect();
            if rows.is_empty() {
                return Err(Error::NotFound(format!("{key}'s version {version} has no retired credential here (another key may still hold it)")));
            }
            let live: Vec<String> = rows.into_iter().filter(|(_, revoked)| revoked.is_none()).map(|(id, _)| id).collect();
            for id in &live {
                c.execute("UPDATE leases SET expires_at = ? WHERE id = ? AND revoked_at IS NULL AND expires_at > ?", params![now, id, now])?;
            }
            if !live.is_empty() {
                crate::audit::record(c, self.keys()?, project, &caller, "secrets.rotate", Some(slug), Some(&path), &[key.to_string()], &format!("retired {key}'s version {version} now, before its grace"), now)?;
            }
            Ok::<_, Error>(live)
        })?;
        let mut revoked = true;
        for id in &due {
            if let Err(e) = self.revoke_one(id) {
                tracing::warn!(%project, env = %slug, %key, "revoking a retired credential failed (the sweeper retries): {e}");
                revoked = false;
            }
        }
        Ok(Retired { key: key.to_string(), version, revoked })
    }

    /// Whether a leak of `key` that `caller` reported may take back at its source what its link
    /// shares with other environments (a public certificate's key): yes when they may reveal it in
    /// every environment that links the same resource, so nobody revokes, from one copy, what
    /// another environment serves and they can't read. A key whose link asks nothing more of a
    /// linker ([`Secrets::link_needs`]): yes.
    pub(crate) fn may_revoke_for(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller) -> Result<bool> {
        let link: Option<String> = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            Ok::<_, Error>(c.query_row("SELECT link FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, path, key], |r| r.get(0)).optional()?.flatten())
        })?;
        let Some(link) = link.and_then(|l| serde_json::from_str::<Link>(&l).ok()) else { return Ok(true) };
        self.may_revoke_link(project, slug, &link, caller)
    }

    /// [`Secrets::may_revoke_for`] for a link in `slug`.
    fn may_revoke_link(&self, project: &str, slug: &str, link: &Link, caller: &Caller) -> Result<bool> {
        if self.link_needs(project, slug, link)?.is_empty() {
            return Ok(true);
        }
        let rows: Vec<(String, String)> = self.db.read(|c| {
            Ok::<_, Error>(c.query(
                "SELECT DISTINCT e.slug, s.link FROM secrets s JOIN environments e ON e.id = s.env_id WHERE s.project_id = ? AND s.link IS NOT NULL AND e.forgotten_at IS NULL",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })?;
        let holders = rows.iter().filter(|(_, l)| serde_json::from_str::<Link>(l).is_ok_and(|l| l.kind == link.kind && l.r#ref == link.r#ref)).map(|(e, _)| e);
        Ok(holders.chain([&slug.to_string()]).all(|e| caller.allows(Action::Reveal, &Scope::env(project, e))))
    }

    /// A scheduled or leaked key's rotation's failure, kept on the key for health
    /// (`rotation_failing`) until one succeeds; `None` clears it. A scheduled one is an event as a
    /// failing run starts, a leak's every time (`via: leak`).
    pub(crate) fn note_rotation(&self, project: &str, slug: &str, path: &str, key: &str, failure: Option<&str>, leak: bool) {
        crate::metrics::Counters::add(if failure.is_some() { &self.counters.rotation_failures } else { &self.counters.rotations }, 1);
        let now = self.db.now_ms().unwrap_or_default();
        let failure = failure.map(|f| f.chars().take(300).collect::<String>());
        let at = failure.as_ref().map(|_| now);
        let done = self.db.write(|c| {
            let was: Option<Option<String>> = c
                .query_row("SELECT rotation_error FROM secrets WHERE project_id = ? AND path = ? AND key = ? AND owner = '' AND env_id = (SELECT id FROM environments WHERE project_id = ? AND slug = ?)", params![project, path, key, project, slug], |r| r.get(0))
                .optional()?;
            c.execute(
                "UPDATE secrets SET rotation_error = ?, rotation_failed_at = ? WHERE project_id = ? AND path = ? AND key = ? AND owner = '' AND env_id = (SELECT id FROM environments WHERE project_id = ? AND slug = ? AND forgotten_at IS NULL)",
                params![failure, at, project, path, key, project, slug],
            )?;
            // The feed hears of a failing run once, as it starts (health lists it until one works),
            // and of every leak's.
            if let Some(why) = &failure
                && (leak || was == Some(None))
            {
                let keys = [key.to_string()];
                let (event, by, summary) = if leak {
                    (serde_json::json!({ "reason": why, "via": "leak" }), crate::leaks::LEAKS, format!("{key} leaked, and rotating it failed: {why}"))
                } else {
                    (serde_json::json!({ "reason": why }), "roll:rotations", format!("{key}'s scheduled rotation failed: {why}"))
                };
                let event = crate::events::Event::new(crate::events::Kind::RotationFailed, event);
                crate::audit::record_event(c, self.keys()?, project, &Caller::consumer(by), "secrets.rotation_failed", Some(slug), Some(path), &keys, &summary, now, event)?;
            }
            Ok::<_, Error>(())
        });
        if let Err(e) = done {
            tracing::warn!(%project, env = %slug, %key, "keeping a rotation's outcome failed: {e}");
        }
    }

    /// Claim `link`'s resource for a rotation of its own credential asked at `place`, in one
    /// write: when it started (what [`Secrets::release_live_rotation`] names), or the one already
    /// running. A claim older than [`LIVE_ROTATION_HELD_MS`] is a node's that stopped midway: it's
    /// recorded as a rotation that may have changed the credential ([`record_interrupted`]),
    /// its readers move on, and it's taken over.
    fn claim_live_rotation(&self, link: &Link, caller: &Caller, (project, slug, path, key): Place<'_>) -> Result<std::result::Result<i64, Pending>> {
        let now = self.db.now_ms()?;
        let keys = self.keys()?;
        let pending = |started_at| Pending { kind: link.kind.clone(), r#ref: link.r#ref.clone(), started_at, key: key.to_string() };
        let (claimed, lapsed) = self.db.write(|c| {
            let mut lapsed = false;
            if let Some(held) = claim_of(c, &link.kind, &link.r#ref)? {
                if !held.lapsed(now) {
                    return Ok((Err(pending(held.started_at)), false));
                }
                // Only the claim read: another claimant may have taken it over meanwhile.
                if c.execute("DELETE FROM live_rotations WHERE kind = ? AND ref = ? AND started_at = ?", params![link.kind, link.r#ref, held.started_at])? == 1 {
                    record_interrupted(c, keys, &link.kind, &link.r#ref, &held, now)?;
                    lapsed = true;
                }
            }
            let took = c.execute(
                "INSERT INTO live_rotations (kind, ref, by, started_at, project_id, env, path, key) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (kind, ref) DO NOTHING",
                params![link.kind, link.r#ref, caller.did(), now, project, slug, path, key],
            )?;
            if took == 0 {
                let at: Option<i64> = c.query_row("SELECT started_at FROM live_rotations WHERE kind = ? AND ref = ?", params![link.kind, link.r#ref], |r| r.get(0)).optional()?;
                return Ok((Err(pending(at.unwrap_or(now))), lapsed));
            }
            Ok::<_, Error>((Ok(now), lapsed))
        })?;
        if lapsed {
            self.interrupted_moved(&link.kind, &link.r#ref);
        }
        Ok(claimed)
    }

    /// After a claim whose node stopped midway is recorded: every folder that links the resource
    /// live reads it anew, and the syncs that push it check theirs.
    fn interrupted_moved(&self, kind: &str, r#ref: &str) {
        if let Err(e) = self.source_changed(kind, r#ref) {
            tracing::warn!(%kind, "a live rotation whose node stopped midway didn't move its readers: {e}");
        }
    }

    /// Live rotations whose node stopped midway ([`LIVE_ROTATION_HELD_MS`] after they started),
    /// each let go in the write that records it ([`record_interrupted`]): how many.
    fn sweep_interrupted_rotations(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        let lapsed: Vec<(String, String, i64)> = self
            .db
            .read(|c| c.query("SELECT kind, ref, started_at FROM live_rotations WHERE started_at <= ? AND COALESCE(seen_at, started_at) <= ? LIMIT 100", [now - LIVE_ROTATION_HELD_MS, now - LIVE_ROTATION_HELD_MS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let keys = self.keys()?;
        let mut n = 0;
        for (kind, r, at) in lapsed {
            let taken = self.db.write(|c| {
                // Read again: its node may have said it's running since.
                let Some(held) = claim_of(c, &kind, &r)?.filter(|h| h.started_at == at && h.lapsed(now)) else { return Ok(false) };
                if c.execute("DELETE FROM live_rotations WHERE kind = ? AND ref = ? AND started_at = ?", params![kind, r, at])? != 1 {
                    return Ok(false);
                }
                record_interrupted(c, keys, &kind, &r, &held, now)?;
                Ok::<_, Error>(true)
            })?;
            if taken {
                self.interrupted_moved(&kind, &r);
                n += 1;
            }
        }
        Ok(n)
    }

    /// The claim [`Secrets::claim_live_rotation`] made at `started`, still running (its heartbeat).
    fn live_rotation_seen(&self, link: &Link, started: i64) {
        let done = self.db.now_ms().map_err(Error::from).and_then(|now| {
            self.db.write(|c| c.execute("UPDATE live_rotations SET seen_at = ? WHERE kind = ? AND ref = ? AND started_at = ?", params![now, link.kind, link.r#ref, started]).map_err(Error::from))
        });
        if let Err(e) = done {
            tracing::warn!(kind = %link.kind, "a live rotation's heartbeat wasn't kept (its claim may lapse): {e}");
        }
    }

    /// The claim [`Secrets::claim_live_rotation`] made at `started`, let go (a newer one stays).
    fn release_live_rotation(&self, link: &Link, started: i64) {
        let done = self.db.write(|c| c.execute("DELETE FROM live_rotations WHERE kind = ? AND ref = ? AND started_at = ?", params![link.kind, link.r#ref, started]).map_err(Error::from));
        if let Err(e) = done {
            tracing::warn!(kind = %link.kind, "a live rotation's claim wasn't let go (it lapses): {e}");
        }
    }

    /// The rotation of `key` asked at `asked` still running, for a request that stopped waiting
    /// for it (`…/rotate` answers within a minute): it goes on, and so does its record. Always a
    /// pending one, whatever the link's mode: a live link's claim names when it started.
    pub fn rotation_pending(&self, project: &str, slug: &str, path: &str, key: &str, asked: i64, caller: &Caller) -> Result<Applied> {
        let path = names::path(path)?;
        caller.need(Action::Write, &Scope::at(project, slug, &path).key(key))?;
        let now = self.db.now_ms()?;
        let (link, claimed) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let link: Option<String> = c.query_row("SELECT link FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, &path, key], |r| r.get(0)).optional()?.flatten();
            let link = link.and_then(|l| serde_json::from_str::<Link>(&l).ok());
            let claimed = match link.as_ref().filter(|l| l.mode == Mode::Live) {
                Some(l) => claim_of(c, &l.kind, &l.r#ref)?,
                None => None,
            };
            Ok::<_, Error>((link, claimed.filter(|h| !h.lapsed(now)).map(|h| h.started_at)))
        })?;
        let (kind, r#ref) = link.map(|l| (l.kind, l.r#ref)).unwrap_or_default();
        let pending = Pending { kind, r#ref, started_at: claimed.unwrap_or(asked), key: key.to_string() };
        Ok(match claimed {
            Some(_) => Applied::pending(pending),
            // A managed link's (still being issued), or a live one done since (its row says how).
            None => Applied {
                change: None,
                items: vec![],
                warnings: vec![format!("{key}'s rotation is still going, or finished just now: its `secrets.rotate` audit row and a rotation.succeeded or rotation.failed event say how it ends")],
                request: None,
                pending: Some(pending),
            },
        })
    }

    /// A key linked to a public certificate takes the certificate its registration now holds
    /// (public_certs.rs: the background job, once it renewed).
    pub(crate) fn rotate_stored(&self, project: &str, slug: &str, path: &str, key: &str) -> Result<Applied> {
        let out = self.rotate_now(project, slug, path, key, &Caller::consumer(ROTATION), false, true, true);
        if out.is_ok() {
            self.note_rotation(project, slug, path, key, None, false);
        }
        out
    }

    /// `stored`: take what the provider holds now (a public certificate the job renewed). Without
    /// it, a public certificate's key asks for a renewal instead: ordering one is slow, so the
    /// background job does it, and rotates the key once it's in.
    #[allow(clippy::too_many_arguments)]
    fn rotate_now(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller, leak: bool, stored: bool, revoke: bool) -> Result<Applied> {
        let path = names::path(path)?;
        caller.need(Action::Write, &Scope::at(project, slug, &path).key(key))?;
        let dek = self.project(project)?;
        let (env, link, state, linked_by) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let row: Option<(Option<String>, Option<String>, String)> = c
                .query_row("SELECT link, link_state, COALESCE(linked_by, updated_by) FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, &path, key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let (link, state, linked_by) = row.ok_or_else(|| Error::NotFound(format!("no secret {key} in {slug}:{path}")))?;
            let link: Link = link.and_then(|l| serde_json::from_str(&l).ok()).ok_or_else(|| Error::BadRequest(format!("{key} isn't linked: nothing to rotate")))?;
            Ok::<_, Error>((env, link, state.and_then(|s| serde_json::from_str::<Json>(&s).ok()), linked_by))
        })?;
        if !self.members(project)?.contains(&(link.kind.clone(), link.r#ref.clone())) {
            return Err(Error::BadRequest(format!("{} {} isn't in this project any more", link.kind, link.r#ref)));
        }
        let provider = self.provider_for(&link.kind, &link.r#ref)?;
        match link.mode {
            Mode::Live => {
                // Resetting the resource's own credential affects every environment that links it.
                caller.need(Action::Admin, &Scope::at(project, slug, &path))?;
                // One rotation of a resource at a time, claimed before its product is asked: a
                // retry while one runs (a client the edge cut off) answers that one.
                let started = match self.claim_live_rotation(&link, caller, (project, slug, &path, key))? {
                    Ok(started) => started,
                    // A leak isn't answered by one already running: the leaked value may be the
                    // password that one just set. It fails, and the leak says so.
                    Err(p) if leak => return Err(Error::Conflict("conflict", format!("a rotation of {} {}'s credential was already running when the leak was found, and may have set the leaked one: rotate it again once it ends", p.kind, p.r#ref))),
                    Err(pending) => return Ok(Applied::pending(pending)),
                };
                // Its node says it's still running while the product works (roll apps' redeploys
                // can outlast the claim's hold), so only a node that stopped, or a call past
                // [`LIVE_ROTATION_MAX`], lets it lapse.
                let out = std::thread::scope(|s| {
                    // Dropped as the product answers, which ends the heartbeat.
                    let (_running, stopped) = std::sync::mpsc::channel::<()>();
                    let held = &link;
                    s.spawn(move || {
                        let since = std::time::Instant::now();
                        while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(LIVE_ROTATION_HEARTBEAT) {
                            if since.elapsed() >= LIVE_ROTATION_MAX {
                                tracing::warn!(kind = %held.kind, "a live rotation's product hasn't answered in {} minutes: its claim lapses", LIVE_ROTATION_MAX.as_secs() / 60);
                                break;
                            }
                            self.live_rotation_seen(held, started);
                        }
                    });
                    provider.rotate_source(&link.r#ref, &link, caller)
                });
                self.release_live_rotation(&link, started);
                let (notes, failed) = match out {
                    Ok(Some(notes)) => (notes, None),
                    Ok(None) => return Err(Error::BadRequest(format!("{} {} has no credential to rotate", link.kind, link.r#ref))),
                    Err(SourceFailed { error, changed: false }) => return Err(error),
                    // The product may have swapped it before it failed: readers move on and the
                    // rotation is recorded all the same, then the error is the answer.
                    Err(SourceFailed { error, changed: true }) => (vec![], Some(error)),
                };
                // Every folder that links it live reads a new value now: their digests move, and
                // the syncs that push it check theirs.
                match (self.source_changed(&link.kind, &link.r#ref), &failed) {
                    (Err(e), None) => return Err(e),
                    (Err(e), Some(_)) => tracing::warn!(kind = %link.kind, "a failed rotation that may have changed the credential didn't move its readers: {e}"),
                    (Ok(()), _) => {}
                }
                let mut data = serde_json::json!({ "mode": "live", "scheduled": caller.principal == ROTATION });
                if leak {
                    data["via"] = serde_json::json!("leak");
                }
                let Some(error) = failed else {
                    let event = crate::events::Event::new(crate::events::Kind::RotationSucceeded, data);
                    self.audit_now_event(project, caller, "secrets.rotate", Some(slug), Some(&path), &[key.to_string()], &format!("rotated {} {}'s credential", link.kind, link.r#ref), Some(event));
                    return Ok(Applied { change: None, items: vec![], warnings: notes, request: None, pending: None });
                };
                let why: String = error.to_string().chars().take(300).collect();
                // A leak's and a scheduled run's failures are their callers' events and health's
                // (`note_rotation`); a person's is this one.
                let persons = !leak && caller.principal != ROTATION;
                data["reason"] = serde_json::json!(why);
                let event = persons.then(|| crate::events::Event::new(crate::events::Kind::RotationFailed, data));
                self.audit_now_event(project, caller, "secrets.rotate", Some(slug), Some(&path), &[key.to_string()], &format!("rotating {} {}'s credential failed, and it may have changed: {why}", link.kind, link.r#ref), event);
                // On health as an interrupted one is: they may have stopped waiting for it
                // (`…/rotate` answers within a minute).
                if persons {
                    let kept = self.db.now_ms().map_err(Error::from).and_then(|now| self.db.write(|c| keep_may_have_changed(c, (project, slug, &path, key), &why, now)));
                    if let Err(e) = kept {
                        tracing::warn!(%project, env = %slug, %key, "keeping a rotation's outcome failed: {e}");
                    }
                }
                Err(error)
            }
            Mode::Dynamic => Err(Error::BadRequest(format!("{key} is dynamic: every resolve issues a fresh credential"))),
            Mode::Managed if link.kind == crate::public_certs::KIND && !stored => {
                let name = provider.name(&link.r#ref).unwrap_or_else(|| link.r#ref.clone());
                let mut warnings = vec![];
                // A leaked private key: its certificate is revoked at the CA first (a compromised
                // key is worse than a short gap), then renewed. The leak's claim runs this once.
                let leaked = state.as_ref().and_then(|s| s.get("handle")).and_then(|h| h.get("serial")).and_then(Json::as_str).filter(|_| leak);
                // A leak the renewal cap holds revokes nothing: a revoked certificate with no
                // replacement is the outage the cap is for (a report checks this first too).
                if leak {
                    let now = self.db.now_ms()?;
                    if let Some((name, next)) = self.db.read(|c| crate::public_certs::leak_renewal_held(c, &env.id, &path, key, now))? {
                        return Err(Error::TooMany(crate::public_certs::leak_held_why(&name, next)));
                    }
                }
                // The certificate other environments serve (production's, often): revoked at the CA
                // only for someone who could link it, the reporter and whoever rotates; else the
                // revocation is held for an admin (Health, `…/revoke`) and only a renewal goes on.
                let may_revoke = revoke && self.may_revoke_link(project, slug, &link, caller)?;
                let hold = (!may_revoke).then(|| format!("{key} leaked from {slug}, reported by someone who may not reveal it in every environment that holds {name}: an admin revokes it (…/revoke)"));
                let revoked = leaked.map(|serial| self.revoke_serial(project, &link.r#ref, serial, crate::public_certs::RevokeReason::KeyCompromise, caller, hold.as_deref()).map(|()| serial));
                if let Some(Ok(serial)) = &revoked {
                    warnings.push(match hold {
                        Some(_) => format!("held the revocation of {name}'s certificate {serial} for an admin: whoever reported the leak may not reveal it in every environment that holds it"),
                        None => format!("revoked {name}'s certificate {serial} at the CA"),
                    });
                }
                self.request_renewal(project, &link.r#ref, caller, if leak { crate::public_certs::Renewal::Leak } else { crate::public_certs::Renewal::Asked })?;
                if let Some(Err(e)) = revoked {
                    return Err(e);
                }
                warnings.push(format!("roll is ordering a new certificate for {name}: {key} gets it once the CA issues it (rotation.succeeded), within minutes"));
                Ok(Applied { change: None, items: vec![], warnings, request: None, pending: None })
            }
            Mode::Managed => {
                // A link that asks more than writing the key (a CA's certificate) is re-issued only
                // while whoever wrote it still reaches that, as they are now: a scheduled run or a
                // writer's `…/rotate` never stands in for them. Refused before anything's issued,
                // and kept for health as a failing rotation until the link is written again.
                let needs = self.link_needs(project, slug, &link)?;
                if !needs.is_empty() && !self.maker_reaches(&linked_by, &needs)? {
                    let why = format!("{linked_by} linked {key} to {} {} and may no longer link it: no new certificate is issued until someone who may links it again", link.kind, link.r#ref);
                    self.note_rotation(project, slug, &path, key, Some(&why), leak);
                    return Err(Error::Conflict("relink", why));
                }
                // Another product's resource (a bucket's key, a database's role): issued again only
                // while whoever linked it may still do that on the resource, as they are now. A
                // leak's rotation goes on: ending a leaked credential comes first.
                if !leak && !self.linker_reaches(&linked_by, &link)? {
                    let why = crate::read::lapsed(&linked_by, &link);
                    self.note_rotation(project, slug, &path, key, Some(&why), leak);
                    return Err(Error::Conflict("relink", why));
                }
                let cred = self.links.credential(&link).unwrap_or("default").to_string();
                let old = state.as_ref().and_then(|s| s.get("credential")).and_then(Json::as_str).map(String::from);
                // A leak's rotation is asked with no grace: a vendor that ends the old credential
                // itself (Paddle's self-rotating keys) ends it at once. And it's marked a leak's: a
                // vendor with no free slot (Cognito's) may delete the leaked one first, which a
                // configured grace of 0 alone never allows.
                let mut asked = link.clone();
                if leak {
                    asked.options.insert("grace_minutes".into(), serde_json::json!(0));
                    asked.options.insert(crate::links::LEAK.into(), serde_json::json!(true));
                }
                let supersedes = provider.supersedes(&link);
                // The keys it rewrites: those on the credential in its folder (or the environment's,
                // [`Secrets::shared_within`]). A leak's, every key on it: a credential two folders
                // shared before credentials were per folder ends everywhere (docs/secrets.md).
                let within = if leak { None } else { self.shared_within(&link, &path) };
                // Asked before issuing too: a self-rotating vendor's issue already ends the old key.
                let shared = self.db.read(|c| sharing(c, &env.id, &path, key, old.as_deref(), within))?;
                reaches_sharing(caller, project, slug, &path, key, &shared, leak)?;
                let now = self.db.now_ms()?;
                let issued = match provider.issue(&link.r#ref, &cred, &asked, &format!("roll secrets {slug} {key} (rotated)"), None) {
                    Ok(issued) => issued,
                    // A rotator refused its own new value (rotators.rs, the test step): revoked
                    // already, the old value stays, and health lists it until a rotation works.
                    Err(Error::Conflict(crate::rotators::TEST_FAILED, why)) => {
                        self.note_rotation(project, slug, &path, key, Some(&why), leak);
                        self.audit_now(project, caller, "secrets.rotator_test_failed", Some(slug), Some(&path), &[key.to_string()], &format!("{key}'s new value failed its rotator's test, so it wasn't served: {why}"));
                        return Err(Error::Conflict(crate::rotators::TEST_FAILED, why));
                    }
                    Err(e) => return Err(e),
                };
                let handle = issued.handle.clone();
                let parts = issued.parts.clone();
                let new_state = seal_parts(&dek, project, issued, now);
                let res = self.db.write(|c| {
                    let env = envs::by_slug(c, project, slug)?;
                    // The claim: the credential is still the one this rotation replaces. If another
                    // rotation (a user, another node's sweeper) won, this one's credential is revoked,
                    // unless each new credential ends the one before it (Paddle's): then this one is
                    // the newest, as the vendor's claim was held through the other's write, and the
                    // only one still working, so it replaces what the other stored. Only that: a
                    // link or a value a person changed since is left alone.
                    let now_row: Option<(Option<String>, Option<String>, String)> =
                        c.query_row("SELECT link, link_state, fp FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, &path, key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
                    let (now_link, now_state, now_fp) = now_row.unwrap_or_default();
                    let now_state = now_state.and_then(|s| serde_json::from_str::<Json>(&s).ok());
                    let now_cred = now_state.as_ref().and_then(|s| s.get("credential")).and_then(Json::as_str).map(String::from);
                    let raced = |s: &Json| {
                        let claim = |h: &Json| h.get("claim").and_then(Json::as_i64);
                        now_link.as_deref().and_then(|l| serde_json::from_str::<Link>(l).ok()).as_ref() == Some(&link)
                            && matches!((s.get("handle").and_then(claim), claim(&handle)), (Some(theirs), Some(ours)) if theirs <= ours)
                            && crate::write::open_parts(&dek, project, s).ok().and_then(|p| p.get(&link.field).map(|v| dek.fingerprint(v.expose()))) == Some(now_fp.clone())
                    };
                    let replacing = match now_cred {
                        now_cred if now_cred == old => old.clone(),
                        Some(now_cred) if supersedes && now_state.as_ref().is_some_and(raced) => Some(now_cred),
                        _ => return Err(Error::Conflict("stale", format!("{key} was rotated or changed meanwhile"))),
                    };
                    let sharing = sharing(c, &env.id, &path, key, replacing.as_deref(), within)?;
                    reaches_sharing(caller, project, slug, &path, key, &sharing, leak)?;
                    let mut items = vec![];
                    for (p, k, l) in sharing {
                        let l: Link = serde_json::from_str(&l).map_err(|_| Error::Internal("a stored link isn't JSON".into()))?;
                        let v = parts.get(&l.field).cloned().ok_or_else(|| Error::Link(format!("{} didn't issue {}", l.kind, l.field)))?;
                        items.push(Item { path: p, key: k, owner: String::new(), action: ItemAction::Set { value: Some(v), comment: None, tags: None, link: None, link_state: Some(new_state.clone()), expires_at: None } });
                    }
                    // The keys holding the credential, by folder: the feed shows each reader only
                    // the folders it may read (events.rs, `readable`).
                    let mut sharing_by_folder: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
                    for i in &items {
                        sharing_by_folder.entry(i.path.as_str()).or_default().push(i.key.as_str());
                    }
                    let shared = serde_json::json!(sharing_by_folder);
                    let r = crate::write::apply(c, &dek, self.keys()?, &env, &items, crate::write::Via::Rotation, &format!("rotated {} {}", link.kind, link.r#ref), caller, now)?;
                    // The partner of `rotation.failed`, in the rotation's own transaction (its
                    // value change is the row before, `secret.changed` via rotation).
                    let version: i64 = c.query_row("SELECT version FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, &path, key], |x| x.get(0))?;
                    let mut data = serde_json::json!({ "mode": "managed", "version": version, "change": r.0.seq, "scheduled": caller.principal == ROTATION });
                    if items.len() > 1 {
                        data["sharing"] = shared;
                    }
                    if leak {
                        data["via"] = serde_json::json!("leak");
                        data["grace_minutes"] = serde_json::json!(0);
                    }
                    // Off a public certificate roll revoked (a leak's, or by hand): say which.
                    if let Some(serial) = state.as_ref().and_then(|s| s.get("handle")).and_then(|h| h.get("serial")).and_then(Json::as_str).filter(|_| link.kind == crate::public_certs::KIND)
                        && crate::public_certs::revoked(c, &link.r#ref, serial)?
                    {
                        data["revoked"] = serde_json::json!(serial);
                    }
                    let event = crate::events::Event::new(crate::events::Kind::RotationSucceeded, data);
                    crate::audit::record_event(c, self.keys()?, project, caller, "secrets.rotation_succeeded", Some(slug), Some(&path), &[key.to_string()], &format!("rotated {key} to version {version}"), now, event)?;
                    // A leak's rotation request still waiting for this credential has nothing
                    // left to do: the leaked one is retired now, with its grace.
                    if caller.principal == ROTATION {
                        let leaked = old.as_ref().map_or_else(|| format!("key:{path}:{key}"), |o| format!("cred:{o}"));
                        crate::requests::close_superseded(c, self.keys()?, project, &env, &leaked, version, caller, now)?;
                    }
                    if let (None, Some(h)) = (&old, state.as_ref().and_then(|s| s.get("handle"))) {
                        retire(c, &env, &link, h, &[(path.clone(), key.to_string(), version - 1)], &caller.principal, now + link.grace_minutes() as i64 * 60_000, now)?;
                    }
                    // A leaked credential gets no grace: its retirement (above, or the change's
                    // own) is due now, and revoked once this commits.
                    let due: Vec<String> = match state.as_ref().and_then(|s| s.get("handle")).filter(|_| leak) {
                        Some(h) => {
                            let h = crate::json(h);
                            c.execute("UPDATE leases SET expires_at = ? WHERE env_id = ? AND kind = 'retired' AND revoked_at IS NULL AND handle = ?", params![now, env.id, h])?;
                            c.query("SELECT id FROM leases WHERE env_id = ? AND kind = 'retired' AND revoked_at IS NULL AND handle = ?", params![env.id, h], |r| r.get(0))?
                        }
                        None => vec![],
                    };
                    Ok::<_, Error>((r, due))
                });
                provider.settled(&link.r#ref, &handle);
                match res {
                    Ok(((change, mut items), due)) => {
                        for id in due {
                            if let Err(e) = self.revoke_one(&id) {
                                tracing::warn!(%project, env = %slug, %key, "revoking a leaked credential failed (the sweeper retries): {e}");
                            }
                        }
                        // The other keys it rewrote are named (with fingerprints) only to a reader.
                        items.retain(|d| (d.path == path && d.key == key) || caller.allows(Action::Read, &Scope::at(project, slug, &d.path).key(&d.key)));
                        Ok(Applied { change: Some(change), items, warnings: vec![], request: None, pending: None })
                    }
                    Err(e) => {
                        let _ = provider.revoke(&link.r#ref, &handle);
                        let _ = env;
                        Err(e)
                    }
                }
            }
        }
    }

    /// One pass of all background work: [`Secrets::sweep_local`], [`Secrets::sweep_outbound`],
    /// then [`Secrets::sweep_sinks`].
    pub fn sweep(&self) -> Result<Swept> {
        let mut out = self.sweep_local()?;
        let o = self.sweep_outbound()?;
        out.synced += o.synced;
        out.failed += o.failed;
        out.failed += self.sweep_sinks()?.failed;
        let r = self.sweep_rotations()?;
        out.rotated += r.rotated;
        out.failed += r.failed;
        Ok(out)
    }

    /// Rotations that wait on a product (a live link's resource; roll apps may redeploy for 15
    /// minutes), apart from the other background work so they never hold it up: both halves of
    /// it, one after the other ([`Secrets::sweep_lapsed_rotations`], then
    /// [`Secrets::sweep_leak_rotations`]). rolld runs the halves as sweepers of their own.
    pub fn sweep_rotations(&self) -> Result<Swept> {
        let mut out = self.sweep_lapsed_rotations()?;
        let r = self.sweep_leak_rotations()?;
        out.rotated += r.rotated;
        out.failed += r.failed;
        Ok(out)
    }

    /// Rotations whose node stopped midway: live ones, recorded as ones that may have changed the
    /// credential, then leaks' claims, back to the queue (in that order, so a leak's own rotation
    /// that may have happened moves its credential on first). Never waits on a product.
    pub fn sweep_lapsed_rotations(&self) -> Result<Swept> {
        let mut out = Swept::default();
        match self.sweep_interrupted_rotations() {
            Ok(n) => out.failed += n,
            Err(e) => tracing::warn!("recording live rotations whose node stopped failed: {e}"),
        }
        if let Err(e) = self.requeue_lapsed_leaks() {
            tracing::warn!("putting leak rotations whose node stopped back in the queue failed: {e}");
        }
        Ok(out)
    }

    /// Leaked live links' rotations ([`Secrets::respond`] queues them), oldest first, at most one
    /// per project in flight: each waits on its product. rolld runs a few of these concurrently.
    pub fn sweep_leak_rotations(&self) -> Result<Swept> {
        let (rotated, failed) = self.rotate_queued_leaks()?;
        Ok(Swept { rotated, failed, ..Swept::default() })
    }

    /// Background work in roll: expired leases and environments, due rotations, expired shares,
    /// retention and old audit rows.
    pub fn sweep_local(&self) -> Result<Swept> {
        let mut out = Swept::default();
        if let Err(e) = self.forget_read_counts() {
            tracing::warn!("forgetting old read counts failed: {e}");
        }
        if let Err(e) = self.forget_scan_counts() {
            tracing::warn!("forgetting old scan counts failed: {e}");
        }
        let now = self.db.now_ms()?;
        // Expired leases: dynamic credentials and retired managed ones.
        let due = self.db.read(|c| c.query("SELECT id FROM leases WHERE revoked_at IS NULL AND expires_at <= ? LIMIT 200", [now], |r| r.get::<_, String>(0)))?;
        for id in due {
            match self.revoke_one(&id) {
                Ok(true) => out.revoked += 1,
                Ok(false) => {}
                Err(e) => {
                    out.failed += 1;
                    tracing::warn!(lease = %id, "revoking an expired lease failed: {e}");
                }
            }
        }
        // Deleted projects: past their recovery window, the audit chain closed, then purged; their
        // key and registries once their last credential is revoked (deleted.rs).
        if let Err(e) = self.sweep_deleted() {
            tracing::warn!("purging deleted projects failed: {e}");
        }
        // ACME's used nonces, old orders and expired certificates' rows.
        if let Err(e) = self.sweep_acme() {
            tracing::warn!("sweeping ACME's nonces and orders failed: {e}");
        }
        // EST certificates' rows past their end.
        if let Err(e) = self.sweep_est() {
            tracing::warn!("sweeping EST's certificates failed: {e}");
        }
        // Expired ephemeral environments.
        let expired: Vec<(String, String)> = self.db.read(|c| {
            c.query(&format!("SELECT project_id, slug FROM environments WHERE kind = 'ephemeral' AND expires_at IS NOT NULL AND expires_at <= ? AND {} LIMIT 100", crate::deleted::live("environments.project_id")), [now], |r| Ok((r.get(0)?, r.get(1)?)))
        })?;
        let sweeper = Caller::consumer("roll:sweeper");
        for (project, slug) in expired {
            match self.delete_environment(&project, &slug, None, &sweeper) {
                Ok(_) | Err(Error::NotFound(_)) => out.expired += 1,
                Err(e) => {
                    out.failed += 1;
                    tracing::warn!(%project, env = %slug, "deleting an expired environment failed: {e}");
                }
            }
        }
        // Managed links due for rotation (one per credential).
        let managed: Vec<(String, String, String, String, String, String)> = self.db.read(|c| {
            c.query(
                &format!("SELECT s.project_id, e.slug, s.path, s.key, s.link, s.link_state FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.link LIKE '%\"mode\":\"managed\"%' AND s.link LIKE '%rotate_days%' AND s.link_state IS NOT NULL AND {}", crate::deleted::live("s.project_id")),
                (),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
        })?;
        let mut seen = std::collections::BTreeSet::new();
        for (project, slug, path, key, link, state) in managed {
            let (Ok(link), Ok(state)) = (serde_json::from_str::<Link>(&link), serde_json::from_str::<Json>(&state)) else { continue };
            let Some(next) = state.get("issued_at").and_then(Json::as_i64).and_then(|at| link.next_rotation(at, now)) else { continue };
            let cred = state.get("credential").and_then(Json::as_str).unwrap_or_default().to_string();
            // Due, and with a window, inside it now (`next_rotation` is its next opening otherwise),
            // and not rewritten already by this pass's rotation of a key sharing its credential.
            if next > now || !self.first_of(&mut seen, &project, &slug, &path, &key, &cred)? {
                continue;
            }
            match self.rotate(&project, &slug, &path, &key, &Caller::consumer(ROTATION)) {
                Ok(_) => out.rotated += 1,
                Err(e) => {
                    out.failed += 1;
                    tracing::warn!(%project, env = %slug, %key, "a scheduled rotation failed: {e}");
                    self.note_rotation(&project, &slug, &path, &key, Some(&e.to_string()), false);
                }
            }
        }
        self.expire_shares()?;
        self.expire_value_requests()?;
        self.reseal_keys();
        self.rekey_data_keys();
        self.sweep_identity_logins()?;
        if let Err(e) = self.sweep_machine_chains() {
            tracing::warn!("sweeping machine chains failed: {e}");
        }
        self.sweep_retention()?;
        self.sweep_reminders()?;
        self.sweep_alerts()?;
        if let Err(e) = self.sweep_intercept_cas() {
            tracing::warn!("sweeping interception CAs failed: {e}");
        }
        // Placeholders' quiet counts, and their rows a day past their end.
        if let Err(e) = self.sweep_placeholders() {
            tracing::warn!("sweeping placeholders failed: {e}");
        }
        if let Err(e) = self.end_decoys() {
            tracing::warn!("revoking ended decoys failed: {e}");
        }
        if let Err(e) = self.end_revoked_decoys() {
            tracing::warn!("ending decoys revoked in roll access failed: {e}");
        }
        // The issuer key's rotation (issuer.rs).
        // Encryption keys whose auto_rotate_period is due (transit.rs).
        if let Err(e) = self.sweep_transit_rotations() {
            tracing::warn!("rotating encryption keys on their schedule failed: {e}");
        }
        if let Err(e) = self.sweep_issuer() {
            tracing::warn!("rotating roll's OIDC issuer key failed: {e}");
        }
        // The digest key's, before the digests it signs (audit_key.rs).
        if let Err(e) = self.sweep_audit_key() {
            tracing::warn!("rotating the audit log's digest key failed: {e}");
        }
        // Digests of the audit log, and its retention (at a digest: audit.rs).
        if let Err(e) = self.sweep_audit_chain(crate::audit::RETENTION_DAYS * 86_400_000) {
            tracing::warn!("signing the audit log's digests failed: {e}");
        }
        // Lasting access's last uses, and its ends: mailed a week before, audited when passed.
        if let Err(e) = self.sweep_lasting() {
            tracing::warn!("sweeping lasting access's uses and ends failed: {e}");
        }
        Ok(out)
    }

    /// Background work that waits on the network outside roll: approval notices, syncs and
    /// scheduled backups. A separate task in rolld, so a slow platform never holds up leases or
    /// rotation. Audit sinks have tasks of their own ([`Secrets::sweep_sinks`]), so a slow SIEM
    /// holds up none of this.
    pub fn sweep_outbound(&self) -> Result<Swept> {
        let mut out = Swept::default();
        let (_, failed) = self.sweep_notices()?;
        out.failed += failed;
        let (synced, failed) = self.sweep_syncs()?;
        out.synced += synced;
        out.failed += failed;
        let (_, failed) = self.sweep_backups()?;
        out.failed += failed;
        Ok(out)
    }
}

impl Secrets {
    /// After a deployment-key rotation, every data key sealed by the previous key is resealed with
    /// the current one, and which key seals it recorded (`projects.kek_id`, what health counts):
    /// ordinary and customer-wrapped ones, deleted projects' in their window too (through the
    /// stored key, not the workspace), so nobody has to read every project before the previous key
    /// can go. Bounded passes: [`RESEAL_PER_PASS`] rows, at most [`RESEAL_KMS_PER_PASS`] of them
    /// asking KMS. Each row is claimed in a write first, as the other sweeps claim theirs, so two
    /// nodes don't both ask KMS for it; a key that doesn't open (or KMS refuses) is tried again
    /// once its claim lapses. The issuer's and the digest keys' data keys are resealed here too.
    pub(crate) fn reseal_keys(&self) {
        let Ok(keys) = self.keys() else { return };
        for (what, res) in [("the issuer's", if self.clouds.is_some() { crate::issuer::reseal(&self.db, keys, true) } else { Ok(0) }), ("the audit log's digest", crate::audit_key::reseal(&self.db, keys, true))] {
            if let Err(e) = res {
                tracing::warn!("resealing {what} keys after a rotation: {e}");
            }
        }
        let Ok(now) = self.db.now_ms() else { return };
        let lapsed = now - RESEAL_CLAIM_MS;
        let rows: Vec<(String, String)> = self
            .db
            .read(|c| c.query("SELECT project_id, dek FROM projects WHERE (kek_id IS NULL OR kek_id <> ?) AND COALESCE(resealing_at, 0) < ? LIMIT ?", params![keys.current_id(), lapsed, RESEAL_PER_PASS], |r| Ok((r.get(0)?, r.get(1)?))))
            .unwrap_or_default();
        let mut asked_kms = 0;
        for (project, sealed) in rows {
            if sealed.starts_with("kms:") {
                if asked_kms == RESEAL_KMS_PER_PASS {
                    continue;
                }
                asked_kms += 1;
            }
            let claimed = self.db.write(|c| c.execute("UPDATE projects SET resealing_at = ? WHERE project_id = ? AND dek = ? AND COALESCE(resealing_at, 0) < ?", params![now, project, sealed, lapsed]));
            if !matches!(claimed, Ok(1)) {
                continue;
            }
            // Opening it reseals it when the previous key sealed it (and records the current key);
            // one that's still as it was opened with the key it records now.
            let res = self.open_key(&project, sealed.clone()).and_then(|_| {
                let id = crate::kms::sealed_by(&sealed).unwrap_or_else(|| keys.current_id().to_string());
                Ok(self.db.write(|c| c.execute("UPDATE projects SET kek_id = ? WHERE project_id = ? AND dek = ?", params![id, project, sealed]))?)
            });
            if let Err(e) = res {
                tracing::warn!(%project, "resealing a project's data key after a rotation: {e}");
            }
        }
    }

    /// Whether a pass that rotates each managed credential once (scheduled rotations, renewed
    /// certificates, recoveries) rotates `key`, on credential `cred`: the first key of it, or one
    /// that still holds it after the others' rotations (a credential two folders shared from before
    /// credentials were per folder: each folder's rotation rewrites only its own keys).
    pub(crate) fn first_of(&self, seen: &mut std::collections::BTreeSet<String>, project: &str, slug: &str, path: &str, key: &str, cred: &str) -> Result<bool> {
        if seen.insert(cred.to_string()) {
            return Ok(true);
        }
        let state: Option<String> = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            Ok::<_, Error>(c.query_row("SELECT link_state FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, path, key], |r| r.get(0)).optional()?.flatten())
        })?;
        Ok(state.and_then(|s| serde_json::from_str::<Json>(&s).ok()).is_some_and(|s| s.get("credential").and_then(Json::as_str) == Some(cred)))
    }
}

/// [`Secrets::managed_where`] on `c` (inside a write that retires them).
pub(crate) fn managed_in(c: &code_sql::Conn<'_>, cond: &str, arg: &str) -> Result<Vec<(Link, Json)>> {
    let rows = c.query(&format!("SELECT link, link_state FROM secrets WHERE link_state IS NOT NULL AND {cond}"), [arg], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut seen = std::collections::BTreeSet::new();
    Ok(rows
        .into_iter()
        .filter_map(|(l, s)| Some((serde_json::from_str::<Link>(&l).ok()?, serde_json::from_str::<Json>(&s).ok()?)))
        .filter(|(_, s)| s.get("credential").and_then(Json::as_str).is_some_and(|c| seen.insert(c.to_string())))
        .collect())
}

/// The secrets of environment `env` that a rotation of `key` rewrites: every one on credential
/// `cred` in folder `within` (any folder: none), `key` alone without one, as `(path, key, link)`.
/// A credential shared across folders before they were split (docs/secrets.md) keeps working for
/// the other folders, and is retired once none holds it.
fn sharing(c: &code_sql::Conn<'_>, env: &str, path: &str, key: &str, cred: Option<&str>, within: Option<&str>) -> Result<Vec<(String, String, String)>> {
    let held = |cred: &str| format!("%\"credential\":\"{cred}\"%");
    let row = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
    Ok(match (cred, within) {
        (Some(cred), Some(within)) => c.query("SELECT path, key, link FROM secrets WHERE env_id = ? AND path = ? AND link_state LIKE ?", [env, within, &held(cred)], row)?,
        (Some(cred), None) => c.query("SELECT path, key, link FROM secrets WHERE env_id = ? AND link_state LIKE ?", [env, &held(cred)], row)?,
        (None, _) => c.query("SELECT path, key, link FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [env, path, key], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default()))
        })?,
    })
}

/// A rotation rewrites every key on the credential, so its caller needs write on each, like any
/// other write of them. A leak's is roll's (its request was): the leaked credential goes
/// everywhere. The refusal says how many keys, never which: they may be past the caller's reach.
fn reaches_sharing(caller: &Caller, project: &str, env: &str, path: &str, key: &str, sharing: &[(String, String, String)], leak: bool) -> Result<()> {
    if leak || sharing.iter().all(|(p, k, _)| caller.allows(Action::Write, &Scope::at(project, env, p).key(k))) {
        return Ok(());
    }
    let others = sharing.iter().filter(|(p, k, _)| !(p == path && k == key)).count();
    let (n, share) = if others == 1 { ("1 other key".to_string(), "shares") } else { (format!("{others} other keys"), "share") };
    Err(Error::Forbidden(format!("{n} {share} {key}'s credential: rotating it rewrites them too, so it needs write on each")))
}
