//! The audit log (docs/secrets.md, "Audit log"): every write and every read of values, with who,
//! where and which keys; never a value. Each project's rows form a hash chain with signed digests
//! (roll-secrets-chain, docs/secrets.md "Tamper evidence").

use crate::access::{Action, Caller, Scope};
use crate::chain::{self, Digest, Gap, Verification, Walk};
use crate::crypto::Keyring;
use crate::events::Event;
use crate::{Error, Result, Secrets, from_json, json};
use code_sql::{Conn, OptionalExtension, params};
use std::sync::Arc;

use serde::Deserialize;

/// How long rows are kept.
pub const RETENTION_DAYS: i64 = 400;

pub use crate::chain::AuditEntry;

pub(crate) const COLUMNS: &str = "id, at, actor, action, env, path, keys, summary, ip, approval, seq, hash, digest, as_operator";

pub(crate) fn row(r: &code_sql::Row<'_>) -> code_sql::Result<AuditEntry> {
    Ok(AuditEntry {
        id: r.get(0)?,
        at: r.get(1)?,
        actor: r.get(2)?,
        action: r.get(3)?,
        environment: r.get(4)?,
        path: r.get(5)?,
        keys: from_json(&r.get::<_, String>(6)?),
        summary: r.get(7)?,
        ip: r.get(8)?,
        approval: r.get::<_, Option<String>>(9)?.and_then(|a| serde_json::from_str(&a).ok()),
        seq: r.get(10)?,
        hash: r.get(11)?,
        digest: r.get(12)?,
        as_operator: r.get::<_, Option<i64>>(13)?.is_some_and(|v| v != 0),
    })
}

pub(crate) const SCHEMA: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS audit_seq ON audit (project_id, seq);
CREATE INDEX IF NOT EXISTS audit_digests ON audit (project_id, at) WHERE action = 'audit.digest';
CREATE INDEX IF NOT EXISTS audit_backups ON audit (project_id) WHERE action = 'project.backup';
CREATE TABLE IF NOT EXISTS audit_heads (
    project_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    hash TEXT NOT NULL,
    at INTEGER NOT NULL,
    digest_seq INTEGER NOT NULL,
    digest_at INTEGER NOT NULL,
    start_seq INTEGER NOT NULL
) WITHOUT ROWID;
-- `GET …/audit` pages a project's rows newest first.
CREATE INDEX IF NOT EXISTS audit_project_id ON audit (project_id, id);
-- Each chained row's keys, written with the row (`append`): `GET …/audit?key=` reads one key's
-- rows without scanning the project's.
CREATE TABLE IF NOT EXISTS audit_key_rows (
    project_id TEXT NOT NULL,
    key TEXT NOT NULL,
    row_seq INTEGER NOT NULL,
    PRIMARY KEY (project_id, key, row_seq)
) WITHOUT ROWID;
";

/// Fill `audit_key_rows` from the chained rows written before it (a migration, once).
pub(crate) fn backfill_key_rows(c: &Conn<'_>) -> code_sql::Result<()> {
    let mut after = 0i64;
    loop {
        let rows: Vec<(i64, String, i64, String)> = c.query("SELECT id, project_id, seq, keys FROM audit WHERE id > ? AND seq IS NOT NULL AND keys <> '[]' ORDER BY id LIMIT 5000", [after], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let Some(last) = rows.last().map(|r| r.0) else { return Ok(()) };
        for (_, project, seq, keys) in &rows {
            for key in from_json::<Vec<String>>(keys) {
                c.execute("INSERT INTO audit_key_rows (project_id, key, row_seq) VALUES (?, ?, ?) ON CONFLICT (project_id, key, row_seq) DO NOTHING", params![project, key, seq])?;
            }
        }
        after = last;
    }
}

/// A new project's head, MACed, before its first row: from then on a missing head is a break
/// ([`append`] won't start another, `verify` reports it).
pub(crate) fn start_head(c: &Conn<'_>, mac: &Keyring, project: &str, now: i64) -> Result<()> {
    let tag = mac.audit_mac(&head_msg(project, 0, "", 1));
    c.execute("INSERT INTO audit_heads (project_id, seq, hash, at, digest_seq, digest_at, start_seq, mac, event_seq) VALUES (?, 0, '', ?, 0, 0, 1, ?, 0) ON CONFLICT (project_id) DO NOTHING", params![project, now, tag])?;
    Ok(())
}

/// A head for every project from before heads were made with the project (a migration, once, at
/// the first start with the deployment key): deleted ones' logs are closed, and any without rows
/// starts empty. A project with rows but no head (one whose rows were all unchained) starts its
/// chain where it is.
pub(crate) fn head_every_project(c: &Conn<'_>, mac: &Keyring) -> Result<()> {
    let now = code_sql::now_ms();
    let missing: Vec<String> = c.query("SELECT project_id FROM projects p WHERE closed_at IS NULL AND NOT EXISTS (SELECT 1 FROM audit_heads h WHERE h.project_id = p.project_id)", (), |r| r.get(0))?;
    for project in missing {
        start_head(c, mac, &project, now)?;
    }
    Ok(())
}

/// Whether `project` already has a log a missing head would hide: changes, or chained rows.
fn has_history(c: &Conn<'_>, project: &str) -> Result<bool> {
    let changes: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
    Ok(changes > 0 || c.query_row("SELECT 1 FROM audit WHERE project_id = ? AND seq IS NOT NULL LIMIT 1", [project], |r| r.get::<_, i64>(0)).optional()?.is_some())
}

/// What the head's MAC covers ([`Keyring::audit_mac`]): the project, the chain's last row and its
/// hash, and where the log starts. A database writer can recompute every hash, but without the
/// deployment key can't move the head back after cutting rows from the end, or forward over rows it
/// rewrote, or move where the log starts. Its own label, so a MAC of anything else never passes.
fn head_msg(project: &str, seq: i64, hash: &str, start: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + project.len() + hash.len());
    for part in ["roll-secrets:audit-head:v1", project, hash] {
        out.extend_from_slice(&(part.len() as u64).to_be_bytes());
        out.extend_from_slice(part.as_bytes());
    }
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&start.to_be_bytes());
    out
}

