//! The tables (docs/notifications.md, "Tables"): `notify.db` on one node, the system database's
//! `notify` schema in a cluster. Every read-then-write is one write, and a write closure touches
//! only the database.

use crate::{EmailTo, Follows, Notice, Place, Problem, Severity};
use code_sql::{Conn, OptionalExtension, Row, params};

pub const SCHEMA: &str = r#"
-- An account (`org_…`, `usr_…`) roll has notified, or whose settings somebody opened: its email
-- place is made with the row, once, so one that was removed stays removed.
CREATE TABLE IF NOT EXISTS notify_accounts (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notify_places (
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- What its people call it (a channel's name), or empty.
    name TEXT NOT NULL,
    host TEXT NOT NULL,
    url_sealed TEXT,
    secret_sealed TEXT,
    -- `"usual"`, `"all"` or a list of topics, JSON.
    follows TEXT NOT NULL,
    email_to TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS notify_places_account ON notify_places (account, created_at);
-- What's wrong, or was: open until `closed_at`. One open a key.
CREATE TABLE IF NOT EXISTS notify_problems (
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    key TEXT NOT NULL,
    topic TEXT NOT NULL,
    severity TEXT NOT NULL,
    title TEXT NOT NULL,
    text TEXT NOT NULL,
    -- Only for the people it's about: in their email, never in a channel or an answer.
    detail TEXT,
    path TEXT NOT NULL,
    -- The people it's about, JSON.
    people TEXT NOT NULL,
    admins INTEGER NOT NULL,
    opened_at INTEGER NOT NULL,
    closed_at INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS notify_problems_open ON notify_problems (account, key) WHERE closed_at IS NULL;
CREATE INDEX IF NOT EXISTS notify_problems_account ON notify_problems (account, opened_at);
CREATE TABLE IF NOT EXISTS notify_deliveries (
    id TEXT PRIMARY KEY,
    place TEXT NOT NULL,
    problem TEXT NOT NULL,
    -- 1: it's over.
    over INTEGER NOT NULL,
    status TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    code INTEGER,
    error TEXT,
    at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS notify_deliveries_once ON notify_deliveries (place, problem, over);
CREATE INDEX IF NOT EXISTS notify_deliveries_due ON notify_deliveries (status, next_at);
CREATE INDEX IF NOT EXISTS notify_deliveries_problem ON notify_deliveries (problem);
-- People who want none of an account's email.
CREATE TABLE IF NOT EXISTS notify_email_off (
    account TEXT NOT NULL,
    person TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (account, person)
);
-- The reseal's cursors and heartbeats.
CREATE TABLE IF NOT EXISTS notify_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

type R<T> = code_sql::Result<T>;

const PLACE: &str = "id, account, kind, name, host, follows, email_to, created_at";

fn place_row(r: &Row<'_>) -> R<Place> {
    let follows: String = r.get(5)?;
    let to: Option<String> = r.get(6)?;
    Ok(Place {
        id: r.get(0)?,
        account: r.get(1)?,
        kind: r.get(2)?,
        name: r.get(3)?,
        host: r.get(4)?,
        follows: serde_json::from_str(&follows).unwrap_or(Follows::Usual),
        to: to.as_deref().and_then(EmailTo::parse),
        created_at: r.get(7)?,
    })
}

const PROBLEM: &str = "id, account, topic, severity, title, text, detail, path, people, admins, opened_at, closed_at";

fn problem_row(r: &Row<'_>) -> R<Problem> {
    let severity: String = r.get(3)?;
    let people: String = r.get(8)?;
    Ok(Problem {
        id: r.get(0)?,
        account: r.get(1)?,
        topic: r.get(2)?,
        severity: Severity::parse(&severity),
        title: r.get(4)?,
        text: r.get(5)?,
        detail: r.get(6)?,
        path: r.get(7)?,
        people: serde_json::from_str(&people).unwrap_or_default(),
        admins: r.get::<_, i64>(9)? != 0,
        opened_at: r.get(10)?,
        closed_at: r.get(11)?,
    })
}

pub fn has_account(c: &Conn<'_>, account: &str) -> R<bool> {
    Ok(c.query_row("SELECT 1 FROM notify_accounts WHERE id = ?", [account], |r| r.get::<_, i64>(0)).optional()?.is_some())
}

/// The account's row, with its email place the first time.
pub fn ensure_account(c: &Conn<'_>, account: &str, mail: bool, now: i64) -> R<()> {
    // Without mail it isn't claimed: the place comes once there is some.
    if !mail || c.execute("INSERT INTO notify_accounts (id, created_at) VALUES (?, ?) ON CONFLICT (id) DO NOTHING", params![account, now])? == 0 {
        return Ok(());
    }
    let p = Place { id: crate::new_id("ntp"), account: account.into(), kind: "email".into(), name: String::new(), host: String::new(), follows: Follows::Usual, to: Some(EmailTo::Involved), created_at: now };
    insert_place(c, &p, None, None)
}

pub fn insert_place(c: &Conn<'_>, p: &Place, url: Option<&str>, secret: Option<&str>) -> R<()> {
    c.execute(
        "INSERT INTO notify_places (id, account, kind, name, host, url_sealed, secret_sealed, follows, email_to, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![p.id, p.account, p.kind, p.name, p.host, url, secret, serde_json::to_string(&p.follows).expect("JSON"), p.to.map(EmailTo::as_str), p.created_at],
    )?;
    Ok(())
}

/// Email first, then as they were added.
pub fn places(c: &Conn<'_>, account: &str) -> R<Vec<Place>> {
    c.query(&format!("SELECT {PLACE} FROM notify_places WHERE account = ? ORDER BY CASE WHEN kind = 'email' THEN 0 ELSE 1 END, created_at, id"), [account], place_row)
}

pub fn place(c: &Conn<'_>, account: &str, id: &str) -> R<Option<Place>> {
    c.query_row(&format!("SELECT {PLACE} FROM notify_places WHERE account = ? AND id = ?"), params![account, id], place_row).optional()
}

/// A place with its sealed address and its sealed secret or key.
pub type SealedPlace = (Place, Option<String>, Option<String>);

/// A place by id alone, with what's sealed of it: the sender's.
pub fn place_sealed(c: &Conn<'_>, id: &str) -> R<Option<SealedPlace>> {
    c.query_row(&format!("SELECT {PLACE}, url_sealed, secret_sealed FROM notify_places WHERE id = ?"), [id], |r| Ok((place_row(r)?, r.get(8)?, r.get(9)?))).optional()
}

pub fn change_place(c: &Conn<'_>, p: &Place) -> R<()> {
    c.execute("UPDATE notify_places SET name = ?, follows = ?, email_to = ? WHERE id = ?", params![p.name, serde_json::to_string(&p.follows).expect("JSON"), p.to.map(EmailTo::as_str), p.id])?;
    Ok(())
}

pub fn remove_place(c: &Conn<'_>, account: &str, id: &str) -> R<bool> {
    if c.execute("DELETE FROM notify_places WHERE account = ? AND id = ?", params![account, id])? == 0 {
        return Ok(false);
    }
    c.execute("DELETE FROM notify_deliveries WHERE place = ?", [id])?;
    Ok(true)
}

/// The open problems of an account whose key starts with `prefix`: their id and key.
pub fn open_keys(c: &Conn<'_>, account: &str, prefix: &str) -> R<Vec<(String, String)>> {
    let all = c.query("SELECT id, key FROM notify_problems WHERE account = ? AND closed_at IS NULL", [account], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(all.into_iter().filter(|(_, k)| k.starts_with(prefix)).collect())
}

/// A problem that wasn't there, and what tells each place that follows it.
pub fn open(c: &Conn<'_>, account: &str, n: &Notice, now: i64) -> R<()> {
    let id = crate::new_id("prb");
    let new = c.execute(
        "INSERT INTO notify_problems (id, account, key, topic, severity, title, text, detail, path, people, admins, opened_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (account, key) WHERE closed_at IS NULL DO NOTHING",
        params![id, account, n.key, n.topic.id, n.topic.severity.as_str(), n.title, n.text, n.detail, n.path, serde_json::to_string(&n.people).expect("JSON"), i64::from(n.admins), now],
    )?;
    if new == 0 {
        return Ok(());
    }
    for p in places(c, account)?.iter().filter(|p| p.follows.takes(n.topic)) {
        deliver(c, &p.id, &id, false, now + n.wait_ms, now)?;
    }
    Ok(())
}

/// It's over: whoever was told hears that too, and whoever wasn't told yet hears nothing.
pub fn close(c: &Conn<'_>, id: &str, now: i64) -> R<()> {
    if c.execute("UPDATE notify_problems SET closed_at = ? WHERE id = ? AND closed_at IS NULL", params![now, id])? == 0 {
        return Ok(());
    }
    c.execute("DELETE FROM notify_deliveries WHERE problem = ? AND over = 0 AND status = 'pending' AND attempts = 0", [id])?;
    for p in c.query("SELECT place FROM notify_deliveries WHERE problem = ? AND over = 0 AND status <> 'failed'", [id], |r| r.get::<_, String>(0))? {
        deliver(c, &p, id, true, now, now)?;
    }
    Ok(())
}

/// It's over without a word: what wasn't sent yet isn't.
pub fn forget(c: &Conn<'_>, id: &str, now: i64) -> R<()> {
    c.execute("UPDATE notify_problems SET closed_at = ? WHERE id = ? AND closed_at IS NULL", params![now, id])?;
    c.execute("DELETE FROM notify_deliveries WHERE problem = ? AND status = 'pending' AND attempts = 0", [id])?;
    Ok(())
}

fn deliver(c: &Conn<'_>, place: &str, problem: &str, over: bool, next: i64, now: i64) -> R<()> {
    c.execute(
        "INSERT INTO notify_deliveries (id, place, problem, over, status, attempts, next_at, at) VALUES (?, ?, ?, ?, 'pending', 0, ?, ?) ON CONFLICT (place, problem, over) DO NOTHING",
        params![crate::new_id("ntd"), place, problem, i64::from(over), next, now],
    )?;
    Ok(())
}

pub fn problem(c: &Conn<'_>, id: &str) -> R<Option<Problem>> {
    c.query_row(&format!("SELECT {PROBLEM} FROM notify_problems WHERE id = ?"), [id], problem_row).optional()
}

/// The open ones first, then the latest that are over.
pub fn problems(c: &Conn<'_>, account: &str, limit: i64) -> R<Vec<Problem>> {
    c.query(&format!("SELECT {PROBLEM} FROM notify_problems WHERE account = ? ORDER BY CASE WHEN closed_at IS NULL THEN 0 ELSE 1 END, opened_at DESC, id LIMIT ?"), params![account, limit], problem_row)
}

pub fn open_problems(c: &Conn<'_>, account: &str) -> R<Vec<Problem>> {
    c.query(&format!("SELECT {PROBLEM} FROM notify_problems WHERE account = ? AND closed_at IS NULL ORDER BY opened_at DESC, id LIMIT 50"), [account], problem_row)
}

pub struct Due {
    pub id: String,
    pub place: String,
    pub problem: String,
    pub over: bool,
    pub attempts: i64,
}

/// What's due, held for `hold_ms` so no other pass sends it. "It's over" waits for its opening.
pub fn claim(c: &Conn<'_>, now: i64, hold_ms: i64, limit: i64) -> R<Vec<Due>> {
    let due = c.query(
        "SELECT d.id, d.place, d.problem, d.over, d.attempts FROM notify_deliveries d WHERE d.status = 'pending' AND d.next_at <= ? AND NOT (d.over = 1 AND EXISTS \
         (SELECT 1 FROM notify_deliveries e WHERE e.place = d.place AND e.problem = d.problem AND e.over = 0 AND e.status = 'pending')) ORDER BY d.next_at, d.id LIMIT ?",
        params![now, limit],
        |r| Ok(Due { id: r.get(0)?, place: r.get(1)?, problem: r.get(2)?, over: r.get::<_, i64>(3)? != 0, attempts: r.get(4)? }),
    )?;
    for d in &due {
        c.execute("UPDATE notify_deliveries SET next_at = ? WHERE id = ?", params![now + hold_ms, d.id])?;
    }
    Ok(due)
}

pub fn tried(c: &Conn<'_>, id: &str, status: &str, next: i64, code: Option<u16>, error: Option<&str>, now: i64) -> R<()> {
    c.execute(
        "UPDATE notify_deliveries SET status = ?, attempts = attempts + 1, next_at = ?, code = ?, error = ?, at = ? WHERE id = ?",
        params![status, next, code.map(i64::from), error, now, id],
    )?;
    Ok(())
}

#[derive(Debug, serde::Serialize)]
pub struct Delivery {
    pub id: String,
    pub topic: String,
    pub title: String,
    pub over: bool,
    pub status: String,
    pub attempts: i64,
    pub code: Option<i64>,
    pub error: Option<String>,
    pub at: i64,
}

pub fn deliveries(c: &Conn<'_>, place: &str, limit: i64) -> R<Vec<Delivery>> {
    c.query(
        "SELECT d.id, p.topic, p.title, d.over, d.status, d.attempts, d.code, d.error, d.at FROM notify_deliveries d JOIN notify_problems p ON p.id = d.problem WHERE d.place = ? ORDER BY d.at DESC, d.id DESC LIMIT ?",
        params![place, limit],
        |r| Ok(Delivery { id: r.get(0)?, topic: r.get(1)?, title: r.get(2)?, over: r.get::<_, i64>(3)? != 0, status: r.get(4)?, attempts: r.get(5)?, code: r.get(6)?, error: r.get(7)?, at: r.get(8)? }),
    )
}

pub fn email_off(c: &Conn<'_>, account: &str) -> R<Vec<String>> {
    c.query("SELECT person FROM notify_email_off WHERE account = ?", [account], |r| r.get(0))
}

pub fn set_email_off(c: &Conn<'_>, account: &str, person: &str, off: bool, now: i64) -> R<()> {
    if off {
        c.execute("INSERT INTO notify_email_off (account, person, at) VALUES (?, ?, ?) ON CONFLICT (account, person) DO NOTHING", params![account, person, now])?;
    } else {
        c.execute("DELETE FROM notify_email_off WHERE account = ? AND person = ?", params![account, person])?;
    }
    Ok(())
}

/// What's been over since before `before`, with its deliveries.
pub fn prune(c: &Conn<'_>, before: i64) -> R<()> {
    c.execute("DELETE FROM notify_deliveries WHERE problem IN (SELECT id FROM notify_problems WHERE closed_at < ?)", [before])?;
    c.execute("DELETE FROM notify_problems WHERE closed_at < ?", [before])?;
    Ok(())
}