/// How old the newest digest may be before `verify` calls the log `stale`: the sweeper signs every
/// chain hourly, moved or not, so an older one means rows after it can't be vouched for (cut from
/// the end and the head put back from a copy) or the signer stopped.
pub const STALE_MS: i64 = 2 * chain::DIGEST_EVERY_MS;

#[derive(Debug, Default, Deserialize)]
pub struct AuditFilter {
    pub env: Option<String>,
    pub key: Option<String>,
    pub actor: Option<String>,
    pub action: Option<String>,
    pub before: Option<i64>,
    /// Rows at or after this time (unix ms).
    pub since: Option<i64>,
    pub limit: Option<i64>,
    /// `csv` or `jsonl`: an export (up to 10,000 rows) instead of JSON.
    pub format: Option<String>,
    /// `false` leaves out roll's signed digests (`audit.digest`, hourly for every chain).
    pub digests: Option<bool>,
}

/// A row to append: the entry, its event for the feed (events.rs), and `personal_of`: whose
/// personal value the row's write was (`usr_…`; [`Row::personal_of`]). It's a column beside the
/// row, not part of it (the chain's canonical form, the entry and exports don't carry it): the
/// reads leave the row out for everyone else.
///
/// The `taken_by` column beside it is only read: before the actor named an admin account's person
/// ([`entry`]), it said who took a backup or ran a verify from one, where the actor said
/// `operator` (`Secrets::backups_taken` reads it for those rows).
type New = (AuditEntry, Option<Event>, Option<String>);

/// One of a change's audit rows ([`record_rows`]).
pub(crate) struct Row {
    pub keys: Vec<String>,
    pub summary: String,
    pub event: Option<Event>,
    /// The person whose personal values these keys are, when they are: the row is theirs alone,
    /// as the values and the change are. A personal value's key is named to nobody else, and the
    /// chain covers every field of a row, so the row is left out whole ([`Secrets::audit`]) and
    /// never answered in part. Only the deployment's own token reads every row
    /// ([`Caller::bare_operator`]): its export is the one that verifies without a gap.
    pub personal_of: Option<String>,
}

/// A change's rows, in order, in the caller's transaction: one head update for all of them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_rows(c: &Conn<'_>, mac: &Keyring, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, rows: Vec<Row>, now: i64) -> Result<()> {
    let entries: Vec<New> = rows.into_iter().map(|r| (entry(caller, action, env, path, &r.keys, &r.summary, now), r.event, r.personal_of)).collect();
    append(c, mac, project, &entries, None).map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record(c: &Conn<'_>, mac: &Keyring, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str, now: i64) -> Result<()> {
    append(c, mac, project, &[(entry(caller, action, env, path, keys, summary, now), None, None)], None).map(|_| ())
}

/// [`record`] a row the events feed carries as `event` (events.rs): the feed's `seq` is the row's.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_event(c: &Conn<'_>, mac: &Keyring, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str, now: i64, event: Event) -> Result<()> {
    append(c, mac, project, &[(entry(caller, action, env, path, keys, summary, now), Some(event), None)], None).map(|_| ())
}

/// The row for what `caller` did. Its actor is who did it ([`Caller::did`]): an admin account's
/// session is its person, flagged `as_operator` (the chain's v2 form), never `operator`, which
/// every admin account and the deployment's token share. So read alerts, reach, insights, backups
/// and offboarding count and name each admin, and so do the feed, sinks and exports. Rows from
/// before say `operator` for all of them; their readers take them as they are.
fn entry(caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str, now: i64) -> AuditEntry {
    let actor = caller.did();
    AuditEntry {
        at: now,
        actor: actor.into(),
        as_operator: caller.principal == "operator" && actor != "operator",
        action: action.into(),
        environment: env.map(Into::into),
        path: path.map(Into::into),
        keys: keys.iter().take(200).cloned().collect(),
        summary: summary.into(),
        ip: caller.ip.clone(),
        approval: caller.approval.clone(),
        ..AuditEntry::default()
    }
}

/// Add rows to the end of `project`'s chain, in the caller's transaction: their numbers and the
/// hash before them come from the project's head, which this updates first. The head's row lock
/// (on Postgres a serializable write that loses it re-runs, a read-committed one waits for it) or
/// SQLite's one writer means two writers never take one number, and `audit_seq` refuses a second
/// row at one anyway. Every writer claims the chain first ([`Conn::claim`]): reads' batches queue
/// on it, and a write that lost to them gets its next attempt with them held off, so a stream of
/// reads can't starve a change. The head carries a MAC ([`head_msg`]), checked before it moves:
/// a head changed outside roll isn't MACed again, so it stays visibly broken and the sweeper won't
/// sign it. `start` moves where the log starts (retention's cut). Returns the last row's `seq`.
/// A row's event (events.rs) goes in the same INSERT: its feed position is the row's `seq`, taken
/// here from the head, so the feed's order is the chain's commit order.
fn append(c: &Conn<'_>, mac: &Keyring, project: &str, entries: &[New], start: Option<i64>) -> Result<i64> {
    type Head = (i64, String, i64, Option<String>);
    // A deleted project's log ends at its closing digest (deleted.rs): nothing goes after it, and
    // no fresh head starts. 410: a caller that only takes notes lets it pass.
    if c.query_row("SELECT closed_at FROM projects WHERE project_id = ?", [project], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten().is_some() {
        return Err(Error::Gone(format!("{project}'s audit log is closed: the project was deleted")));
    }
    let (n, at) = (entries.len() as i64, entries.last().map_or(0, |(e, ..)| e.at));
    c.claim(&format!("audit:{project}"))?;
    let take = |c: &Conn<'_>| -> Result<Option<Head>> {
        Ok(c.query("UPDATE audit_heads SET seq = seq + ?, at = ? WHERE project_id = ? RETURNING seq, hash, start_seq, mac", params![n, at, project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.pop())
    };
    let (last, prev, was_start, tag) = match take(c)? {
        Some(h) => h,
        None => {
            // Heads are made with their project: one gone from a project with history was
            // deleted outside roll, with or without its rows, and the log doesn't start again as
            // a new one. (A project an older node made gets its head with its first row.)
            if has_history(c, project)? {
                tracing::error!(project, "the audit log's head is gone from a project with history (deleted in the database): nothing is written to it");
                return Err(Error::Internal(format!("{project}'s audit log has no head but has history: it was deleted outside roll, and roll won't start a new log over it")));
            }
            let tag = mac.audit_mac(&head_msg(project, 0, "", 1));
            c.execute("INSERT OR IGNORE INTO audit_heads (project_id, seq, hash, at, digest_seq, digest_at, start_seq, mac, event_seq) VALUES (?, 0, '', ?, 0, 0, 1, ?, 0)", params![project, at, tag])?;
            take(c)?.ok_or_else(|| Error::Internal("the audit chain's head vanished".into()))?
        }
    };
    let first = last - n + 1;
    let intact = tag.is_some_and(|t| mac.audit_mac_ok(&head_msg(project, first - 1, &prev, was_start), &t));
    // A head MACed under a deployment key this node lacks (another node's, mid-rotation) isn't
    // broken: the write fails here, and the head stays as it was, for a node with that key.
    if !intact && !crate::unseal::recorded_is_ours(c, mac)? {
        return Err(Error::Unavailable(format!("{project}'s audit log was last written under a deployment key this node doesn't have (the store's recorded key isn't {} or its previous one): give it ROLL_SECRET_KEY and ROLL_SECRET_KEY_PREVIOUS as the other nodes have them", mac.current_id())));
    }
    if !intact {
        tracing::warn!(project, "the audit chain's head isn't one roll wrote (changed in the database): it stays broken and unsigned");
    }
    let start = start.unwrap_or(was_start);
    // Each row hashed onto the one before it.
    let mut hash = prev;
    type Linked<'a> = (AuditEntry, String, String, Option<String>, Option<&'static str>, Option<String>, &'a Option<String>);
    let linked: Vec<Linked<'_>> = entries
        .iter()
        .zip(first..)
        .map(|((e, event, personal_of), seq)| {
            let e = AuditEntry { seq: Some(seq), ..e.clone() };
            hash = chain::link(&hash, project, &e);
            let (keys, approval) = (json(&e.keys), e.approval.as_ref().map(json));
            (e, hash.clone(), keys, approval, event.as_ref().map(|v| v.kind.as_str()), event.as_ref().map(|v| v.data.to_string()), personal_of)
        })
        .collect();
    // The rows and the head's new hash in one round trip on Postgres.
    use code_sql::ValueRef::{Int, Null, Text};
    fn opt(v: &Option<String>) -> code_sql::ValueRef<'_> {
        v.as_deref().map_or(Null, Text)
    }
    let tag = intact.then(|| mac.audit_mac(&head_msg(project, last, &hash, start)));
    // The newest row that carries an event (`event_seq`): what a subscription waits on
    // (notifications.rs), so reads alone don't make every one due.
    let event_seq = linked.iter().rev().find(|l| l.4.is_some()).and_then(|l| l.0.seq);
    let rows = linked
        .iter()
        .map(|(e, hash, keys, approval, kind, data, personal_of)| {
            let kind = kind.map_or(Null, Text);
            vec![Text(project), Int(e.seq.unwrap_or(0)), Text(hash), Int(e.at), Text(&e.actor), Text(&e.action), opt(&e.environment), opt(&e.path), Text(keys), Text(&e.summary), opt(&e.ip), opt(approval), opt(&e.digest), kind, opt(data), opt(personal_of), if e.as_operator { Int(1) } else { Null }]
        })
        .collect();
    let keyed = linked.iter().flat_map(|(e, ..)| e.keys.iter().map(move |k| vec![Text(project), Text(k.as_str()), Int(e.seq.unwrap_or(0))])).collect();
    c.wake("roll_secrets_sinks");
    if event_seq.is_some() {
        c.wake("roll_secrets_notifications");
    }
    c.execute_pipeline(&[
        ("INSERT INTO audit (project_id, seq, hash, at, actor, action, env, path, keys, summary, ip, approval, digest, event, event_data, personal_of, as_operator) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)", rows),
        ("INSERT INTO audit_key_rows (project_id, key, row_seq) VALUES (?, ?, ?) ON CONFLICT (project_id, key, row_seq) DO NOTHING", keyed),
        ("UPDATE audit_heads SET hash = ?, start_seq = ?, mac = ?, event_seq = COALESCE(?, event_seq) WHERE project_id = ?", vec![vec![Text(&hash), Int(start), opt(&tag), event_seq.map_or(Null, Int), Text(project)]]),
    ])?;
    Ok(last)
}

/// Rows recorded at once by [`Secrets::audit_now`]: a transaction's worth.
const BATCH: usize = 256;

/// Reads waiting for their audit rows, per project. Every read of values is audited in its own
/// transaction, and each takes the project's head: one at a time, they'd queue on its row lock
/// (on Postgres, losers re-run). So they're group-committed: one waiting reader writes everyone's
/// rows in one transaction, in the order they came, while the next batch gathers. A project here
/// has a reader writing for it; it leaves when no one is waiting. Measured in docs/secrets.md
/// ("Tamper evidence").
#[derive(Default)]
pub(crate) struct Recorder(std::sync::Mutex<std::collections::HashMap<String, Vec<Waiting>>>);

struct Waiting {
    entry: AuditEntry,
    event: Option<Event>,
    turn: Arc<Turn>,
}

/// What a waiting reader is told: to write a batch (its own row first), or how its row went.
#[derive(Default)]
struct Turn {
    told: std::sync::Mutex<Option<Told>>,
    cv: std::sync::Condvar,
}

enum Told {
    Write(Vec<Waiting>),
    Done(std::result::Result<(), String>),
}

impl Turn {
    fn tell(&self, t: Told) {
        *self.told.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
        self.cv.notify_one();
    }

    fn wait(&self) -> Told {
        let mut told = self.told.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(t) = told.take() {
                return t;
            }
            told = self.cv.wait(told).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Secrets {
    /// Record a read in its own transaction. A read that can't be recorded still answers (the
    /// failure is logged): the database that would hold the row is the one that's failing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn audit_now(&self, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str) {
        self.audit_now_event(project, caller, action, env, path, keys, summary, None)
    }

    /// [`Secrets::audit_now`] with the row's event for the feed (events.rs).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn audit_now_event(&self, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str, event: Option<Event>) {
        if let Err(e) = self.try_audit(project, caller, action, env, path, keys, summary, event) {
            tracing::error!(project, action, "recording an audit row failed: {e}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_audit(&self, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str, event: Option<Event>) -> std::result::Result<(), String> {
        let res = self.db.now_ms().map_err(crate::Error::from).and_then(|now| self.keys().map(|mac| (now, mac)));
        res.map_err(|e| e.to_string()).and_then(|(now, mac)| self.record_batched(project, mac, (entry(caller, action, env, path, keys, summary, now), event, None)))
    }

    /// Record a read of values (a reveal, an export, a resolve, a backup) before it answers. By
    /// default as [`Secrets::audit_now`]: a row that can't be written is logged and the read goes
    /// on. With `ROLL_SECRETS_AUDIT_REQUIRED` ([`Secrets::set_audit_required`]) the read answers
    /// only once its row is committed, else 503, as Vault refuses a request no audit device logs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn audit_read(&self, project: &str, caller: &Caller, action: &str, env: Option<&str>, path: Option<&str>, keys: &[String], summary: &str) -> Result<()> {
        match self.try_audit(project, caller, action, env, path, keys, summary, None) {
            Ok(()) => Ok(()),
            Err(e) if self.audit_required.load(std::sync::atomic::Ordering::Relaxed) => {
                tracing::error!(project, action, "recording an audit row failed, so the read is refused (ROLL_SECRETS_AUDIT_REQUIRED): {e}");
                Err(Error::Unavailable("the read's audit row couldn't be written, and this deployment answers no read it can't audit (ROLL_SECRETS_AUDIT_REQUIRED): try again".into()))
            }
            Err(e) => {
                tracing::error!(project, action, "recording an audit row failed: {e}");
                Ok(())
            }
        }
    }

    /// `ROLL_SECRETS_AUDIT_REQUIRED`: whether reads of values answer only once audited.
    pub fn set_audit_required(&self, on: bool) {
        self.audit_required.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Record `row` with whatever else is waiting for `project` ([`Recorder`]): written by this
    /// reader, or by another one, before this returns.
    fn record_batched(&self, project: &str, mac: &Keyring, (entry, event, _): New) -> std::result::Result<(), String> {
        let turn = Arc::new(Turn::default());
        let me = Waiting { entry, event, turn: turn.clone() };
        {
            let mut waiting = self.recorder.0.lock().unwrap_or_else(|e| e.into_inner());
            match waiting.get_mut(project) {
                Some(w) => w.push(me),
                None => {
                    waiting.insert(project.to_string(), Vec::new());
                    drop(waiting);
                    return self.write_batch(project, mac, vec![me]);
                }
            }
        }
        match turn.wait() {
            Told::Write(batch) => self.write_batch(project, mac, batch),
            Told::Done(res) => res,
        }
    }

    /// Write `batch` (the caller's own row first) in one transaction, tell the others how it
    /// went, and hand the next batch to its first reader. Its own row's outcome.
    fn write_batch(&self, project: &str, mac: &Keyring, batch: Vec<Waiting>) -> std::result::Result<(), String> {
        /// Tells and hands on even if writing panics: nobody waits forever.
        struct Finish<'a> {
            s: &'a Secrets,
            project: &'a str,
            batch: Vec<Waiting>,
            res: Option<std::result::Result<(), String>>,
        }
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                let res = self.res.take().unwrap_or_else(|| Err("writing the batch panicked".into()));
                for w in self.batch.drain(..).skip(1) {
                    w.turn.tell(Told::Done(res.clone()));
                }
                let mut waiting = self.s.recorder.0.lock().unwrap_or_else(|e| e.into_inner());
                let Some(w) = waiting.get_mut(self.project) else { return };
                if w.is_empty() {
                    waiting.remove(self.project);
                    return;
                }
                let next: Vec<Waiting> = w.drain(..w.len().min(BATCH)).collect();
                drop(waiting);
                let first = next[0].turn.clone();
                first.tell(Told::Write(next));
            }
        }
        let mut f = Finish { s: self, project, batch, res: None };
        let entries: Vec<New> = f.batch.iter().map(|w| (w.entry.clone(), w.event.clone(), None)).collect();
        // Read committed: the transaction's first statements claim the chain and take the head's
        // row lock, reading the head as committed once they have them, and the rest runs holding
        // them, so batches on other nodes queue rather than fail and re-run (serializable would,
        // every time).
        let res = self.db.write_with(code_sql::Isolation::ReadCommitted, |c| append(c, mac, project, &entries, None)).map(drop).map_err(|e: Error| e.to_string());
        f.res = Some(res.clone());
        res
    }

    pub fn audit(&self, project: &str, f: AuditFilter, caller: &Caller) -> Result<Vec<AuditEntry>> {
        caller.need(Action::Read, &Scope::project(project))?;
        if let Some(e) = &f.env {
            caller.need(Action::Read, &Scope::env(project, e))?;
        }
        self.project(project)?;
        let limit = f.limit.unwrap_or(if f.format.is_some() { 10_000 } else { 100 }).clamp(1, 10_000);
        // Conditions only for the filters given: Postgres can't type `? IS NULL` parameters.
        // One key's rows through `audit_key_rows`, newest first, so a key filter doesn't walk the
        // project's rows (rows from before the chain began carry no seq, and aren't found by key).
        let (mut sql, mut args): (String, Vec<code_sql::Value>) = match &f.key {
            Some(k) => (
                format!("SELECT {COLUMNS} FROM audit_key_rows k JOIN audit ON audit.project_id = k.project_id AND audit.seq = k.row_seq WHERE k.project_id = ? AND k.key = ? AND id < ?"),
                vec![code_sql::Value::Text(project.into()), code_sql::Value::Text(k.clone()), code_sql::Value::Int(f.before.unwrap_or(i64::MAX))],
            ),
            None => (format!("SELECT {COLUMNS} FROM audit WHERE project_id = ? AND id < ?"), vec![code_sql::Value::Text(project.into()), code_sql::Value::Int(f.before.unwrap_or(i64::MAX))]),
        };
        let mut cond = |clause: &str, v: Option<String>| {
            if let Some(v) = v {
                sql.push_str(clause);
                args.push(code_sql::Value::Text(v));
            }
        };
        cond(" AND env = ?", f.env.clone());
        cond(" AND actor = ?", f.actor.clone());
        cond(" AND action LIKE ?", f.action.as_ref().map(|a| format!("{a}%")));
        cond(" AND action <> ?", (f.digests == Some(false)).then(|| chain::DIGEST.to_string()));
        if let Some(since) = f.since {
            sql.push_str(" AND at >= ?");
            args.push(code_sql::Value::Int(since));
        }
        // A personal value's write is its person's alone, as the value and its change are: its
        // row (`Row::personal_of`) is left out for anyone else, in the query so pages fill. Left
        // out whole, never with its keys masked: the chain covers every field, so an export
        // with a changed row would read as `edited`, where one without it has a gap, as any
        // filtered export does. The deployment's own token reads every row: its export verifies
        // from end to end (`audit verify --file`), and `GET …/audit/verify` walks the stored
        // chain whoever asks.
        if !caller.bare_operator() {
            match caller.owner() {
                Some(person) => {
                    sql.push_str(" AND (personal_of IS NULL OR personal_of = ?)");
                    args.push(code_sql::Value::Text(person.into()));
                }
                None => sql.push_str(" AND personal_of IS NULL"),
            }
        }
        // Which keys are decoys is for the admins' sessions and the operator: a token's answer
        // leaves those rows out, in the query so its pages fill as anyone's do.
        if !self.sees_decoys(project, caller) {
            for a in crate::decoys::DECOY_ACTIONS {
                sql.push_str(" AND action <> ?");
                args.push(code_sql::Value::Text(a.into()));
            }
        }
        sql.push_str(if f.key.is_some() { " ORDER BY k.row_seq DESC LIMIT ?" } else { " ORDER BY id DESC LIMIT ?" });
        args.push(code_sql::Value::Int(limit));
        let rows = self.db.read(|c| c.query(&sql, &args, row))?;
        // A token limited to some environments sees only their rows.
        Ok(rows
            .into_iter()
            .filter(|r| r.environment.as_deref().is_none_or(|e| caller.allows(Action::Read, &Scope::at(project, e, r.path.as_deref().unwrap_or("/")))))
            .collect())
    }
}

/// `GET …/audit/verify?since=`.
#[derive(Debug, Default, Deserialize)]
pub struct VerifyQuery {
    /// Unix ms: walk from the last digest before it instead of the log's start.
    pub since: Option<i64>,
}

/// Rows read at once while walking.
const PAGE: i64 = 5_000;

impl Secrets {
    /// Walk `project`'s chain and check its digests: where it breaks, if it does. From the log's
    /// start, or with `since`, from the last signed digest before then.
    pub fn verify_audit(&self, project: &str, q: VerifyQuery, caller: &Caller) -> Result<Verification> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let mac = self.keys()?;
        // The digest JWKS, as an offline check reads it: only keys whose private half opens with
        // the deployment key vouch for anything (one a database writer added doesn't), and pulled
        // ones never again (audit_key.rs).
        let keys = crate::audit_key::verify_keys(&self.db, mac, &self.audit_keys, &self.issuer_keys)?;
        let from: Option<i64> = match q.since {
            Some(t) => self.db.read(|c| c.query_row("SELECT MAX(seq) FROM audit WHERE project_id = ? AND action = ? AND at <= ?", params![project, chain::DIGEST, t], |r| r.get(0)))?,
            None => None,
        };
        // The head first: rows written while walking come after it, and a row and the head move in
        // one transaction.
        type Head = (i64, String, i64, Option<String>);
        let head: Option<Head> = self.db.read(|c| c.query_row("SELECT seq, hash, start_seq, mac FROM audit_heads WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?;
        let upto = head.as_ref().map_or(0, |h| h.0);
        let mut walk = Walk::new(project, from.is_none());
        let mut after = from.map_or(0, |s| s - 1);
        loop {
            let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM audit WHERE project_id = ? AND seq > ? AND seq <= ? ORDER BY seq LIMIT ?"), params![project, after, upto, PAGE], row))?;
            let n = rows.len() as i64;
            for r in &rows {
                if !walk.push(r, &keys) {
                    return Ok(walk.finish());
                }
                after = r.seq.unwrap_or(after);
            }
            if n < PAGE {
                break;
            }
        }
        // Rows deleted from the end: the head still counts them, and a head put back over them, or
        // forward over rows rewritten after the last digest, doesn't carry roll's MAC.
        if let Some((seq, hash, start, tag)) = head {
            if !tag.is_some_and(|t| mac.audit_mac_ok(&head_msg(project, seq, &hash, start), &t)) {
                walk.broken(Some(seq), "head", "the chain's head isn't one roll wrote: rows were cut from the end or rewritten, and the head moved to match".into());
            }
            let walked = walk.v.head.unwrap_or(0);
            if walked < seq {
                walk.broken(Some(walked + 1), "truncated", format!("rows #{}–#{seq} are missing from the end", walked + 1));
            } else if walked == seq && walk.last_hash() != Some(hash.as_str()) {
                walk.broken(Some(seq), "rewritten", format!("the log through #{seq} isn't the one roll wrote"));
            }
        } else if self.db.read(|c| has_history(c, project))? {
            // Every project's head is made with it: none, with changes or chained rows, is a log
            // deleted outside roll (rows and head), which would otherwise read as new.
            walk.broken(None, "head", "the chain's head is gone: the log was deleted outside roll".into());
        }
        // Rows from before the chain began have no hash; one written after it began was added
        // outside roll (or by a node still running an older roll).
        let first: Option<i64> = self.db.read(|c| c.query_row("SELECT MIN(id) FROM audit WHERE project_id = ? AND seq IS NOT NULL", [project], |r| r.get(0)))?;
        let count = |above: i64| self.db.read(|c| c.query_row("SELECT COUNT(*) FROM audit WHERE project_id = ? AND seq IS NULL AND id > ?", params![project, above], |r| r.get::<_, i64>(0)));
        walk.v.unchained = count(0)?;
        let late = match first {
            Some(id) if walk.v.unchained > 0 => count(id)?,
            _ => 0,
        };
        if late > 0 {
            walk.broken(None, "unchained", format!("{} written after the chain began outside it", crate::write::plural(late as usize, "row")));
        }
        // The signer writes a digest hourly: an older newest one leaves the end unvouched for.
        let signed = match walk.v.signed_at {
            Some(at) => Some(at),
            None => self.db.read(|c| c.query_row("SELECT MIN(at) FROM audit WHERE project_id = ? AND seq IS NOT NULL", [project], |r| r.get::<_, Option<i64>>(0)))?,
        };
        let now = self.db.now_ms()?;
        if let Some(at) = signed.filter(|at| now - at > STALE_MS) {
            let hours = (now - at) / 3_600_000;
            walk.broken(None, "stale", format!("roll last signed the log {hours} hours ago (it signs hourly): what's after #{} isn't vouched for", walk.v.through.unwrap_or(0)));
        }
        Ok(walk.finish())
    }

    /// The sweeper: sign a digest of each project's chain hourly, moved or not (so `verify` can tell
    /// a stale one), and cut what retention drops. Rows go only at a digest older than `keep_ms`,
    /// which is then where the log starts; the digest written with the cut signs that, in the cut's
    /// transaction. Signed with the digest key (audit_key.rs), never the issuer's. Returns the
    /// digests written.
    #[doc(hidden)]
    pub fn sweep_audit_chain(&self, keep_ms: i64) -> Result<usize> {
        self.sweep_audit_chain_at(keep_ms, self.db.now_ms()?)
    }

    /// [`Secrets::sweep_audit_chain`] at `now` (tests move the clock).
    #[doc(hidden)]
    pub fn sweep_audit_chain_at(&self, keep_ms: i64, now: i64) -> Result<usize> {
        Ok(self.sign_digests(keep_ms, now, false)?.1)
    }

    /// What roll wrote before the digest key: digests signed with the issuer key (RS256). For the
    /// legacy path's tests only.
    #[doc(hidden)]
    pub fn sweep_audit_chain_as_before_the_digest_key(&self, keep_ms: i64) -> Result<usize> {
        Ok(self.sign_digests(keep_ms, self.db.now_ms()?, true)?.1)
    }

    /// Sign every chain that's due now, page after page (an emergency rotation of the digest key
    /// made them all due). How many digests were written.
    pub(crate) fn sign_due_digests(&self) -> Result<usize> {
        let mut written = 0;
        for _ in 0..10_000 {
            let (due, n) = self.sign_digests(RETENTION_DAYS * 86_400_000, self.db.now_ms()?, false)?;
            written += n;
            if due == 0 {
                break;
            }
        }
        Ok(written)
    }

    /// One pass of the signer at `now`: (projects due, digests written).
    fn sign_digests(&self, keep_ms: i64, now: i64, issuer_key: bool) -> Result<(usize, usize)> {
        let cutoff = now - keep_ms;
        // Rows from before the chain began go by age, as every row did.
        self.db.write(|c| c.execute("DELETE FROM audit WHERE seq IS NULL AND at < ?", [cutoff]))?;
        let due: Vec<String> = self.db.read(|c| {
            c.query(
                "SELECT h.project_id FROM audit_heads h WHERE h.seq > 0 AND (h.digest_at <= ?
                 OR EXISTS (SELECT 1 FROM audit a WHERE a.project_id = h.project_id AND a.action = ? AND a.at < ? AND a.seq > h.start_seq))
                 AND NOT EXISTS (SELECT 1 FROM projects p WHERE p.project_id = h.project_id AND p.closed_at IS NOT NULL) LIMIT 500",
                params![now - chain::DIGEST_EVERY_MS, chain::DIGEST, cutoff],
                |r| r.get(0),
            )
        })?;
        if due.is_empty() {
            return Ok((0, 0));
        }
        let Ok(mac) = self.keys() else { return Ok((0, 0)) };
        enum Signer {
            Digest(String, roll_crypto::ring::signature::Ed25519KeyPair),
            Issuer(String, roll_crypto::ring::signature::RsaKeyPair),
        }
        let signer = if issuer_key {
            let (kid, key) = crate::issuer::signer(&self.db, mac)?;
            Signer::Issuer(kid, key)
        } else {
            let (kid, key) = crate::audit_key::signer(&self.db, mac, &self.audit_keys, &self.issuer_keys)?;
            Signer::Digest(kid, key)
        };
        let sign = |d: &Digest| -> Result<String> {
            match &signer {
                Signer::Digest(kid, key) => Ok(chain::sign(kid, key, d)),
                Signer::Issuer(kid, key) => chain::sign_rs256(kid, key, d).map_err(|_| Error::Internal("signing a digest failed".into())),
            }
        };
        let (n, mut written) = (due.len(), 0);
        for project in due {
            // The write is the claim: a node that comes second finds nothing due.
            let wrote = self.db.write(|c| write_digest(c, mac, &project, now, cutoff, false, &sign))?;
            written += usize::from(wrote);
        }
        Ok((n, written))
    }
}

/// Sign a digest of `project`'s chain at `now` in the caller's transaction, cutting what's older
/// than `cutoff` at a digest: only when one is due, unless `force` (a deleted project's closing
/// digest: deleted.rs). Whether one was written.
pub(crate) fn write_digest(c: &Conn<'_>, mac: &Keyring, project: &str, now: i64, cutoff: i64, force: bool, sign: &dyn Fn(&Digest) -> Result<String>) -> Result<bool> {
    type Head = (i64, String, i64, i64, i64, i64, Option<String>);
    let (seq, hash, last_at, digest_seq, digest_at, start, tag): Head =
        c.query_row("SELECT seq, hash, at, digest_seq, digest_at, start_seq, mac FROM audit_heads WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?;
    let cut: Option<i64> = c.query_row("SELECT MAX(seq) FROM audit WHERE project_id = ? AND action = ? AND at < ? AND seq > ?", params![project, chain::DIGEST, cutoff, start], |r| r.get(0))?;
    if !force && cut.is_none() && digest_at > now - chain::DIGEST_EVERY_MS {
        return Ok(false);
    }
    // Never sign a head changed outside roll: a sink would get roll's word for it. Not
    // asked again for an hour.
    if !tag.is_some_and(|t| mac.audit_mac_ok(&head_msg(project, seq, &hash, start), &t)) {
        tracing::warn!(project, "not signing the audit log: its head isn't one roll wrote");
        c.execute("UPDATE audit_heads SET digest_at = ? WHERE project_id = ?", params![now, project])?;
        return Ok(false);
    }
    // The newest digest the chain itself holds (signed, so a database writer can't make
    // one up), or with none the chain's first row. Older than `verify` allows, or not
    // the one the head says roll last wrote, and the rows after it can't be vouched
    // for: an old head put back from a copy passes its MAC. This digest says so, and
    // `verify` reports the gap for as long as it's in the log.
    let last: Option<(i64, i64)> = c.query("SELECT seq, at FROM audit WHERE project_id = ? AND action = ? AND seq <= ? ORDER BY seq DESC LIMIT 1", params![project, chain::DIGEST, seq], |r| Ok((r.get(0)?, r.get(1)?)))?.pop();
    let (after, since) = match last {
        Some(d) => d,
        None => (0, c.query_row("SELECT MIN(at) FROM audit WHERE project_id = ? AND seq IS NOT NULL", [project], |r| r.get::<_, Option<i64>>(0))?.unwrap_or(0)),
    };
    let gap = (now - since > STALE_MS || after != digest_seq).then_some(Gap { after, since });
    if gap.is_some() {
        tracing::warn!(project, after, "the audit log went unsigned past the stale limit, or its last digest is gone: the next digest records the gap");
    }
    let start = match cut {
        Some(at) => {
            c.execute("DELETE FROM audit WHERE project_id = ? AND seq < ?", params![project, at])?;
            c.execute("DELETE FROM audit_key_rows WHERE project_id = ? AND row_seq < ?", params![project, at])?;
            at
        }
        None => start,
    };
    let summary = match &gap {
        Some(_) => format!("signed the log through #{seq} after a gap"),
        None => format!("signed the log through #{seq}"),
    };
    let d = Digest { project: project.to_string(), seq, hash, last_at, at: now, start, gap };
    let e = AuditEntry {
        at: now,
        actor: chain::DIGEST_ACTOR.into(),
        action: chain::DIGEST.into(),
        summary,
        digest: Some(sign(&d)?),
        ..AuditEntry::default()
    };
    let own = append(c, mac, project, &[(e, None, None)], Some(start))?;
    c.execute("UPDATE audit_heads SET digest_seq = ?, digest_at = ? WHERE project_id = ?", params![own, now, project])?;
    Ok(true)
}
